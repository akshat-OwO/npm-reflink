use super::*;

pub(super) const DEFAULT_REGISTRY: &str = "https://registry.npmjs.org/";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Platform {
    pub os: String,
    pub cpu: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub libc: Option<String>,
}

impl Platform {
    pub fn new(
        os: impl Into<String>,
        cpu: impl Into<String>,
        libc: Option<impl Into<String>>,
    ) -> Self {
        Self {
            os: os.into(),
            cpu: cpu.into(),
            libc: libc.map(Into::into),
        }
    }

    pub fn detect_best_effort() -> Self {
        let os = match std::env::consts::OS {
            "macos" => "darwin",
            "windows" => "win32",
            other => other,
        }
        .to_owned();

        let cpu = match std::env::consts::ARCH {
            "x86_64" => "x64",
            "aarch64" => "arm64",
            "x86" => "ia32",
            "powerpc" => "ppc",
            "powerpc64" => "ppc64",
            other => other,
        }
        .to_owned();

        let libc = if os == "linux" {
            detect_linux_libc_from_ldd()
        } else {
            None
        };

        Self { os, cpu, libc }
    }
}

fn detect_linux_libc_from_ldd() -> Option<String> {
    let content = fs::read_to_string("/usr/bin/ldd").ok()?;
    if content.contains("musl") {
        Some("musl".to_owned())
    } else if content.contains("GNU C Library") {
        Some("glibc".to_owned())
    } else {
        None
    }
}

pub(super) fn check_platform_entry(
    entry: &LockfilePackage<'_>,
    os: &str,
    cpu: &str,
    libc: Option<&str>,
) -> bool {
    check_platform_fields(
        entry.os.as_ref(),
        entry.cpu.as_ref(),
        entry.libc.as_ref(),
        os,
        cpu,
        libc,
    )
}

pub(super) fn check_platform_fields(
    os_list: Option<&StringOrList<'_>>,
    cpu_list: Option<&StringOrList<'_>>,
    libc_list: Option<&StringOrList<'_>>,
    os: &str,
    cpu: &str,
    libc: Option<&str>,
) -> bool {
    let os_ok = os_list.is_none_or(|list| check_platform_list(os, list));
    let cpu_ok = cpu_list.is_none_or(|list| check_platform_list(cpu, list));
    let libc_ok = match libc_list {
        None => true,
        Some(_) if libc.is_none() => false,
        Some(list) => libc.is_some_and(|l| check_platform_list(l, list)),
    };
    os_ok && cpu_ok && libc_ok
}

fn check_platform_list(value: &str, list: &StringOrList<'_>) -> bool {
    let items = list.as_slice_iter();
    if items.len() == 1 && items[0] == "any" {
        return true;
    }
    let mut negated = 0usize;
    let mut matched = false;
    for entry in &items {
        if let Some(test) = entry.strip_prefix('!') {
            negated += 1;
            if value == test {
                return false;
            }
        } else if value == *entry {
            matched = true;
        }
    }
    matched || negated == items.len()
}
