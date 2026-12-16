use std::ops::Range;

use super::{BLOCK_END, BLOCK_START, CREATED_NOTE};

pub(super) fn find_blocks(bytes: &[u8]) -> Result<Vec<Range<usize>>, ()> {
    let mut blocks = Vec::new();
    let mut open = None;
    let mut pos = 0;
    while pos < bytes.len() {
        let end = bytes[pos..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(bytes.len(), |i| pos + i + 1);
        let line = bytes[pos..end].trim_ascii();
        match open {
            None if line == BLOCK_START.as_bytes() => open = Some(pos),
            Some(start) if line == BLOCK_END.as_bytes() => {
                blocks.push(start..end);
                open = None;
            }
            _ => {}
        }
        pos = end;
    }
    match open {
        Some(_) => Err(()),
        None => Ok(blocks),
    }
}

pub(super) fn created_by_enable(bytes: &[u8]) -> bool {
    find_blocks(bytes).is_ok_and(|blocks| {
        blocks.into_iter().any(|range| {
            bytes[range]
                .split(|&b| b == b'\n')
                .any(|line| line.trim_ascii() == CREATED_NOTE.as_bytes())
        })
    })
}

pub(super) fn upsert_block(bytes: &[u8], block: &str) -> Result<Option<Vec<u8>>, ()> {
    let blocks = find_blocks(bytes)?;
    let Some(first) = blocks.first() else {
        let mut out = Vec::with_capacity(bytes.len() + block.len() + 1);
        out.extend_from_slice(bytes);
        if !out.is_empty() {
            out.push(b'\n');
        }
        out.extend_from_slice(block.as_bytes());
        return Ok(Some(out));
    };
    if blocks.len() == 1 && bytes[first.clone()] == *block.as_bytes() {
        return Ok(None);
    }
    let mut out = Vec::with_capacity(bytes.len() + block.len());
    out.extend_from_slice(&bytes[..first.start]);
    out.extend_from_slice(block.as_bytes());
    let mut cursor = first.end;
    for extra in &blocks[1..] {
        out.extend_from_slice(&bytes[cursor..extra.start]);
        cursor = extra.end;
    }
    out.extend_from_slice(&bytes[cursor..]);
    Ok(Some(out))
}

pub(super) fn remove_blocks(bytes: &[u8]) -> Result<Option<Vec<u8>>, ()> {
    let blocks = find_blocks(bytes)?;
    if blocks.is_empty() {
        return Ok(None);
    }
    let mut out = bytes.to_vec();
    for range in blocks.into_iter().rev() {
        let at_eof = range.end == out.len();
        let start = range.start;
        out.drain(range);
        if at_eof && start > 0 && out.last() == Some(&b'\n') {
            out.pop();
        }
    }
    Ok(Some(out))
}
