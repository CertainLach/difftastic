use std::fmt;
use std::ops::Range;

use line_numbers::LinePositions;
use typed_arena::Arena;

use crate::options::DiffOptions;
use crate::parse::syntax::{self, StringKind, Syntax};
use crate::summary::{DiffResult, FileFormat};
use crate::{syntax_result, text_result, unchanged_result, Side};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AtomKind {
    Normal,
    String,
    Text,
    Type,
    Keyword,
    Comment,
    Error,
    CanIgnore,
}

impl From<AtomKind> for syntax::AtomKind {
    fn from(kind: AtomKind) -> Self {
        match kind {
            AtomKind::Normal => syntax::AtomKind::Normal,
            AtomKind::String => syntax::AtomKind::String(StringKind::StringLiteral),
            AtomKind::Text => syntax::AtomKind::String(StringKind::Text),
            AtomKind::Type => syntax::AtomKind::Type,
            AtomKind::Keyword => syntax::AtomKind::Keyword,
            AtomKind::Comment => syntax::AtomKind::Comment,
            AtomKind::Error => syntax::AtomKind::TreeSitterError,
            AtomKind::CanIgnore => syntax::AtomKind::CanIgnore,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Node {
    Atom {
        range: Range<usize>,
        kind: AtomKind,
    },
    List {
        open: Range<usize>,
        children: Vec<Node>,
        close: Range<usize>,
    },
}

#[derive(Clone, Copy, Debug)]
pub struct Language<'a> {
    pub name: &'a str,
    pub prefer_outer_delimiter: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Parsed<'a> {
    pub src: &'a str,
    pub nodes: &'a [Node],
    pub parse_errors: usize,
}

#[derive(Debug, Clone)]
pub struct InvalidRange {
    pub side: Side,
    pub range: Range<usize>,
}

impl fmt::Display for InvalidRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?} range {}..{} is not a range of char boundaries in its source",
            self.side, self.range.start, self.range.end
        )
    }
}

impl std::error::Error for InvalidRange {}

fn check(src: &str, side: Side, nodes: &[Node]) -> Result<(), InvalidRange> {
    let valid = |r: &Range<usize>| {
        r.start <= r.end && r.end <= src.len() && src.is_char_boundary(r.start) && src.is_char_boundary(r.end)
    };
    let invalid = |r: &Range<usize>| InvalidRange {
        side,
        range: r.clone(),
    };
    for node in nodes {
        match node {
            Node::Atom { range, .. } => {
                if !valid(range) {
                    return Err(invalid(range));
                }
            }
            Node::List {
                open,
                children,
                close,
            } => {
                for r in [open, close] {
                    if !valid(r) {
                        return Err(invalid(r));
                    }
                }
                check(src, side, children)?;
            }
        }
    }
    Ok(())
}

fn build<'a>(arena: &'a Arena<Syntax<'a>>, src: &str, nl: &LinePositions, node: &Node) -> &'a Syntax<'a> {
    match node {
        Node::Atom { range, kind } => Syntax::new_atom(
            arena,
            nl.from_region(range.start, range.end),
            src[range.clone()].to_owned(),
            (*kind).into(),
        ),
        Node::List {
            open,
            children,
            close,
        } => Syntax::new_list(
            arena,
            &src[open.clone()],
            nl.from_region(open.start, open.end),
            children.iter().map(|c| build(arena, src, nl, c)).collect(),
            &src[close.clone()],
            nl.from_region(close.start, close.end),
        ),
    }
}

fn build_all<'a>(arena: &'a Arena<Syntax<'a>>, parsed: &Parsed) -> Vec<&'a Syntax<'a>> {
    if parsed.src.trim().is_empty() {
        return vec![];
    }
    let nl = LinePositions::from(parsed.src);
    parsed.nodes.iter().map(|n| build(arena, parsed.src, &nl, n)).collect()
}

pub fn diff_nodes(
    display_path: &str,
    language: &Language,
    lhs: Parsed,
    rhs: Parsed,
) -> Result<DiffResult, InvalidRange> {
    check(lhs.src, Side::Lhs, lhs.nodes)?;
    check(rhs.src, Side::Rhs, rhs.nodes)?;

    let file_format = FileFormat::External(language.name.to_owned());
    if lhs.src == rhs.src {
        return Ok(unchanged_result(display_path, file_format));
    }

    let diff_options = DiffOptions::default();
    if lhs.src.len() > diff_options.byte_limit || rhs.src.len() > diff_options.byte_limit {
        let n = std::cmp::max(lhs.src.len(), rhs.src.len());
        return Ok(text_result(
            display_path,
            FileFormat::TextFallback {
                reason: format!("{n} bytes exceeded limit"),
            },
            lhs.src,
            rhs.src,
        ));
    }

    let errors = lhs.parse_errors + rhs.parse_errors;
    if errors > diff_options.parse_error_limit {
        return Ok(text_result(
            display_path,
            FileFormat::TextFallback {
                reason: format!("{errors} parse error(s), exceeded limit"),
            },
            lhs.src,
            rhs.src,
        ));
    }

    let arena = Arena::new();
    let lhs_nodes = build_all(&arena, &lhs);
    let rhs_nodes = build_all(&arena, &rhs);
    syntax::init_all_info(&lhs_nodes, &rhs_nodes);
    Ok(syntax_result(
        display_path,
        file_format,
        language.prefer_outer_delimiter,
        lhs.src,
        rhs.src,
        &lhs_nodes,
        &rhs_nodes,
    ))
}

pub fn diff_plain(display_path: &str, lhs: &str, rhs: &str) -> DiffResult {
    if lhs == rhs {
        unchanged_result(display_path, FileFormat::PlainText)
    } else {
        text_result(display_path, FileFormat::PlainText, lhs, rhs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_must_lie_on_char_boundaries() {
        let src = "\u{e9}";
        let nodes = [Node::Atom {
            range: 0..1,
            kind: AtomKind::Normal,
        }];
        let parsed = Parsed {
            src,
            nodes: &nodes,
            parse_errors: 0,
        };
        let empty = Parsed {
            src: "",
            nodes: &[],
            parse_errors: 0,
        };
        let language = Language {
            name: "x",
            prefer_outer_delimiter: false,
        };
        let err = diff_nodes("x", &language, parsed, empty).unwrap_err();
        assert_eq!(err.range, 0..1);
        assert!(matches!(err.side, Side::Lhs));
    }

    #[test]
    fn identical_sources_are_unchanged() {
        let nodes = [Node::Atom {
            range: 0..1,
            kind: AtomKind::Normal,
        }];
        let parsed = Parsed {
            src: "a",
            nodes: &nodes,
            parse_errors: 0,
        };
        let language = Language {
            name: "x",
            prefer_outer_delimiter: false,
        };
        let result = diff_nodes("x", &language, parsed, parsed).unwrap();
        assert!(!result.has_syntactic_changes);
        assert!(matches!(result.file_format, FileFormat::External(ref name) if name == "x"));
    }

    #[test]
    fn a_changed_atom_is_novel_and_the_rest_is_not() {
        let language = Language {
            name: "x",
            prefer_outer_delimiter: false,
        };
        let tree = |a: Range<usize>, b: Range<usize>| {
            vec![Node::List {
                open: 0..1,
                children: vec![
                    Node::Atom {
                        range: a,
                        kind: AtomKind::Normal,
                    },
                    Node::Atom {
                        range: b,
                        kind: AtomKind::String,
                    },
                ],
                close: 6..7,
            }]
        };
        let lhs_nodes = tree(1..2, 3..6);
        let rhs_nodes = tree(1..2, 3..6);
        let result = diff_nodes(
            "x",
            &language,
            Parsed {
                src: "(a \"b\")",
                nodes: &lhs_nodes,
                parse_errors: 0,
            },
            Parsed {
                src: "(a \"c\")",
                nodes: &rhs_nodes,
                parse_errors: 0,
            },
        )
        .unwrap();
        assert!(matches!(result.file_format, FileFormat::External(ref name) if name == "x"));
        let novel = |positions: &[syntax::MatchedPos]| {
            positions
                .iter()
                .filter(|p| matches!(p.kind, syntax::MatchKind::Novel { .. } | syntax::MatchKind::NovelWord { .. }))
                .map(|p| (p.pos.start_col, p.pos.end_col))
                .collect::<Vec<_>>()
        };
        assert_eq!(novel(&result.lhs_positions), vec![(3, 6)]);
        assert_eq!(novel(&result.rhs_positions), vec![(3, 6)]);
    }
}

#[cfg(all(test, feature = "full"))]
mod bundled {
    use super::*;
    use crate::diff::sliders::prefer_outer_delimiter;
    use crate::parse::guess_language::{guess, Language as Guessed};
    use crate::parse::tree_sitter_parser as tsp;

    fn to_range(starts: &[usize], spans: &[line_numbers::SingleLineSpan]) -> Range<usize> {
        let first = spans.first().unwrap();
        let last = spans.last().unwrap();
        starts[first.line.0 as usize] + first.start_col as usize
            ..starts[last.line.0 as usize] + last.end_col as usize
    }

    fn export(starts: &[usize], node: &Syntax) -> Node {
        match node {
            Syntax::Atom { position, kind, .. } => Node::Atom {
                range: to_range(starts, position),
                kind: match kind {
                    syntax::AtomKind::Normal => AtomKind::Normal,
                    syntax::AtomKind::String(StringKind::StringLiteral) => AtomKind::String,
                    syntax::AtomKind::String(StringKind::Text) => AtomKind::Text,
                    syntax::AtomKind::Type => AtomKind::Type,
                    syntax::AtomKind::Keyword => AtomKind::Keyword,
                    syntax::AtomKind::Comment => AtomKind::Comment,
                    syntax::AtomKind::TreeSitterError => AtomKind::Error,
                    syntax::AtomKind::CanIgnore => AtomKind::CanIgnore,
                },
            },
            Syntax::List {
                open_position,
                children,
                close_position,
                ..
            } => Node::List {
                open: to_range(starts, open_position),
                children: children.iter().map(|c| export(starts, c)).collect(),
                close: to_range(starts, close_position),
            },
        }
    }

    fn exported(language: Guessed, src: &str) -> (Vec<Node>, usize) {
        let config = tsp::from_language(language);
        let tree = tsp::to_tree(src, config);
        let arena = Arena::new();
        let (nodes, errors) = tsp::to_syntax(&tree, src, &arena, config, false);
        let mut starts = vec![0];
        starts.extend(src.match_indices('\n').map(|(i, _)| i + 1));
        (nodes.iter().map(|n| export(&starts, n)).collect(), errors)
    }

    #[test]
    fn nodes_from_the_bundled_parser_diff_like_diff_str() {
        let names = [
            "json_1.json",
            "slider_at_end_1.json",
            "nix_1.nix",
            "toml_1.toml",
            "yaml_1.yaml",
            "css_1.css",
            "html_1.html",
            "html_simple_1.html",
            "typescript_1.ts",
            "javascript_1.js",
            "trailing_commas_1.js",
            "comma_1.js",
            "slider_1.rs",
            "nested_slider_1.rs",
            "comments_1.rs",
            "context_1.rs",
            "bad_combine_1.rs",
            "if_1.py",
            "multibyte_1.py",
            "tab_1.c",
        ];
        for name in names {
            let lhs_path = format!("sample_files/{name}");
            let rhs_path = lhs_path.replace("_1.", "_2.");
            let lhs = std::fs::read_to_string(&lhs_path).unwrap();
            let rhs = std::fs::read_to_string(&rhs_path).unwrap();
            let language = guess(std::path::Path::new(&lhs_path), &rhs, &[]).unwrap();
            let bundled = crate::diff_str(&lhs_path, &lhs, &rhs);
            assert!(matches!(bundled.file_format, FileFormat::SupportedLanguage(_)), "{name}");

            let (lhs_nodes, lhs_errors) = exported(language, &lhs);
            let (rhs_nodes, rhs_errors) = exported(language, &rhs);
            let external = diff_nodes(
                &lhs_path,
                &Language {
                    name: "external",
                    prefer_outer_delimiter: prefer_outer_delimiter(language),
                },
                Parsed {
                    src: &lhs,
                    nodes: &lhs_nodes,
                    parse_errors: lhs_errors,
                },
                Parsed {
                    src: &rhs,
                    nodes: &rhs_nodes,
                    parse_errors: rhs_errors,
                },
            )
            .unwrap();
            assert_eq!(bundled.lhs_positions, external.lhs_positions, "{name}");
            assert_eq!(bundled.rhs_positions, external.rhs_positions, "{name}");
        }
    }
}
