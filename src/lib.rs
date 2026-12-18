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
pub mod external;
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

#[cfg(any(target_arch = "wasm32", test))]
mod wasm;

#[macro_use]
extern crate log;

#[cfg(feature = "full")]
use std::path::Path;

#[cfg(feature = "full")]
use typed_arena::Arena;

use crate::diff::changes::ChangeMap;
use crate::diff::shortest_path::{mark_syntax, ExceededGraphLimit};
use crate::diff::sliders::fix_all_sliders_with;
#[cfg(feature = "full")]
use crate::diff::sliders::prefer_outer_delimiter;
use crate::diff::unchanged;
use crate::options::DiffOptions;
#[cfg(feature = "full")]
use crate::parse::guess_language::{guess, LanguageOverride};
use crate::parse::syntax::{self, init_next_prev, Syntax};
#[cfg(feature = "full")]
use crate::parse::tree_sitter_parser as tsp;

pub use crate::summary::{DiffResult, FileContent, FileFormat};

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

    let Some(language) = language else {
        if lhs_src == rhs_src {
            return unchanged_result(display_path, FileFormat::PlainText);
        }
        return text_result(display_path, FileFormat::PlainText, lhs_src, rhs_src);
    };
    if lhs_src == rhs_src {
        return unchanged_result(display_path, FileFormat::SupportedLanguage(language));
    }

    let lang_config = tsp::from_language(language);
    let arena = Arena::new();
    match tsp::to_tree_with_limit(&diff_options, lang_config, lhs_src, rhs_src) {
        Ok((lhs_tree, rhs_tree)) => match tsp::to_syntax_with_limit(
            lhs_src,
            rhs_src,
            &lhs_tree,
            &rhs_tree,
            &arena,
            lang_config,
            &diff_options,
        ) {
            Ok((lhs, rhs)) => syntax_result(
                display_path,
                FileFormat::SupportedLanguage(language),
                prefer_outer_delimiter(language),
                lhs_src,
                rhs_src,
                &lhs,
                &rhs,
            ),
            Err(tsp::ExceededParseErrorLimit(n)) => text_result(
                display_path,
                FileFormat::TextFallback {
                    reason: format!("{n} parse error(s), exceeded limit"),
                },
                lhs_src,
                rhs_src,
            ),
        },
        Err(tsp::ExceededByteLimit(n)) => text_result(
            display_path,
            FileFormat::TextFallback {
                reason: format!("{n} bytes exceeded limit"),
            },
            lhs_src,
            rhs_src,
        ),
    }
}

pub(crate) fn unchanged_result(display_path: &str, file_format: FileFormat) -> DiffResult {
    DiffResult {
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
    }
}

pub(crate) fn text_result(
    display_path: &str,
    file_format: FileFormat,
    lhs_src: &str,
    rhs_src: &str,
) -> DiffResult {
    changed_result(
        display_path,
        file_format,
        lhs_src,
        rhs_src,
        line_parser::change_positions(lhs_src, rhs_src),
        line_parser::change_positions(rhs_src, lhs_src),
    )
}

pub(crate) fn syntax_result<'a>(
    display_path: &str,
    file_format: FileFormat,
    prefer_outer_delimiter: bool,
    lhs_src: &str,
    rhs_src: &str,
    lhs: &[&'a Syntax<'a>],
    rhs: &[&'a Syntax<'a>],
) -> DiffResult {
    let diff_options = DiffOptions::default();
    let mut change_map = ChangeMap::default();
    for (lhs_section_nodes, rhs_section_nodes) in unchanged::mark_unchanged(lhs, rhs, &mut change_map) {
        init_next_prev(&lhs_section_nodes);
        init_next_prev(&rhs_section_nodes);
        if let Err(ExceededGraphLimit {}) = mark_syntax(
            lhs_section_nodes.first().copied(),
            rhs_section_nodes.first().copied(),
            &mut change_map,
            diff_options.graph_limit,
        ) {
            return text_result(
                display_path,
                FileFormat::TextFallback {
                    reason: "exceeded graph limit".into(),
                },
                lhs_src,
                rhs_src,
            );
        }
    }

    fix_all_sliders_with(prefer_outer_delimiter, lhs, &mut change_map);
    fix_all_sliders_with(prefer_outer_delimiter, rhs, &mut change_map);
    changed_result(
        display_path,
        file_format,
        lhs_src,
        rhs_src,
        syntax::change_positions(lhs, &change_map),
        syntax::change_positions(rhs, &change_map),
    )
}

fn changed_result(
    display_path: &str,
    file_format: FileFormat,
    lhs_src: &str,
    rhs_src: &str,
    lhs_positions: Vec<syntax::MatchedPos>,
    rhs_positions: Vec<syntax::MatchedPos>,
) -> DiffResult {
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
