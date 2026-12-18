//! Library entry point for embedding difftastic's diff engine.
//!
//! The CLI in `main.rs` is intentionally untouched; this file declares the
//! same internal modules so the diff orchestration can be invoked
//! programmatically. The single public function is [`diff`], which takes
//! two byte slices plus a display path (used for language detection) and
//! returns a [`DiffResult`] that serializes (via serde) into the same JSON
//! shape as `difft --display=json` would produce.

#![allow(renamed_and_removed_lints)]
#![allow(clippy::type_complexity)]
#![allow(clippy::comparison_to_empty)]
#![allow(clippy::too_many_arguments)]
#![allow(clippy::if_same_then_else)]
#![allow(clippy::mutable_key_type)]
#![allow(unknown_lints)]
#![allow(clippy::manual_unwrap_or_default)]
#![allow(clippy::implicit_saturating_sub)]
#![allow(clippy::needless_as_bytes)]

pub mod conflicts;
pub mod constants;
pub mod diff;
pub mod display;
pub mod exit_codes;
pub mod files;
pub mod gitattributes;
pub mod hash;
pub mod line_parser;
pub mod lines;
pub mod options;
pub mod parse;
pub mod summary;
pub mod version;
pub mod words;

#[macro_use]
extern crate log;

#[cfg(feature = "full")]
use std::path::Path;

#[cfg(feature = "full")]
use typed_arena::Arena;

#[cfg(feature = "full")]
use crate::diff::changes::ChangeMap;
#[cfg(feature = "full")]
use crate::diff::sliders::fix_all_sliders;
#[cfg(feature = "full")]
use crate::diff::unchanged;
#[cfg(feature = "full")]
use crate::options::DiffOptions;
#[cfg(feature = "full")]
use crate::parse::guess_language::{guess, LanguageOverride};
#[cfg(any(test, feature = "full"))]
use crate::parse::syntax;
#[cfg(feature = "full")]
use crate::parse::syntax::init_next_prev;
#[cfg(feature = "full")]
use crate::parse::tree_sitter_parser as tsp;

pub use crate::summary::{DiffResult, FileContent, FileFormat};

#[cfg(feature = "full")]
use self::diff::shortest_path::{mark_syntax, ExceededGraphLimit};

/// Errors that prevent diffing from producing a structural result.
#[derive(Debug)]
pub enum DiffError {
    /// One of the input buffers is not valid UTF-8 (difftastic operates on
    /// text only; pass binary content through a separate code path).
    NotUtf8 {
        side: Side,
        source: std::str::Utf8Error,
    },
}

#[derive(Debug, Clone, Copy)]
pub enum Side {
    Lhs,
    Rhs,
}

impl std::fmt::Display for DiffError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DiffError::NotUtf8 { side, source } => {
                write!(f, "{side:?} side is not utf8: {source}")
            }
        }
    }
}

impl std::error::Error for DiffError {}

/// Diff two text buffers and return a structured result.
///
/// `display_path` is used both for language detection (file extension) and
/// for the `path` field in the serialized output. The contents may also be
/// inspected for shebang / mode-line hints.
///
/// Returns [`DiffError::NotUtf8`] if either side fails UTF-8 validation —
/// callers should fall back to a binary diff path in that case.
#[cfg(feature = "full")]
pub fn diff(display_path: &str, lhs_bytes: &[u8], rhs_bytes: &[u8]) -> Result<DiffResult, DiffError> {
    let lhs_src = std::str::from_utf8(lhs_bytes).map_err(|e| DiffError::NotUtf8 {
        side: Side::Lhs,
        source: e,
    })?;
    let rhs_src = std::str::from_utf8(rhs_bytes).map_err(|e| DiffError::NotUtf8 {
        side: Side::Rhs,
        source: e,
    })?;

    Ok(diff_str(display_path, lhs_src, rhs_src))
}

/// Same as [`diff`] but takes pre-validated `&str` sides — useful when the
/// caller already has text on hand and wants to skip the UTF-8 check.
#[cfg(feature = "full")]
pub fn diff_str(display_path: &str, lhs_src: &str, rhs_src: &str) -> DiffResult {
    let overrides: Vec<(LanguageOverride, Vec<glob::Pattern>)> = Vec::new();
    let diff_options = DiffOptions::default();

    let guess_src = if rhs_src.is_empty() { lhs_src } else { rhs_src };
    let language = guess(Path::new(display_path), guess_src, &overrides);
    let lang_config = language.map(|lang| (lang, tsp::from_language(lang)));

    if lhs_src == rhs_src {
        let file_format = match language {
            Some(language) => FileFormat::SupportedLanguage(language),
            None => FileFormat::PlainText,
        };
        return DiffResult {
            extra_info: None,
            display_path: display_path.to_owned(),
            file_format,
            lhs_src: FileContent::Text(String::new()),
            rhs_src: FileContent::Text(String::new()),
            lhs_positions: vec![],
            rhs_positions: vec![],
            hunks: vec![],
            has_byte_changes: None,
            has_syntactic_changes: false,
        };
    }

    let (file_format, lhs_positions, rhs_positions) = match lang_config {
        None => {
            let lhs_positions = line_parser::change_positions(lhs_src, rhs_src);
            let rhs_positions = line_parser::change_positions(rhs_src, lhs_src);
            (FileFormat::PlainText, lhs_positions, rhs_positions)
        }
        Some((language, lang_config)) => {
            let arena = Arena::new();
            match tsp::to_tree_with_limit(&diff_options, &lang_config, lhs_src, rhs_src) {
                Ok((lhs_tree, rhs_tree)) => match tsp::to_syntax_with_limit(
                    lhs_src,
                    rhs_src,
                    &lhs_tree,
                    &rhs_tree,
                    &arena,
                    &lang_config,
                    &diff_options,
                ) {
                    Ok((lhs, rhs)) => {
                        let mut change_map = ChangeMap::default();
                        let possibly_changed = unchanged::mark_unchanged(&lhs, &rhs, &mut change_map);

                        let mut exceeded_graph_limit = false;
                        for (lhs_section_nodes, rhs_section_nodes) in possibly_changed {
                            init_next_prev(&lhs_section_nodes);
                            init_next_prev(&rhs_section_nodes);
                            match mark_syntax(
                                lhs_section_nodes.first().copied(),
                                rhs_section_nodes.first().copied(),
                                &mut change_map,
                                diff_options.graph_limit,
                            ) {
                                Ok(()) => {}
                                Err(ExceededGraphLimit {}) => {
                                    exceeded_graph_limit = true;
                                    break;
                                }
                            }
                        }

                        if exceeded_graph_limit {
                            let lhs_positions = line_parser::change_positions(lhs_src, rhs_src);
                            let rhs_positions = line_parser::change_positions(rhs_src, lhs_src);
                            (
                                FileFormat::TextFallback {
                                    reason: "exceeded graph limit".into(),
                                },
                                lhs_positions,
                                rhs_positions,
                            )
                        } else {
                            fix_all_sliders(language, &lhs, &mut change_map);
                            fix_all_sliders(language, &rhs, &mut change_map);
                            let lhs_positions = syntax::change_positions(&lhs, &change_map);
                            let rhs_positions = syntax::change_positions(&rhs, &change_map);
                            (FileFormat::SupportedLanguage(language), lhs_positions, rhs_positions)
                        }
                    }
                    Err(tsp::ExceededParseErrorLimit(n)) => {
                        let lhs_positions = line_parser::change_positions(lhs_src, rhs_src);
                        let rhs_positions = line_parser::change_positions(rhs_src, lhs_src);
                        (
                            FileFormat::TextFallback {
                                reason: format!("{n} parse error(s), exceeded limit"),
                            },
                            lhs_positions,
                            rhs_positions,
                        )
                    }
                },
                Err(tsp::ExceededByteLimit(n)) => {
                    let lhs_positions = line_parser::change_positions(lhs_src, rhs_src);
                    let rhs_positions = line_parser::change_positions(rhs_src, lhs_src);
                    (
                        FileFormat::TextFallback {
                            reason: format!("{n} bytes exceeded limit"),
                        },
                        lhs_positions,
                        rhs_positions,
                    )
                }
            }
        }
    };

    DiffResult {
        extra_info: None,
        display_path: display_path.to_owned(),
        file_format,
        lhs_src: FileContent::Text(lhs_src.to_owned()),
        rhs_src: FileContent::Text(rhs_src.to_owned()),
        lhs_positions,
        rhs_positions,
        hunks: vec![],
        has_byte_changes: Some((lhs_src.len(), rhs_src.len())),
        has_syntactic_changes: true,
    }
}
