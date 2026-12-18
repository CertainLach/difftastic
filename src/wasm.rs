#[cfg(target_arch = "wasm32")]
use std::cell::RefCell;

use crate::external::{AtomKind, Node};
#[cfg(target_arch = "wasm32")]
use crate::external::{diff_nodes, diff_plain, Language, Parsed};

#[cfg(target_arch = "wasm32")]
thread_local! {
    static OUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

#[cfg(target_arch = "wasm32")]
#[no_mangle]
pub extern "C" fn dft_alloc(len: usize) -> *mut u8 {
    std::mem::ManuallyDrop::new(Vec::<u8>::with_capacity(len)).as_mut_ptr()
}

#[cfg(target_arch = "wasm32")]
#[no_mangle]
pub unsafe extern "C" fn dft_free(ptr: *mut u8, len: usize) {
    drop(unsafe { Vec::from_raw_parts(ptr, 0, len) });
}

#[cfg(target_arch = "wasm32")]
#[no_mangle]
pub extern "C" fn dft_out() -> *const u8 {
    OUT.with(|out| out.borrow().as_ptr())
}

#[cfg(target_arch = "wasm32")]
unsafe fn bytes<'a>(ptr: *const u8, len: usize) -> &'a [u8] {
    if len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(ptr, len) }
    }
}

#[cfg(target_arch = "wasm32")]
unsafe fn text<'a>(what: &str, ptr: *const u8, len: usize) -> Result<&'a str, String> {
    std::str::from_utf8(unsafe { bytes(ptr, len) }).map_err(|e| format!("{what} is not UTF-8: {e}"))
}

fn kind(value: u32) -> Result<AtomKind, String> {
    Ok(match value {
        0 => AtomKind::Normal,
        1 => AtomKind::String,
        2 => AtomKind::Text,
        3 => AtomKind::Type,
        4 => AtomKind::Keyword,
        5 => AtomKind::Comment,
        6 => AtomKind::Error,
        7 => AtomKind::CanIgnore,
        _ => return Err(format!("unknown atom kind {value}")),
    })
}

fn take<'a>(words: &'a [u32], at: &mut usize, n: usize) -> Result<&'a [u32], String> {
    let slice = words
        .get(*at..*at + n)
        .ok_or_else(|| format!("node at word {} is truncated", *at))?;
    *at += n;
    Ok(slice)
}

fn node(words: &[u32], at: &mut usize) -> Result<Node, String> {
    let range = |a: u32, b: u32| a as usize..b as usize;
    match take(words, at, 1)?[0] {
        0 => {
            let w = take(words, at, 3)?;
            Ok(Node::Atom {
                range: range(w[0], w[1]),
                kind: kind(w[2])?,
            })
        }
        1 => {
            let w = take(words, at, 5)?;
            let count = w[4] as usize;
            if count > (words.len() - *at) / 4 {
                return Err(format!("list before word {} has too many children", *at));
            }
            let children = (0..count).map(|_| node(words, at)).collect::<Result<_, _>>()?;
            Ok(Node::List {
                open: range(w[0], w[1]),
                children,
                close: range(w[2], w[3]),
            })
        }
        tag => Err(format!("unknown node tag {tag}")),
    }
}

fn nodes(raw: &[u8]) -> Result<Vec<Node>, String> {
    if raw.len() % 4 != 0 {
        return Err("node buffer length is not a multiple of 4".to_owned());
    }
    let words: Vec<u32> = raw
        .chunks_exact(4)
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect();
    let mut at = 0;
    let mut out = vec![];
    while at < words.len() {
        out.push(node(&words, &mut at)?);
    }
    Ok(out)
}

#[cfg(target_arch = "wasm32")]
fn finish(result: Result<Vec<u8>, String>) -> i32 {
    let (bytes, sign) = match result {
        Ok(json) => (json, 1),
        Err(message) => (message.into_bytes(), -1),
    };
    let len = bytes.len() as i32;
    OUT.with(|out| *out.borrow_mut() = bytes);
    sign * len
}

#[cfg(target_arch = "wasm32")]
fn json(result: &crate::DiffResult) -> Result<Vec<u8>, String> {
    serde_json::to_vec(result).map_err(|e| e.to_string())
}

#[cfg(target_arch = "wasm32")]
#[no_mangle]
pub unsafe extern "C" fn dft_diff_nodes(
    path: *const u8,
    path_len: usize,
    language: *const u8,
    language_len: usize,
    prefer_outer_delimiter: u32,
    lhs: *const u8,
    lhs_len: usize,
    lhs_nodes: *const u8,
    lhs_nodes_len: usize,
    lhs_errors: u32,
    rhs: *const u8,
    rhs_len: usize,
    rhs_nodes: *const u8,
    rhs_nodes_len: usize,
    rhs_errors: u32,
) -> i32 {
    finish((|| {
        let path = unsafe { text("path", path, path_len) }?;
        let name = unsafe { text("language", language, language_len) }?;
        let lhs_src = unsafe { text("lhs", lhs, lhs_len) }?;
        let rhs_src = unsafe { text("rhs", rhs, rhs_len) }?;
        let lhs_nodes = nodes(unsafe { bytes(lhs_nodes, lhs_nodes_len) })?;
        let rhs_nodes = nodes(unsafe { bytes(rhs_nodes, rhs_nodes_len) })?;
        let result = diff_nodes(
            path,
            &Language {
                name,
                prefer_outer_delimiter: prefer_outer_delimiter != 0,
            },
            Parsed {
                src: lhs_src,
                nodes: &lhs_nodes,
                parse_errors: lhs_errors as usize,
            },
            Parsed {
                src: rhs_src,
                nodes: &rhs_nodes,
                parse_errors: rhs_errors as usize,
            },
        )
        .map_err(|e| e.to_string())?;
        json(&result)
    })())
}

#[cfg(target_arch = "wasm32")]
#[no_mangle]
pub unsafe extern "C" fn dft_diff_plain(
    path: *const u8,
    path_len: usize,
    lhs: *const u8,
    lhs_len: usize,
    rhs: *const u8,
    rhs_len: usize,
) -> i32 {
    finish((|| {
        let path = unsafe { text("path", path, path_len) }?;
        let lhs = unsafe { text("lhs", lhs, lhs_len) }?;
        let rhs = unsafe { text("rhs", rhs, rhs_len) }?;
        json(&diff_plain(path, lhs, rhs))
    })())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    #[test]
    fn a_preorder_buffer_decodes_into_nested_nodes() {
        let decoded = nodes(&raw(&[1, 0, 1, 4, 5, 2, 0, 1, 2, 0, 0, 2, 3, 5, 0, 5, 6, 4])).unwrap();
        assert_eq!(
            decoded,
            vec![
                Node::List {
                    open: 0..1,
                    children: vec![
                        Node::Atom {
                            range: 1..2,
                            kind: AtomKind::Normal,
                        },
                        Node::Atom {
                            range: 2..3,
                            kind: AtomKind::Comment,
                        },
                    ],
                    close: 4..5,
                },
                Node::Atom {
                    range: 5..6,
                    kind: AtomKind::Keyword,
                },
            ]
        );
        assert_eq!(nodes(&[]).unwrap(), vec![]);
    }

    #[test]
    fn malformed_buffers_are_errors() {
        assert!(nodes(&[0, 0, 0]).is_err());
        assert!(nodes(&raw(&[0, 1, 2])).is_err());
        assert!(nodes(&raw(&[2, 0, 0, 0])).is_err());
        assert!(nodes(&raw(&[0, 0, 0, 8])).is_err());
        assert!(nodes(&raw(&[1, 0, 0, 0, 0, 1])).is_err());
        assert!(nodes(&raw(&[1, 0, 0, 0, 0, u32::MAX, 0, 0, 0, 0])).is_err());
    }
}
