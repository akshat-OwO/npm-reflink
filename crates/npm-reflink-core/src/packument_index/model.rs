use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SliceRef {
    pub start: u64,
    pub len: u64,
    pub blake3_b64: String,
}

impl Serialize for SliceRef {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(3))?;
        seq.serialize_element(&self.start)?;
        seq.serialize_element(&self.len)?;
        seq.serialize_element(&self.blake3_b64)?;
        seq.end()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum AltVersion {
    SameAsKey,
    Missing,
    Different(Value),
}

#[derive(Debug, Clone, PartialEq)]
pub struct VersionEntry {
    pub key: String,
    pub start: u64,
    pub len: u64,
    pub blake3_b64: String,
    pub deprecated: bool,
    pub engines_idx: Option<usize>,
    pub alt_version: AltVersion,
}

impl Serialize for VersionEntry {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let has_alt = !matches!(self.alt_version, AltVersion::SameAsKey);
        let has_eng = self.engines_idx.is_some();
        let count = if has_alt {
            7
        } else if has_eng {
            6
        } else if self.deprecated {
            5
        } else {
            4
        };
        let mut seq = serializer.serialize_seq(Some(count))?;
        seq.serialize_element(&self.key)?;
        seq.serialize_element(&self.start)?;
        seq.serialize_element(&self.len)?;
        seq.serialize_element(&self.blake3_b64)?;
        if count >= 5 {
            seq.serialize_element(&u8::from(self.deprecated))?;
        }
        if count >= 6 {
            let eng: i64 = self
                .engines_idx
                .and_then(|idx| i64::try_from(idx).ok())
                .unwrap_or(-1);
            seq.serialize_element(&eng)?;
        }
        if count == 7 {
            match &self.alt_version {
                AltVersion::Missing => {
                    let empty: [Value; 0] = [];
                    seq.serialize_element(&empty)?;
                }
                AltVersion::Different(val) => {
                    seq.serialize_element(&[val])?;
                }
                AltVersion::SameAsKey => {}
            }
        }
        seq.end()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubVersionsIndex {
    pub keys: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub versions: Option<Vec<VersionEntry>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub other: BTreeMap<String, SliceRef>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PackumentIndex {
    pub v: u32,
    pub integrity: String,
    pub body_size: u64,
    pub keys: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dist_tags: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time: Option<Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub engines: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub versions: Option<Vec<VersionEntry>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub staged_versions: Option<SubVersionsIndex>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy_restrictions: Option<SubVersionsIndex>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub other: BTreeMap<String, SliceRef>,
}
