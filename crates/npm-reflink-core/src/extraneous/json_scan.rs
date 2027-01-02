use std::borrow::Cow;

pub(crate) struct Member {
    pub(crate) key: String,
    pub(crate) key_start: usize,
    pub(crate) value_start: usize,
    pub(crate) value_end: usize,
}

pub(crate) fn skip_ws(b: &[u8], mut i: usize) -> usize {
    while b
        .get(i)
        .is_some_and(|c| matches!(c, b' ' | b'\t' | b'\n' | b'\r'))
    {
        i += 1;
    }
    i
}

pub(crate) fn scan_string(b: &[u8], i: usize) -> Result<usize, String> {
    let mut j = i + 1;
    while let Some(offset) = memchr::memchr2(b'"', b'\\', b.get(j..).unwrap_or_default()) {
        j += offset;
        if b[j] == b'"' {
            return Ok(j + 1);
        }
        j += 2;
    }
    Err("unterminated string in the lockfile".to_owned())
}

fn decode_key(quoted: &[u8]) -> Result<Cow<'_, str>, String> {
    let text = std::str::from_utf8(quoted)
        .map_err(|_| "malformed object key in the lockfile".to_owned())?;
    if quoted.iter().all(|&c| c >= 0x20 && c != b'\\') {
        return Ok(Cow::Borrowed(&text[1..text.len() - 1]));
    }
    serde_json::from_str(text)
        .map(Cow::Owned)
        .map_err(|_| "malformed object key in the lockfile".to_owned())
}

fn skip_object(b: &[u8], i: usize) -> Result<usize, String> {
    let mut j = skip_ws(b, i + 1);
    if b.get(j) == Some(&b'}') {
        return Ok(j + 1);
    }
    loop {
        if b.get(j) != Some(&b'"') {
            return Err("malformed object key in the lockfile".to_owned());
        }
        let key_end = scan_string(b, j)?;
        decode_key(&b[j..key_end])?;
        let colon = skip_ws(b, key_end);
        if b.get(colon) != Some(&b':') {
            return Err("malformed object in the lockfile".to_owned());
        }
        j = skip_ws(b, scan_value(b, skip_ws(b, colon + 1))?);
        match b.get(j) {
            Some(b',') => j = skip_ws(b, j + 1),
            Some(b'}') => return Ok(j + 1),
            _ => return Err("malformed object in the lockfile".to_owned()),
        }
    }
}

fn scan_value(b: &[u8], i: usize) -> Result<usize, String> {
    match b.get(i) {
        Some(b'"') => scan_string(b, i),
        Some(b'{') => skip_object(b, i),
        Some(b'[') => {
            let mut j = skip_ws(b, i + 1);
            if b.get(j) == Some(&b']') {
                return Ok(j + 1);
            }
            loop {
                j = skip_ws(b, scan_value(b, j)?);
                match b.get(j) {
                    Some(b',') => j = skip_ws(b, j + 1),
                    Some(b']') => return Ok(j + 1),
                    _ => return Err("malformed array in the lockfile".to_owned()),
                }
            }
        }
        Some(_) => {
            let mut j = i;
            while b
                .get(j)
                .is_some_and(|c| !matches!(c, b',' | b'}' | b']' | b' ' | b'\t' | b'\n' | b'\r'))
            {
                j += 1;
            }
            if j == i {
                return Err("malformed value in the lockfile".to_owned());
            }
            Ok(j)
        }
        None => Err("truncated lockfile".to_owned()),
    }
}

pub(crate) fn object_members(b: &[u8], i: usize) -> Result<(Vec<Member>, usize), String> {
    let mut members = Vec::new();
    let mut j = skip_ws(b, i + 1);
    if b.get(j) == Some(&b'}') {
        return Ok((members, j + 1));
    }
    loop {
        if b.get(j) != Some(&b'"') {
            return Err("malformed object key in the lockfile".to_owned());
        }
        let key_end = scan_string(b, j)?;
        let key = decode_key(&b[j..key_end])?.into_owned();
        let colon = skip_ws(b, key_end);
        if b.get(colon) != Some(&b':') {
            return Err("malformed object in the lockfile".to_owned());
        }
        let value_start = skip_ws(b, colon + 1);
        let value_end = scan_value(b, value_start)?;
        members.push(Member {
            key,
            key_start: j,
            value_start,
            value_end,
        });
        j = skip_ws(b, value_end);
        match b.get(j) {
            Some(b',') => j = skip_ws(b, j + 1),
            Some(b'}') => return Ok((members, j + 1)),
            _ => return Err("malformed object in the lockfile".to_owned()),
        }
    }
}
