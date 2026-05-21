use std::cmp::Ordering;

use line_numbers::LineNumber;
use serde::ser::SerializeStruct;
use serde::{Serialize, Serializer};

use crate::display::context::{all_matched_lines_filled, opposite_positions};
use crate::display::hunks::{matched_lines_indexes_for_hunk, matched_pos_to_hunks, merge_adjacent};
use crate::lines::MaxLine;
use crate::parse::syntax::{self, MatchedPos, StringKind};
use crate::summary::{DiffResult, FileContent, FileFormat};

/// Unchanged lines shown around each hunk in the serialized output.
/// Matches git's default; trades JSON payload size for context.
const JSON_CONTEXT_LINES: usize = 3;

/// Reorder a hunk's aligned rows into natural source-position order.
///
/// `all_matched_lines_filled` can emit additions *before* the
/// surrounding unchanged context (a side-effect of how the syntax-tree
/// alignment merges back into line space) — that makes the rendered
/// hunk look like it jumps around in line numbers. Rerank each row by
/// an "lhs-equivalent" position:
///   * paired and deletion rows: use lhs directly.
///   * addition rows (no lhs): interpolate from the bracketing paired
///     anchors so they fall between the matching lhs lines.
/// Ties go to deletions before additions, so a `-old` line always
/// shows above a `+new` line that sits at the same lhs slot.
fn reorder_aligned_lines(
    aligned: &[(Option<LineNumber>, Option<LineNumber>)],
) -> Vec<(Option<LineNumber>, Option<LineNumber>)> {
    let anchors: Vec<(u32, u32)> = aligned
        .iter()
        .filter_map(|row| match row {
            (Some(l), Some(r)) => Some((l.0, r.0)),
            _ => None,
        })
        .collect();

    let key_for = |row: &(Option<LineNumber>, Option<LineNumber>)| -> (f64, u8, u32) {
        match row {
            (Some(l), Some(_)) => (l.0 as f64, 1, 0),
            (Some(l), None) => (l.0 as f64, 1, 0),
            (None, Some(r)) => {
                let r_f = r.0 as f64;
                let prev = anchors.iter().rev().find(|(_, ar)| (*ar as f64) <= r_f);
                let next = anchors.iter().find(|(_, ar)| (*ar as f64) > r_f);
                let pos = match (prev, next) {
                    (Some(&(pl, pr)), Some(&(nl, nr))) if nr > pr => {
                        pl as f64
                            + (r_f - pr as f64) * (nl as f64 - pl as f64)
                                / (nr as f64 - pr as f64)
                    }
                    (Some(&(pl, pr)), _) => pl as f64 + (r_f - pr as f64),
                    (None, Some(&(nl, nr))) => nl as f64 - (nr as f64 - r_f),
                    (None, None) => r_f,
                };
                (pos, 2, r.0)
            }
            (None, None) => (f64::MAX, 9, 0),
        }
    };

    let mut indexed: Vec<(usize, (f64, u8, u32))> = aligned
        .iter()
        .enumerate()
        .map(|(i, row)| (i, key_for(row)))
        .collect();
    indexed.sort_by(|a, b| {
        a.1
             .0
            .partial_cmp(&b.1.0)
            .unwrap_or(Ordering::Equal)
            .then(a.1.1.cmp(&b.1.1))
            .then(a.1.2.cmp(&b.1.2))
    });

    indexed.into_iter().map(|(i, _)| aligned[i]).collect()
}

#[derive(Debug, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Status {
    Unchanged,
    Changed,
    Created,
    Deleted,
}

#[derive(Debug)]
struct File<'f> {
    language: &'f FileFormat,
    path: &'f str,
    aligned_lines: Vec<(Option<u32>, Option<u32>)>,
    chunks: Vec<Vec<Line<'f>>>,
    status: Status,
}

impl<'f> File<'f> {
    fn with_sections(
        language: &'f FileFormat,
        path: &'f str,
        aligned_lines: Vec<(Option<u32>, Option<u32>)>,
        chunks: Vec<Vec<Line<'f>>>,
    ) -> Self {
        File {
            language,
            path,
            aligned_lines,
            chunks,
            status: Status::Changed,
        }
    }

    fn with_status(language: &'f FileFormat, path: &'f str, status: Status) -> Self {
        File {
            language,
            path,
            aligned_lines: Vec::new(),
            chunks: Vec::new(),
            status,
        }
    }
}

impl<'f> From<&'f DiffResult> for File<'f> {
    fn from(summary: &'f DiffResult) -> Self {
        match (&summary.lhs_src, &summary.rhs_src) {
            (FileContent::Text(lhs_src), FileContent::Text(rhs_src)) => {
                // TODO: move into function as it is effectively duplicates lines 365-375 of main::print_diff_result
                let opposite_to_lhs = opposite_positions(&summary.lhs_positions);
                let opposite_to_rhs = opposite_positions(&summary.rhs_positions);

                let hunks = matched_pos_to_hunks(&summary.lhs_positions, &summary.rhs_positions);
                let hunks = merge_adjacent(
                    &hunks,
                    &opposite_to_lhs,
                    &opposite_to_rhs,
                    lhs_src.max_line(),
                    rhs_src.max_line(),
                    JSON_CONTEXT_LINES,
                );

                if hunks.is_empty() {
                    return File::with_status(
                        &summary.file_format,
                        &summary.display_path,
                        Status::Unchanged,
                    );
                }

                if lhs_src.is_empty() {
                    return File::with_status(
                        &summary.file_format,
                        &summary.display_path,
                        Status::Created,
                    );
                }
                if rhs_src.is_empty() {
                    return File::with_status(
                        &summary.file_format,
                        &summary.display_path,
                        Status::Deleted,
                    );
                }

                let lhs_lines = lhs_src.split('\n').collect::<Vec<&str>>();
                let rhs_lines = rhs_src.split('\n').collect::<Vec<&str>>();

                let matched_lines = all_matched_lines_filled(
                    &summary.lhs_positions,
                    &summary.rhs_positions,
                    &lhs_lines,
                    &rhs_lines,
                );

                // Convert alignment to serializable format (Option<u32>, Option<u32>)
                let aligned_lines: Vec<(Option<u32>, Option<u32>)> = matched_lines
                    .iter()
                    .map(|(lhs, rhs)| (lhs.map(|l| l.0), rhs.map(|l| l.0)))
                    .collect();

                let mut matched_lines = &matched_lines[..];

                let mut chunks = Vec::with_capacity(hunks.len());
                for hunk in &hunks {
                    // Vec-backed map: preserves the source-position order we
                    // hand it (which a BTreeMap would re-sort by key, flipping
                    // additions ahead of context because `None < Some(_)`).
                    let mut lines: Vec<((Option<u32>, Option<u32>), Line)> =
                        Vec::new();

                    let (start_i, end_i) = matched_lines_indexes_for_hunk(
                        matched_lines,
                        hunk,
                        JSON_CONTEXT_LINES,
                    );
                    let aligned_lines = reorder_aligned_lines(
                        &matched_lines[start_i..end_i],
                    );
                    matched_lines = &matched_lines[start_i..];

                    for (lhs_line_num, rhs_line_num) in aligned_lines.iter() {
                        // No `continue` for unchanged lines: we want
                        // surrounding context emitted too. Their tokens
                        // carry `novel: false` and render plain with the
                        // syntax-highlight classes only.
                        let key = (
                            lhs_line_num.map(|l| l.0),
                            rhs_line_num.map(|l| l.0),
                        );
                        let idx = match lines.iter().position(|(k, _)| *k == key) {
                            Some(i) => i,
                            None => {
                                lines.push((
                                    key,
                                    Line::new(key.0, key.1, &lhs_lines, &rhs_lines),
                                ));
                                lines.len() - 1
                            }
                        };
                        let line = &mut lines[idx].1;

                        if let Some(line_num) = lhs_line_num {
                            add_changes_to_side(
                                line.lhs.as_mut().unwrap(),
                                *line_num,
                                &lhs_lines,
                                &summary.lhs_positions,
                            );
                        }
                        if let Some(line_num) = rhs_line_num {
                            add_changes_to_side(
                                line.rhs.as_mut().unwrap(),
                                *line_num,
                                &rhs_lines,
                                &summary.rhs_positions,
                            );
                        }
                    }

                    chunks.push(lines.into_iter().map(|(_, l)| l).collect());
                }

                File::with_sections(
                    &summary.file_format,
                    &summary.display_path,
                    aligned_lines,
                    chunks,
                )
            }
            (FileContent::Binary, FileContent::Binary) => {
                let status = if summary.has_byte_changes.is_some() {
                    Status::Changed
                } else {
                    Status::Unchanged
                };
                File::with_status(&FileFormat::Binary, &summary.display_path, status)
            }
            (_, FileContent::Binary) | (FileContent::Binary, _) => {
                File::with_status(&FileFormat::Binary, &summary.display_path, Status::Changed)
            }
        }
    }
}

impl Serialize for File<'_> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        // Count fields: language, path, status are always present (3)
        // + aligned_lines if not empty (1)
        // + chunks if not empty (1)
        let field_count =
            3 + (!self.aligned_lines.is_empty()) as usize + (!self.chunks.is_empty()) as usize;

        let mut file = serializer.serialize_struct("File", field_count)?;

        if !self.aligned_lines.is_empty() {
            file.serialize_field("aligned_lines", &self.aligned_lines)?;
        }
        if !self.chunks.is_empty() {
            file.serialize_field("chunks", &self.chunks)?;
        }

        file.serialize_field("language", &format!("{}", self.language))?;
        file.serialize_field("path", &self.path)?;
        file.serialize_field("status", &self.status)?;

        file.end()
    }
}

#[derive(Debug, Serialize)]
struct Line<'l> {
    #[serde(skip_serializing_if = "Option::is_none")]
    lhs: Option<Side<'l>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rhs: Option<Side<'l>>,
}

impl<'l> Line<'l> {
    fn new(
        lhs_number: Option<u32>,
        rhs_number: Option<u32>,
        lhs_lines: &[&'l str],
        rhs_lines: &[&'l str],
    ) -> Self {
        Line {
            lhs: lhs_number.map(|n| Side::new(n, lhs_lines.get(n as usize).copied().unwrap_or(""))),
            rhs: rhs_number.map(|n| Side::new(n, rhs_lines.get(n as usize).copied().unwrap_or(""))),
        }
    }
}

#[derive(Debug, Serialize)]
struct Side<'s> {
    line_number: u32,
    /// Full source text of this line. Lets an embedding renderer splice
    /// the change ranges back into surrounding context without round-
    /// tripping to fetch the blob.
    content: &'s str,
    changes: Vec<Change<'s>>,
}

impl<'s> Side<'s> {
    fn new(line_number: u32, content: &'s str) -> Self {
        Side {
            line_number,
            content,
            changes: Vec::new(),
        }
    }
}

#[derive(Debug, Serialize)]
struct Change<'c> {
    start: u32,
    end: u32,
    content: &'c str,
    highlight: Highlight,
    /// Whether this token differs between sides. Embedding renderers use
    /// this to mark novelty while still applying syntax-highlight colours
    /// to the surrounding unchanged tokens.
    novel: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
// TODO: use syntax::TokenKind and syntax::AtomKind instead of this merged enum,
// blocked by https://github.com/serde-rs/serde/issues/1402
enum Highlight {
    Delimiter,
    Normal,
    String,
    Type,
    Comment,
    Keyword,
    TreeSitterError,
}

impl Highlight {
    fn from_match(kind: &syntax::MatchKind) -> Self {
        use syntax::{AtomKind, MatchKind, TokenKind};

        let highlight = match kind {
            MatchKind::Ignored { highlight, .. } => highlight,
            MatchKind::UnchangedToken { highlight, .. } => highlight,
            MatchKind::Novel { highlight, .. } => highlight,
            MatchKind::NovelWord { highlight, .. } => highlight,
            MatchKind::UnchangedPartOfNovelItem { highlight, .. } => highlight,
        };

        match highlight {
            TokenKind::Delimiter => Self::Delimiter,
            TokenKind::Atom(atom) => match atom {
                AtomKind::String(StringKind::StringLiteral) => Self::String,
                AtomKind::String(StringKind::Text) => Self::Normal,
                AtomKind::Keyword => Self::Keyword,
                AtomKind::Comment => Self::Comment,
                AtomKind::Type => Self::Type,
                AtomKind::Normal => Self::Normal,
                AtomKind::CanIgnore => Self::Normal,
                AtomKind::TreeSitterError => Self::TreeSitterError,
            },
        }
    }
}

pub(crate) fn print_directory(diffs: Vec<DiffResult>, print_unchanged: bool) {
    let files = diffs
        .iter()
        .map(File::from)
        .filter(|f| print_unchanged || f.status != Status::Unchanged)
        .collect::<Vec<File>>();
    println!(
        "{}",
        serde_json::to_string(&files).expect("failed to serialize files")
    );
}

pub(crate) fn print(diff: &DiffResult) {
    let file = File::from(diff);
    println!(
        "{}",
        serde_json::to_string(&file).expect("failed to serialize file")
    )
}

/// Same JSON shape as `--display=json` would print, but delivered through
/// serde so an embedding caller can serialize it directly into their own
/// output stream without an intermediate `serde_json::Value`.
impl Serialize for DiffResult {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        File::from(self).serialize(serializer)
    }
}

fn add_changes_to_side<'s>(
    side: &mut Side<'s>,
    line_num: LineNumber,
    src_lines: &[&'s str],
    all_matches: &[MatchedPos],
) {
    let src_line = src_lines[line_num.0 as usize];

    // Emit every token on the line — novel or not — so the consumer can
    // render syntax-highlighted code with novelty markers overlaid. The
    // novel flag preserves the original "what actually changed" signal.
    for m in matches_for_line(all_matches, line_num) {
        side.changes.push(Change {
            start: m.pos.start_col,
            end: m.pos.end_col,
            content: &src_line[(m.pos.start_col as usize)..(m.pos.end_col as usize)],
            highlight: Highlight::from_match(&m.kind),
            novel: m.kind.is_novel(),
        })
    }
}

fn matches_for_line(matches: &[MatchedPos], line_num: LineNumber) -> Vec<&MatchedPos> {
    matches
        .iter()
        .filter(|m| m.pos.line == line_num)
        .collect()
}
