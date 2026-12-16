use super::*;

#[derive(Debug, Clone)]
pub(in crate::eligibility) enum IniValue {
    Bool(bool),
    Null,
    String(String),
    Array(Vec<IniScalar>),
    IrregularArray,
    Object,
}

#[derive(Debug, Clone)]
pub(in crate::eligibility) enum IniScalar {
    Bool(bool),
    Null,
    String(String),
}

#[derive(Debug, Clone, Copy)]
pub(super) enum IniNode {
    Scalar(usize),
    Object(usize),
    Array(usize),
}

#[derive(Debug, Default)]
pub(super) struct IniObject {
    pub(in crate::eligibility) entries: Vec<(String, IniNode)>,
}

impl IniObject {
    pub(in crate::eligibility) fn get(&self, key: &str) -> Option<IniNode> {
        self.entries.iter().find(|(k, _)| k == key).map(|(_, v)| *v)
    }

    pub(in crate::eligibility) fn set(&mut self, key: &str, value: IniNode) {
        match self.entries.iter_mut().find(|(k, _)| k == key) {
            Some((_, slot)) => *slot = value,
            None => self.entries.push((key.to_owned(), value)),
        }
    }

    pub(in crate::eligibility) fn remove(&mut self, key: &str) {
        self.entries.retain(|(k, _)| k != key);
    }

    pub(in crate::eligibility) fn keys(&self) -> Vec<String> {
        let mut index_keys: Vec<(u32, &str)> = self
            .entries
            .iter()
            .filter_map(|(k, _)| js_array_index(k).map(|idx| (idx, k.as_str())))
            .collect();
        index_keys.sort_unstable();
        index_keys
            .into_iter()
            .map(|(_, k)| k.to_owned())
            .chain(
                self.entries
                    .iter()
                    .filter(|(k, _)| js_array_index(k).is_none())
                    .map(|(k, _)| k.clone()),
            )
            .collect()
    }
}

#[derive(Debug)]
struct IniArray {
    pub(in crate::eligibility) items: BTreeMap<u32, IniNode>,
    length: u32,
    props: usize,
}

#[derive(Debug)]
pub(super) struct IniTree {
    scalars: Vec<IniScalar>,
    pub(super) objects: Vec<IniObject>,
    arrays: Vec<IniArray>,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum IniTarget {
    Object(usize),
    Array(usize),
    Null,
    Ignored,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum IniSlot {
    Object(usize),
    Element(usize, u32),
    Length(usize),
    Ignored,
}

impl IniTree {
    pub(in crate::eligibility) fn new() -> Self {
        Self {
            scalars: Vec::new(),
            objects: vec![IniObject::default()],
            arrays: Vec::new(),
        }
    }

    fn new_scalar(&mut self, value: IniScalar) -> IniNode {
        self.scalars.push(value);
        IniNode::Scalar(self.scalars.len() - 1)
    }

    pub(super) fn new_object(&mut self) -> usize {
        self.objects.push(IniObject::default());
        self.objects.len() - 1
    }

    fn new_array(&mut self, first: Option<IniNode>) -> IniNode {
        let props = self.new_object();
        let items: BTreeMap<u32, IniNode> = first.into_iter().map(|node| (0, node)).collect();
        let length = u32::from(!items.is_empty());
        self.arrays.push(IniArray {
            items,
            length,
            props,
        });
        IniNode::Array(self.arrays.len() - 1)
    }

    pub(super) fn scalar(&self, node: IniNode) -> Option<&IniScalar> {
        match node {
            IniNode::Scalar(idx) => self.scalars.get(idx),
            IniNode::Object(_) | IniNode::Array(_) => None,
        }
    }

    pub(super) fn is_null(&self, node: IniNode) -> bool {
        matches!(self.scalar(node), Some(IniScalar::Null))
    }

    pub(super) fn is_js_object(&self, node: IniNode) -> bool {
        !matches!(
            self.scalar(node),
            Some(IniScalar::Bool(_) | IniScalar::String(_))
        )
    }

    pub(super) fn is_truthy(&self, node: IniNode) -> bool {
        match self.scalar(node) {
            None => true,
            Some(IniScalar::Bool(b)) => *b,
            Some(IniScalar::Null) => false,
            Some(IniScalar::String(s)) => !s.is_empty(),
        }
    }

    pub(super) fn target_of(&self, node: IniNode) -> IniTarget {
        match node {
            IniNode::Object(idx) => IniTarget::Object(idx),
            IniNode::Array(idx) => IniTarget::Array(idx),
            IniNode::Scalar(_) if self.is_null(node) => IniTarget::Null,
            IniNode::Scalar(_) => IniTarget::Ignored,
        }
    }

    pub(in crate::eligibility) fn slot(
        &self,
        target: IniTarget,
        key: &str,
    ) -> Result<IniSlot, String> {
        match target {
            IniTarget::Object(idx) => Ok(IniSlot::Object(idx)),
            IniTarget::Array(arr) if key == "length" => Ok(IniSlot::Length(arr)),
            IniTarget::Array(arr) => Ok(match js_array_index(key) {
                Some(index) => IniSlot::Element(arr, index),
                None => self
                    .arrays
                    .get(arr)
                    .map_or(IniSlot::Ignored, |a| IniSlot::Object(a.props)),
            }),
            IniTarget::Null => Err(format!(
                "npm's `ini` throws setting `{key}` on a `null` `.npmrc` value"
            )),
            IniTarget::Ignored => Ok(IniSlot::Ignored),
        }
    }

    pub(in crate::eligibility) fn get(&self, slot: IniSlot, key: &str) -> Option<IniNode> {
        match slot {
            IniSlot::Object(idx) => self.objects.get(idx)?.get(key),
            IniSlot::Element(arr, index) => self.arrays.get(arr)?.items.get(&index).copied(),
            IniSlot::Length(_) | IniSlot::Ignored => None,
        }
    }

    pub(in crate::eligibility) fn set(&mut self, slot: IniSlot, key: &str, node: IniNode) {
        match slot {
            IniSlot::Object(idx) => {
                if let Some(obj) = self.objects.get_mut(idx) {
                    obj.set(key, node);
                }
            }
            IniSlot::Element(arr, index) => {
                if let Some(arr) = self.arrays.get_mut(arr) {
                    arr.items.insert(index, node);
                    arr.length = arr.length.max(index.saturating_add(1));
                }
            }
            IniSlot::Length(_) | IniSlot::Ignored => {}
        }
    }

    pub(super) fn set_length(&mut self, arr: usize, value: &IniScalar) -> Result<(), String> {
        let number = match value {
            IniScalar::Bool(b) => f64::from(u8::from(*b)),
            IniScalar::Null => 0.0,
            IniScalar::String(s) => js_string_to_number(s),
        };
        if !(number.fract() == 0.0 && (0.0..=f64::from(u32::MAX)).contains(&number)) {
            return Err(format!(
                "npm's `ini` throws setting an `.npmrc` array's `length` to `{}`",
                match value {
                    IniScalar::Bool(b) => b.to_string(),
                    IniScalar::Null => "null".to_owned(),
                    IniScalar::String(s) => s.clone(),
                }
            ));
        }
        let length = number as u32;
        if let Some(arr) = self.arrays.get_mut(arr) {
            drop(arr.items.split_off(&length));
            arr.length = length;
        }
        Ok(())
    }

    pub(in crate::eligibility) fn push(&mut self, arr: usize, node: IniNode) -> Result<(), String> {
        let Some(arr) = self.arrays.get_mut(arr) else {
            return Ok(());
        };
        if arr.length == u32::MAX {
            return Err(
                "npm's `ini` throws appending to an `.npmrc` array of the maximum length"
                    .to_owned(),
            );
        }
        arr.items.insert(arr.length, node);
        arr.length += 1;
        Ok(())
    }

    pub(super) fn assign(
        &mut self,
        target: IniTarget,
        key: &str,
        is_array: bool,
        value: IniScalar,
    ) -> Result<(), String> {
        let slot = self.slot(target, key)?;
        match slot {
            IniSlot::Ignored => return Ok(()),
            IniSlot::Length(arr) => return self.set_length(arr, &value),
            IniSlot::Object(_) | IniSlot::Element(..) => {}
        }
        if is_array {
            match self.get(slot, key) {
                None => {
                    let arr = self.new_array(None);
                    self.set(slot, key, arr);
                }
                Some(IniNode::Array(_)) => {}
                Some(prev) => {
                    let arr = self.new_array(Some(prev));
                    self.set(slot, key, arr);
                }
            }
        }
        let node = self.new_scalar(value);
        match self.get(slot, key) {
            Some(IniNode::Array(arr)) => self.push(arr, node),
            _ => {
                self.set(slot, key, node);
                Ok(())
            }
        }
    }

    fn array_value(&self, idx: usize) -> Option<IniValue> {
        let arr = self.arrays.get(idx)?;
        if arr.items.len() != usize::try_from(arr.length).ok()? {
            return Some(IniValue::IrregularArray);
        }
        let items: Option<Vec<IniScalar>> = arr
            .items
            .values()
            .map(|node| self.scalar(*node).cloned())
            .collect();
        Some(items.map_or(IniValue::IrregularArray, IniValue::Array))
    }

    pub(super) fn top_level(&self) -> Vec<(String, IniValue)> {
        let top = &self.objects[0];
        top.keys()
            .into_iter()
            .filter_map(|key| {
                let value = match top.get(&key)? {
                    IniNode::Object(_) => IniValue::Object,
                    IniNode::Array(idx) => self.array_value(idx)?,
                    node => match self.scalar(node)? {
                        IniScalar::Bool(b) => IniValue::Bool(*b),
                        IniScalar::Null => IniValue::Null,
                        IniScalar::String(s) => IniValue::String(s.clone()),
                    },
                };
                Some((key, value))
            })
            .collect()
    }
}

fn js_array_index(key: &str) -> Option<u32> {
    let bytes = key.as_bytes();
    if bytes.is_empty() || bytes.len() > 10 || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    if bytes.len() > 1 && bytes[0] == b'0' {
        return None;
    }
    let value: u64 = key.parse().ok()?;
    u32::try_from(value).ok().filter(|v| *v != u32::MAX)
}

pub(super) fn length_to_section(k: &str) -> String {
    format!("npm's `ini` throws setting an `.npmrc` array's `length` to section `[{k}]`")
}
