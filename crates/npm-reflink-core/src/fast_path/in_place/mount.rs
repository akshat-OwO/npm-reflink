use std::{fs, path::Path};

pub(crate) fn same_mount(live: &Path, staged: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let Ok(live_meta) = fs::metadata(live) else {
            return true;
        };
        let Ok(staged_meta) = fs::metadata(staged) else {
            return true;
        };
        if live_meta.dev() != staged_meta.dev() {
            return false;
        }
        #[cfg(target_os = "linux")]
        {
            if let (Ok(canon), Ok(mountinfo)) =
                (fs::canonicalize(live), fs::read("/proc/self/mountinfo"))
                && mountinfo_has_mount_point(&mountinfo, &canon)
            {
                return false;
            }
        }
        true
    }
    #[cfg(not(unix))]
    {
        let _ = (live, staged);
        true
    }
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn mountinfo_has_mount_point(mountinfo: &[u8], target: &Path) -> bool {
    let target_bytes = target.as_os_str().as_encoded_bytes();
    mountinfo.split(|&b| b == b'\n').any(|line| {
        line.split(|&b| b == b' ')
            .nth(4)
            .is_some_and(|field| unescape_mountinfo_field(field) == target_bytes)
    })
}

#[cfg(any(target_os = "linux", test))]
fn unescape_mountinfo_field(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && (b'0'..=b'3').contains(&bytes[i + 1])
            && (b'0'..=b'7').contains(&bytes[i + 2])
            && (b'0'..=b'7').contains(&bytes[i + 3])
        {
            let val =
                ((bytes[i + 1] - b'0') << 6) | ((bytes[i + 2] - b'0') << 3) | (bytes[i + 3] - b'0');
            out.push(val);
            i += 4;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}
