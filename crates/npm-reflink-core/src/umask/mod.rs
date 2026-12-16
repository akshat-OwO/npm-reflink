#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Umask(u32);

impl Umask {
    pub const fn new(bits: u32) -> Self {
        Self(bits & 0o777)
    }

    pub const fn bits(self) -> u32 {
        self.0
    }

    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub const fn clears_execute(self) -> bool {
        self.0 & 0o111 != 0
    }

    pub const fn hides_from_group_or_other(self) -> bool {
        self.0 & 0o055 != 0
    }

    pub const fn file_mode(self, exec_bits: u32) -> u32 {
        ((0o666 | (exec_bits & 0o111)) & !self.0) | 0o600
    }

    pub const fn exec_mode(self) -> u32 {
        (0o777 & !self.0) | 0o700
    }

    pub const fn dir_mode(self) -> u32 {
        (0o777 & !self.0) | 0o700
    }
}

pub fn parse_npm_umask(raw: &str) -> Option<Umask> {
    let octal = raw
        .strip_prefix("0o")
        .or_else(|| raw.strip_prefix('0'))
        .filter(|digits| !digits.is_empty() && digits.bytes().all(|b| (b'0'..=b'7').contains(&b)));
    let bits = if let Some(digits) = octal {
        u64::from_str_radix(digits, 8).ok()?
    } else if raw.starts_with(|c: char| ('1'..='9').contains(&c))
        && raw.bytes().all(|b| b.is_ascii_digit())
    {
        raw.parse::<u64>().ok()?
    } else {
        return None;
    };
    u32::try_from(bits & 0o777).ok().map(Umask::new)
}

#[cfg(test)]
mod tests;
