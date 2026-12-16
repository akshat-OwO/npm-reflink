use super::*;

pub fn build_from_bytes(
    integrity: Integrity,
    bytes: &[u8],
) -> Result<PackumentIndex, PackumentIndexError> {
    let err = |reason: String| PackumentIndexError::NotIndexable { integrity, reason };
    let mut scanner = JsonScanner::new(bytes);
    scanner.skip_ws();
    scanner.expect_byte(b'{').map_err(err)?;

    let mut keys: Vec<String> = Vec::new();
    let mut key_positions: BTreeMap<String, usize> = BTreeMap::new();
    let mut name: Option<Value> = None;
    let mut dist_tags: Option<Value> = None;
    let mut time: Option<Value> = None;
    let mut engines_table = EnginesTable::default();
    let mut versions: Option<Vec<VersionEntry>> = None;
    let mut staged_versions: Option<SubVersionsIndex> = None;
    let mut policy_restrictions: Option<SubVersionsIndex> = None;
    let mut other: BTreeMap<String, SliceRef> = BTreeMap::new();

    scanner.skip_ws();
    if scanner.peek() != Some(b'}') {
        loop {
            scanner.skip_ws();
            let key = scanner.read_string().map_err(err)?;
            scanner.skip_ws();
            scanner.expect_byte(b':').map_err(err)?;
            scanner.skip_ws();
            let val_start = scanner.pos;
            let val_end = scanner.scan_value(0).map_err(err)?;
            let slice = &bytes[val_start..val_end];

            if !key_positions.contains_key(&key) {
                key_positions.insert(key.clone(), keys.len());
                keys.push(key.clone());
            }

            other.remove(&key);
            match key.as_str() {
                "name" => {
                    name = Some(parse_json_value(slice).map_err(err)?);
                }
                "dist-tags" => {
                    dist_tags = Some(parse_json_value(slice).map_err(err)?);
                }
                "time" => {
                    time = Some(parse_json_value(slice).map_err(err)?);
                }
                "versions" => {
                    if is_json_object(slice) {
                        versions = Some(
                            scan_versions_map(bytes, val_start, val_end, &mut engines_table)
                                .map_err(err)?,
                        );
                    } else {
                        return Err(err("`versions` field is not a JSON object".to_owned()));
                    }
                }
                "stagedVersions" => {
                    if is_json_object(slice) {
                        staged_versions = Some(
                            scan_sub_versions_object(
                                bytes,
                                val_start,
                                val_end,
                                false,
                                &mut engines_table,
                            )
                            .map_err(err)?,
                        );
                    } else {
                        staged_versions = None;
                        other.insert(key, make_slice_ref(val_start, slice));
                    }
                }
                "policyRestrictions" => {
                    if is_json_object(slice) {
                        policy_restrictions = Some(
                            scan_sub_versions_object(
                                bytes,
                                val_start,
                                val_end,
                                true,
                                &mut engines_table,
                            )
                            .map_err(err)?,
                        );
                    } else {
                        policy_restrictions = None;
                        other.insert(key, make_slice_ref(val_start, slice));
                    }
                }
                _ => {
                    other.insert(key, make_slice_ref(val_start, slice));
                }
            }

            scanner.skip_ws();
            match scanner.peek() {
                Some(b',') => {
                    scanner.pos += 1;
                }
                Some(b'}') => break,
                _ => {
                    return Err(err(
                        "expected `,` or `}` in packument root object".to_owned()
                    ));
                }
            }
        }
    }
    scanner.expect_byte(b'}').map_err(err)?;
    scanner.skip_ws();
    if scanner.pos != bytes.len() {
        return Err(err("trailing data after packument JSON".to_owned()));
    }

    Ok(PackumentIndex {
        v: PACKUMENT_INDEX_FORMAT_VERSION,
        integrity: integrity.to_sri(),
        body_size: bytes.len() as u64,
        keys,
        name,
        dist_tags,
        time,
        engines: engines_table.values,
        versions,
        staged_versions,
        policy_restrictions,
        other,
    })
}

fn scan_sub_versions_object(
    bytes: &[u8],
    obj_start: usize,
    obj_end: usize,
    keep_message: bool,
    engines_table: &mut EnginesTable,
) -> Result<SubVersionsIndex, String> {
    let mut scanner = JsonScanner::new_slice(bytes, obj_start, obj_end);
    scanner.skip_ws();
    scanner.expect_byte(b'{')?;

    let mut keys: Vec<String> = Vec::new();
    let mut key_positions: BTreeMap<String, usize> = BTreeMap::new();
    let mut message: Option<Value> = None;
    let mut versions: Option<Vec<VersionEntry>> = None;
    let mut other: BTreeMap<String, SliceRef> = BTreeMap::new();

    scanner.skip_ws();
    if scanner.peek() != Some(b'}') {
        loop {
            scanner.skip_ws();
            let key = scanner.read_string()?;
            scanner.skip_ws();
            scanner.expect_byte(b':')?;
            scanner.skip_ws();
            let val_start = scanner.pos;
            let val_end = scanner.scan_value(1)?;
            let slice = &bytes[val_start..val_end];

            if !key_positions.contains_key(&key) {
                key_positions.insert(key.clone(), keys.len());
                keys.push(key.clone());
            }
            other.remove(&key);

            if key == "versions" && is_json_object(slice) {
                versions = Some(scan_versions_map(bytes, val_start, val_end, engines_table)?);
            } else if keep_message && key == "message" {
                message = Some(parse_json_value(slice)?);
            } else {
                if key == "versions" {
                    versions = None;
                } else if keep_message && key == "message" {
                    message = None;
                }
                other.insert(key, make_slice_ref(val_start, slice));
            }

            scanner.skip_ws();
            match scanner.peek() {
                Some(b',') => scanner.pos += 1,
                Some(b'}') => break,
                _ => return Err("expected `,` or `}` in sub-versions object".to_owned()),
            }
        }
    }
    scanner.expect_byte(b'}')?;
    Ok(SubVersionsIndex {
        keys,
        message,
        versions,
        other,
    })
}

fn scan_versions_map(
    bytes: &[u8],
    obj_start: usize,
    obj_end: usize,
    engines_table: &mut EnginesTable,
) -> Result<Vec<VersionEntry>, String> {
    let mut scanner = JsonScanner::new_slice(bytes, obj_start, obj_end);
    scanner.skip_ws();
    scanner.expect_byte(b'{')?;

    let mut entries: Vec<VersionEntry> = Vec::new();
    let mut index_by_key: BTreeMap<String, usize> = BTreeMap::new();

    scanner.skip_ws();
    if scanner.peek() != Some(b'}') {
        loop {
            scanner.skip_ws();
            let ver_key = scanner.read_string()?;
            scanner.skip_ws();
            scanner.expect_byte(b':')?;
            scanner.skip_ws();
            let val_start = scanner.pos;
            let val_end = scanner.scan_value(1)?;
            let slice = &bytes[val_start..val_end];

            if !is_json_object(slice) {
                return Err(format!("version `{ver_key}` manifest is not a JSON object"));
            }

            let entry = scan_version_manifest(bytes, &ver_key, val_start, val_end, engines_table)?;
            if let Some(&existing_idx) = index_by_key.get(&ver_key) {
                entries[existing_idx] = entry;
            } else {
                index_by_key.insert(ver_key, entries.len());
                entries.push(entry);
            }

            scanner.skip_ws();
            match scanner.peek() {
                Some(b',') => scanner.pos += 1,
                Some(b'}') => break,
                _ => return Err("expected `,` or `}` in `versions` object".to_owned()),
            }
        }
    }
    scanner.expect_byte(b'}')?;
    Ok(entries)
}

fn scan_version_manifest(
    bytes: &[u8],
    ver_key: &str,
    obj_start: usize,
    obj_end: usize,
    engines_table: &mut EnginesTable,
) -> Result<VersionEntry, String> {
    let slice = &bytes[obj_start..obj_end];
    let mut scanner = JsonScanner::new_slice(bytes, obj_start, obj_end);
    scanner.skip_ws();
    scanner.expect_byte(b'{')?;

    let mut deprecated = false;
    let mut engines_val: Option<Value> = None;
    let mut version_val: Option<Value> = None;

    scanner.skip_ws();
    if scanner.peek() != Some(b'}') {
        loop {
            scanner.skip_ws();
            let field = scanner.read_string()?;
            scanner.skip_ws();
            scanner.expect_byte(b':')?;
            scanner.skip_ws();
            let val_start = scanner.pos;
            let val_end = scanner.scan_value(2)?;
            let val_slice = &bytes[val_start..val_end];

            match field.as_str() {
                "deprecated" => {
                    let parsed = parse_json_value(val_slice)?;
                    deprecated = is_js_truthy(&parsed);
                }
                "engines" => {
                    let parsed = parse_json_value(val_slice)?;
                    if is_js_truthy(&parsed) {
                        engines_val = Some(parsed);
                    } else {
                        engines_val = None;
                    }
                }
                "version" => {
                    version_val = Some(parse_json_value(val_slice)?);
                }
                _ => {}
            }

            scanner.skip_ws();
            match scanner.peek() {
                Some(b',') => scanner.pos += 1,
                Some(b'}') => break,
                _ => return Err(format!("expected `,` or `}}` in version `{ver_key}`")),
            }
        }
    }
    scanner.expect_byte(b'}')?;

    let engines_idx = engines_val
        .map(|val| engines_table.intern(val))
        .transpose()?;
    let alt_version = match version_val {
        None => AltVersion::Missing,
        Some(Value::String(ref s)) if s == ver_key => AltVersion::SameAsKey,
        Some(other_val) => AltVersion::Different(other_val),
    };

    let digest = blake3::hash(slice);
    Ok(VersionEntry {
        key: ver_key.to_owned(),
        start: obj_start as u64,
        len: slice.len() as u64,
        blake3_b64: BASE64_STANDARD.encode(digest.as_bytes()),
        deprecated,
        engines_idx,
        alt_version,
    })
}

#[derive(Default)]
struct EnginesTable {
    by_json: BTreeMap<String, usize>,
    values: Vec<Value>,
}

impl EnginesTable {
    fn intern(&mut self, value: Value) -> Result<usize, String> {
        let canonical =
            serde_json::to_string(&value).map_err(|e| format!("failed to encode engines: {e}"))?;
        if let Some(&idx) = self.by_json.get(&canonical) {
            return Ok(idx);
        }
        let idx = self.values.len();
        self.by_json.insert(canonical, idx);
        self.values.push(value);
        Ok(idx)
    }
}

fn is_js_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn is_json_object(slice: &[u8]) -> bool {
    slice.first() == Some(&b'{')
}

fn parse_json_value(slice: &[u8]) -> Result<Value, String> {
    serde_json::from_slice(slice).map_err(|e| format!("invalid JSON value: {e}"))
}

fn make_slice_ref(start: usize, slice: &[u8]) -> SliceRef {
    let digest = blake3::hash(slice);
    SliceRef {
        start: start as u64,
        len: slice.len() as u64,
        blake3_b64: BASE64_STANDARD.encode(digest.as_bytes()),
    }
}
