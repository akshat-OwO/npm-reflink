//! npm's permission rules for the files and directories Materialization writes.
//!
//! npm extracts packages with modes that the process umask filters:
//!
//! - `pacote` sets each tarball entry's mode to `entry.mode | 0o666` for files and
//!   `entry.mode | 0o777` for directories, adds `0o111` for package bins, and leaves the umask to
//!   the kernel (`lib/fetcher.js`, `#entryMode`). `tar` creates the entries without a later
//!   `chmod`, so files get `0o666 & !umask`, executable files `0o777 & !umask`, and directories
//!   `0o777 & !umask`.
//! - `bin-links` chmods every bin target to `0o777 & !umask` (`lib/fix-bin.js`).
//! - Arborist creates `node_modules`, scope, and `.bin` directories with `mkdir`, and writes the
//!   Hidden Lockfile with `writeFile`, so the umask applies there too.
//!
//! The Package Store keeps only whether a file is executable (`0o555` or `0o444`), so
//! [`Umask::file_mode`] takes that flag rather than the tarball's original mode.

/// Process file mode creation mask (`umask(2)`), applied to Materialization the way npm applies it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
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

    /// Mode npm gives a regular file: `0o777 & !umask` when executable, else `0o666 & !umask`.
    ///
    /// The owner bits always stay set (`0o700` for executables, `0o600` otherwise). A umask that
    /// clears them leaves npm unable to populate its own directories, and keeping them means a
    /// copy made during Ingestion never loses its executable bit before the store records it.
    pub const fn file_mode(self, executable: bool) -> u32 {
        if executable {
            (0o777 & !self.0) | 0o700
        } else {
            (0o666 & !self.0) | 0o600
        }
    }

    /// Mode npm gives a directory: `0o777 & !umask`, keeping the owner bits (`0o700`) so the
    /// directory can always be populated and removed.
    pub const fn dir_mode(self) -> u32 {
        (0o777 & !self.0) | 0o700
    }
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
            assert_eq!(
                umask.file_mode(false),
                file,
                "file mode for umask {bits:#o}"
            );
            assert_eq!(umask.file_mode(true), exe, "exec mode for umask {bits:#o}");
            assert_eq!(umask.dir_mode(), dir, "dir mode for umask {bits:#o}");
        }
    }

    #[test]
    fn owner_bits_survive_a_umask_that_clears_them() {
        let umask = Umask::new(0o777);
        assert_eq!(umask.file_mode(false), 0o600);
        assert_eq!(umask.file_mode(true), 0o700);
        assert_eq!(umask.dir_mode(), 0o700);
    }

    #[test]
    fn new_ignores_bits_outside_permissions() {
        assert_eq!(Umask::new(0o7022).bits(), 0o022);
    }
}
