use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Op {
    Eq,
    Lt,
    Le,
    Gt,
    Ge,
}

impl Op {
    fn as_str(self) -> &'static str {
        match self {
            Self::Eq => "",
            Self::Lt => "<",
            Self::Le => "<=",
            Self::Gt => ">",
            Self::Ge => ">=",
        }
    }

    fn is_greater(self) -> bool {
        matches!(self, Self::Gt | Self::Ge)
    }

    fn is_less(self) -> bool {
        matches!(self, Self::Lt | Self::Le)
    }

    fn includes_eq(self) -> bool {
        matches!(self, Self::Le | Self::Ge)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Comparator {
    Any,
    Cmp { op: Op, version: Version },
}

impl Comparator {
    pub(super) fn cmp(op: Op, version: Version) -> Self {
        Self::Cmp { op, version }
    }

    pub(super) fn value(&self) -> String {
        match self {
            Self::Any => String::new(),
            Self::Cmp { op, version } => format!("{}{}", op.as_str(), version.format()),
        }
    }

    pub(super) fn is_null_set(&self) -> bool {
        matches!(self, Self::Cmp { op: Op::Lt, version } if version.is_lowest())
    }

    pub(super) fn test(&self, v: &Version) -> bool {
        match self {
            Self::Any => true,
            Self::Cmp { op, version } => {
                let ord = v.compare(version);
                match op {
                    Op::Eq => ord == Ordering::Equal,
                    Op::Lt => ord == Ordering::Less,
                    Op::Le => ord != Ordering::Greater,
                    Op::Gt => ord == Ordering::Greater,
                    Op::Ge => ord != Ordering::Less,
                }
            }
        }
    }

    pub(super) fn intersects(&self, other: &Self) -> bool {
        let (a_op, a_ver) = match self {
            Self::Any => return true,
            Self::Cmp {
                op: Op::Eq,
                version,
            } => return test_set(std::slice::from_ref(other), version, false),
            Self::Cmp { op, version } => (*op, version),
        };
        let (b_op, b_ver) = match other {
            Self::Any => return true,
            Self::Cmp {
                op: Op::Eq,
                version,
            } => return test_set(std::slice::from_ref(self), version, false),
            Self::Cmp { op, version } => (*op, version),
        };
        if self.value().starts_with("<0.0.0") || other.value().starts_with("<0.0.0") {
            return false;
        }
        if (a_op.is_greater() && b_op.is_greater()) || (a_op.is_less() && b_op.is_less()) {
            return true;
        }
        if a_ver.format() == b_ver.format() && a_op.includes_eq() && b_op.includes_eq() {
            return true;
        }
        let ord = a_ver.compare(b_ver);
        (ord == Ordering::Less && a_op.is_greater() && b_op.is_less())
            || (ord == Ordering::Greater && a_op.is_less() && b_op.is_greater())
    }
}
