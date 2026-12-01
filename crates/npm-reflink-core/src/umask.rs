//! npm's permission rules for the files and directories Materialization writes.
//!
//! npm extracts packages with modes that two masks filter (pacote `lib/fetcher.js` `#entryMode`,
//! tar `lib/unpack.js`):
//!
//! - `pacote` sets each tarball entry's mode to `((entry.mode | 0o666) & !umask) | exe | 0o600`
//!   for files and `(entry.mode | 0o777) & !umask` for directories, where `umask` is npm's `umask`
//!   config (default `0`) and `exe` is `0o111` for package bins. `tar` creates directories it
//!   needs as parents with `0o777 & !umask`. It never `chmod`s, so the kernel then applies the
//!   process umask. A file therefore gets `((0o666 | its execute bits) & !mask) | 0o600` and a
//!   directory inside a package `0o777 & !mask`, where `mask` is npm's `umask` config combined
//!   with the process umask.
//! - The package root directory comes from `mkdir(dest, { recursive: true })` in `pacote`, so
//!   only the process umask applies to it.
//! - `bin-links` chmods every bin target to `0o777 & !umask` with the process umask
//!   (`lib/fix-bin.js`).
//! - Arborist creates `node_modules`, scope, and `.bin` directories with `mkdir`, and writes the
//!   Hidden Lockfile with `writeFile`, so only the process umask applies there.
//!
//! A Store Entry keeps each file's execute bits from the tarball (`0o444 | (mode & 0o111)` when
//! read-only, `0o644 | (mode & 0o111)` when writable), so [`Umask::file_mode`] takes those bits
//! rather than the tarball's whole mode.

/// File mode creation mask (`umask(2)`, or npm's `umask` config), applied to Materialization the
/// way npm applies it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Umask(u32);

impl Umask {
    /// Builds a umask from its permission bits. Bits outside `0o777` are ignored.
    pub const fn new(bits: u32) -> Self {
        Self(bits & 0o777)
    }

    /// Returns the permission bits of this umask.
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Returns the mask that clears every bit either `self` or `other` clears, as npm's `umask`
    /// config and the process umask do together.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Returns `true` when this umask clears any execute bit.
    pub const fn clears_execute(self) -> bool {
        self.0 & 0o111 != 0
    }

    /// Returns `true` when this umask clears a read or execute bit of the group or other class.
    /// A Store Entry file is readable by everyone (`0o444` or `0o644` plus its execute bits), so a
    /// hardlink or an unfinished clone of it would grant access that npm's own file, extracted
    /// under this umask, withholds.
    pub const fn hides_from_group_or_other(self) -> bool {
        self.0 & 0o055 != 0
    }

    /// Mode npm gives a regular file extracted with the execute bits `exec_bits`:
    /// `((0o666 | exec_bits) & !umask) | 0o600`. Only the execute bits of `exec_bits` count, so
    /// each class keeps its own (a `0o744` tarball entry becomes `0o764` under umask `0o002`).
    ///
    /// The owner read and write bits always stay set, as pacote's `| 0o600` keeps them.
    pub const fn file_mode(self, exec_bits: u32) -> u32 {
        ((0o666 | (exec_bits & 0o111)) & !self.0) | 0o600
    }

    /// Mode `bin-links` gives a bin target: `0o777 & !umask`, keeping the owner bits (`0o700`) so
    /// the bin stays runnable by its owner.
    pub const fn exec_mode(self) -> u32 {
        (0o777 & !self.0) | 0o700
    }

    /// Mode npm gives a directory: `0o777 & !umask`, keeping the owner bits (`0o700`) so the
    /// directory can always be populated and removed, as tar's `mkdir` does with `mode | 0o700`.
    pub const fn dir_mode(self) -> u32 {
        (0o777 & !self.0) | 0o700
    }
}

/// Parses an npm `umask` config value the way `@npmcli/config` `lib/umask.js` does: an octal
/// string with a leading `0` or `0o` (`"022"`, `"0o22"`), or a decimal string without a leading
/// zero (`"18"` is `0o22`). Returns `None` for anything npm rejects, and for values too large to
/// parse.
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
    // Only the permission bits take part in `& ~umask` on a mode.
    u32::try_from(bits & 0o777).ok().map(Umask::new)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_follow_npm_for_common_umasks() {
        // (umask, file, executable file, directory)
        let cases = [
            (0o022, 0o644, 0o755, 0o755),
            (0o002, 0o664, 0o775, 0o775),
            (0o027, 0o640, 0o750, 0o750),
            (0o077, 0o600, 0o700, 0o700),
            (0o000, 0o666, 0o777, 0o777),
        ];
        for (bits, file, exe, dir) in cases {
            let umask = Umask::new(bits);
            assert_eq!(umask.file_mode(0), file, "file mode for umask {bits:#o}");
            assert_eq!(umask.file_mode(0o111), exe, "exec mode for umask {bits:#o}");
            assert_eq!(umask.exec_mode(), exe, "bin mode for umask {bits:#o}");
            assert_eq!(umask.dir_mode(), dir, "dir mode for umask {bits:#o}");
        }
    }

    #[test]
    fn file_mode_keeps_each_execute_bit_separately() {
        // pacote: ((0o744 | 0o666) & ~0) | 0o600 = 0o766, then the kernel clears 0o002.
        assert_eq!(Umask::new(0o002).file_mode(0o744), 0o764);
        assert_eq!(Umask::new(0o022).file_mode(0o100), 0o744);
        assert_eq!(Umask::new(0o002).file_mode(0o010), 0o674);
        // Bits other than execute bits never leak in.
        assert_eq!(Umask::new(0o022).file_mode(0o7000), 0o644);
    }

    #[test]
    fn union_combines_npm_config_and_process_umask() {
        let combined = Umask::new(0o022).union(Umask::new(0o002));
        assert_eq!(combined.bits(), 0o022);
        assert_eq!(combined.file_mode(0), 0o644);
        assert_eq!(Umask::new(0o020).union(Umask::new(0o002)).bits(), 0o022);
        assert!(!combined.clears_execute());
        assert!(Umask::new(0o027).clears_execute());
    }

    #[test]
    fn owner_bits_survive_a_umask_that_clears_them() {
        let umask = Umask::new(0o777);
        assert_eq!(umask.file_mode(0), 0o600);
        assert_eq!(umask.file_mode(0o111), 0o600);
        assert_eq!(umask.exec_mode(), 0o700);
        assert_eq!(umask.dir_mode(), 0o700);
    }

    #[test]
    fn new_ignores_bits_outside_permissions() {
        assert_eq!(Umask::new(0o7022).bits(), 0o022);
    }

    #[test]
    fn parse_npm_umask_mirrors_npmcli_config() {
        assert_eq!(parse_npm_umask("022"), Some(Umask::new(0o022)));
        assert_eq!(parse_npm_umask("0022"), Some(Umask::new(0o022)));
        assert_eq!(parse_npm_umask("0o22"), Some(Umask::new(0o022)));
        assert_eq!(parse_npm_umask("00"), Some(Umask::new(0)));
        // A decimal string: `parseInt("18", 10)` is `0o22`, and `22` is `0o26`.
        assert_eq!(parse_npm_umask("18"), Some(Umask::new(0o022)));
        assert_eq!(parse_npm_umask("22"), Some(Umask::new(0o026)));
        // npm's regexes reject these, including a lone `0`.
        for raw in [
            "0", "", "0o", "08", "0x12", "-1", "abc", " 022", "1.5", "0o9",
        ] {
            assert_eq!(parse_npm_umask(raw), None, "`{raw}` must be rejected");
        }
    }
}
