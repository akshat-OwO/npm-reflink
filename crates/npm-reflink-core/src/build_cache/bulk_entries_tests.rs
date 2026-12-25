use super::bulk_entries::{COMMON_ATTRIBUTES, Entry, FILE_ATTRIBUTES, FileFacts, parse};

const ERROR: u32 = 0x2000_0000;
const WITHOUT_ERROR: u32 = COMMON_ATTRIBUTES & !ERROR;
const FILE: u32 = 1;
const FOLDER: u32 = 2;
const SYMLINK: u32 = 5;
const COMPRESSED: u32 = 0x20;

#[derive(Clone)]
struct Raw {
    common: u32,
    error: Option<u32>,
    file: u32,
    kind: u32,
    flags: u32,
    name: &'static [u8],
    name_offset: Option<u32>,
}

const A_FILE: Raw = Raw {
    common: WITHOUT_ERROR,
    error: None,
    file: FILE_ATTRIBUTES,
    kind: FILE,
    flags: 0,
    name: b"index.js\0",
    name_offset: None,
};

impl Raw {
    fn bytes(&self) -> Vec<u8> {
        let mut tail = Vec::new();
        tail.extend(self.kind.to_ne_bytes());
        tail.extend(1_700_000_000_i64.to_ne_bytes());
        tail.extend(123_456_789_i64.to_ne_bytes());
        tail.extend(0o100_755_u32.to_ne_bytes());
        tail.extend(self.flags.to_ne_bytes());
        if self.file != 0 {
            tail.extend(42_i64.to_ne_bytes());
        }
        let after_name_reference = 8 + u32::try_from(tail.len()).unwrap();
        let error = self.error.map(u32::to_ne_bytes);
        let mut body = Vec::new();
        for word in [self.common, 0, 0, self.file, 0] {
            body.extend(word.to_ne_bytes());
        }
        body.extend(error.into_iter().flatten());
        body.extend(
            self.name_offset
                .unwrap_or(after_name_reference)
                .to_ne_bytes(),
        );
        body.extend(u32::try_from(self.name.len()).unwrap().to_ne_bytes());
        body.extend(tail);
        body.extend(self.name);
        body.resize(body.len().next_multiple_of(4), 0);
        let len = u32::try_from(body.len() + 4).unwrap();
        [len.to_ne_bytes().to_vec(), body].concat()
    }
}

fn parsed(buffer: &[u8], count: usize) -> Option<Vec<Entry>> {
    let mut entries = Vec::new();
    parse(buffer, count, &mut entries)?;
    Some(entries)
}

fn index_js() -> Entry {
    Entry {
        name: "index.js".into(),
        file: Some(FileFacts {
            size: 42,
            seconds: 1_700_000_000,
            nanos: 123_456_789,
            is_executable: true,
        }),
    }
}

#[test]
fn files_and_folders_are_read_from_one_buffer() {
    let folder = Raw {
        file: 0,
        kind: FOLDER,
        name: "日本\0".as_bytes(),
        ..A_FILE
    };
    let no_error = Raw {
        common: WITHOUT_ERROR | ERROR,
        error: Some(0),
        ..A_FILE
    };
    let old_bytes = [0xff; 64].to_vec();
    let buffer = [A_FILE.bytes(), folder.bytes(), no_error.bytes(), old_bytes].concat();
    let folder = Entry {
        name: "日本".into(),
        file: None,
    };
    assert_eq!(
        parsed(&buffer, 3),
        Some(vec![index_js(), folder, index_js()])
    );
    assert_eq!(parsed(&buffer, 4), None, "more entries than the buffer has");
}

#[test]
fn a_cut_off_entry_is_unclear() {
    let whole = A_FILE.bytes();
    for len in 0..whole.len() {
        assert_eq!(parsed(&whole[..len], 1), None, "buffer cut at {len}");
        let mut entry = whole.clone();
        entry[..4].copy_from_slice(&u32::try_from(len).unwrap().to_ne_bytes());
        let is_padding = len + 3 >= whole.len();
        assert_eq!(parsed(&entry, 1).is_some(), is_padding, "entry of {len}");
    }
}

#[test]
fn an_entry_that_is_not_a_plain_file_or_folder_is_unclear() {
    let of = |edit: fn(&mut Raw)| {
        let mut raw = A_FILE;
        edit(&mut raw);
        raw
    };
    let mut cases = vec![
        ("symlink", of(|raw| (raw.kind, raw.file) = (SYMLINK, 0))),
        ("unknown type", of(|raw| raw.kind = 0)),
        ("compressed", of(|raw| raw.flags = COMPRESSED)),
        ("file without a size", of(|raw| raw.file = 0)),
        ("empty name", of(|raw| raw.name = b"\0")),
        ("no name", of(|raw| raw.name = b"")),
        ("name without a NUL", of(|raw| raw.name = b"index.js")),
        ("NUL in the name", of(|raw| raw.name = b"in\0dex\0")),
        ("slash in the name", of(|raw| raw.name = b"../index.js\0")),
        (
            "name after the entry",
            of(|raw| raw.name_offset = Some(400)),
        ),
        (
            "name before it",
            of(|raw| raw.name_offset = Some(u32::MAX - 7)),
        ),
        (
            "error on the entry",
            of(|raw| (raw.common, raw.error) = (WITHOUT_ERROR | ERROR, Some(13))),
        ),
    ];
    for bit in (0..u32::BITS).filter(|bit| WITHOUT_ERROR & (1 << bit) != 0) {
        let missing = Raw {
            common: WITHOUT_ERROR & !(1 << bit),
            ..A_FILE
        };
        cases.push(("missing attribute", missing));
    }
    assert_eq!(parsed(&A_FILE.bytes(), 1), Some(vec![index_js()]));
    for (case, raw) in cases {
        assert_eq!(parsed(&raw.bytes(), 1), None, "{case}: {:x}", raw.common);
    }
}
