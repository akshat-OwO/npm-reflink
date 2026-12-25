use std::{
    ffi::{OsStr, OsString},
    os::unix::ffi::OsStrExt as _,
};

const RETURNED: u32 = 0x8000_0000;
const ERROR: u32 = 0x2000_0000;
const NAME: u32 = 0x1;
const KIND: u32 = 0x8;
const MODIFIED: u32 = 0x400;
const MODE: u32 = 0x2_0000;
const FLAGS: u32 = 0x4_0000;
const REQUIRED: u32 = RETURNED | NAME | KIND | MODIFIED | MODE | FLAGS;
pub(super) const COMMON_ATTRIBUTES: u32 = REQUIRED | ERROR;
pub(super) const FILE_ATTRIBUTES: u32 = 0x200;
const REGULAR_FILE: u32 = 1;
const FOLDER: u32 = 2;

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Entry {
    pub(super) name: OsString,
    pub(super) file: Option<FileFacts>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct FileFacts {
    pub(super) size: i64,
    pub(super) seconds: i64,
    pub(super) nanos: i64,
    pub(super) is_executable: bool,
}

pub(super) fn parse(mut buffer: &[u8], count: usize, entries: &mut Vec<Entry>) -> Option<()> {
    for _ in 0..count {
        let len = usize::try_from(u32::from_ne_bytes(*buffer.first_chunk()?)).ok()?;
        let (entry, rest) = buffer.split_at_checked(len)?;
        entries.push(parse_entry(entry)?);
        buffer = rest;
    }
    Some(())
}

fn parse_entry(mut entry: &[u8]) -> Option<Entry> {
    let fields = &mut entry;
    let _len = take::<4>(fields)?;
    let common = u32::from_ne_bytes(take(fields)?);
    let _volume_and_folder = take::<8>(fields)?;
    let file = u32::from_ne_bytes(take(fields)?);
    let _fork = take::<4>(fields)?;
    let failed = common & ERROR != 0 && take(fields)? != [0; 4];
    if failed || common & !ERROR != REQUIRED {
        return None;
    }
    let from_name = *fields;
    let name_offset = usize::try_from(u32::from_ne_bytes(take(fields)?)).ok()?;
    let name_len = usize::try_from(u32::from_ne_bytes(take(fields)?)).ok()?;
    let name = from_name.get(name_offset..)?.get(..name_len)?;
    let name = name.strip_suffix(&[0])?;
    if name.is_empty() || name.contains(&0) || name.contains(&b'/') {
        return None;
    }
    let kind = u32::from_ne_bytes(take(fields)?);
    let seconds = i64::from_ne_bytes(take(fields)?);
    let nanos = i64::from_ne_bytes(take(fields)?);
    let mode = u32::from_ne_bytes(take(fields)?);
    let flags = u32::from_ne_bytes(take(fields)?);
    let file = match kind {
        FOLDER => None,
        REGULAR_FILE if file == FILE_ATTRIBUTES && flags == 0 => Some(FileFacts {
            size: i64::from_ne_bytes(take(fields)?),
            seconds,
            nanos,
            is_executable: mode & 0o100 != 0,
        }),
        _ => return None,
    };
    Some(Entry {
        name: OsStr::from_bytes(name).to_owned(),
        file,
    })
}

fn take<const N: usize>(fields: &mut &[u8]) -> Option<[u8; N]> {
    let (field, rest) = fields.split_first_chunk()?;
    *fields = rest;
    Some(*field)
}
