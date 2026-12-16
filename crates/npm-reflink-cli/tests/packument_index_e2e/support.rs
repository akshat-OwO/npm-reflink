use super::*;

pub(super) fn packument_index_files(store: &Path) -> Vec<PathBuf> {
    let dir = store.join(STORE_VERSION_DIR).join(PACKUMENT_INDEX_DIR);
    let Ok(shards) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files = Vec::new();
    for shard in shards.flatten() {
        if shard.file_type().is_ok_and(|t| t.is_dir())
            && let Ok(entries) = fs::read_dir(shard.path())
        {
            for entry in entries.flatten() {
                if entry.file_type().is_ok_and(|t| t.is_file())
                    && !entry.file_name().to_string_lossy().starts_with(".tmp-")
                {
                    files.push(entry.path());
                }
            }
        }
    }
    files.sort();
    files
}

pub(super) fn wait_for_packument_indexes(store: &Path, expected_min: usize) -> Vec<PathBuf> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let files = packument_index_files(store);
        if files.len() >= expected_min {
            return files;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {expected_min} Packument Index files in {}; found {}",
            store.display(),
            files.len()
        );
        thread::sleep(Duration::from_millis(20));
    }
}

pub(super) fn parse_packument_stats(stderr: &str) -> Option<(usize, usize, usize)> {
    let line = stderr
        .lines()
        .find(|l| l.contains("packument index: hits="))?;
    let num = |after: &str| -> usize {
        line.split(after)
            .nth(1)
            .and_then(|rest| rest.split(|c: char| !c.is_ascii_digit()).next())
            .and_then(|n| n.parse().ok())
            .unwrap_or(0)
    };
    Some((num("hits="), num("misses="), num("fallbacks=")))
}

pub(super) fn assert_install_parity(vanilla: &Path, hooked: &Path, label: &str) {
    assert_project_parity(vanilla, hooked, &[], label);
    assert_eq!(
        fs::read_to_string(hooked.join("node_modules/.package-lock.json")).unwrap(),
        fs::read_to_string(vanilla.join("node_modules/.package-lock.json")).unwrap(),
        "{label}: Hidden Lockfile differs from plain npm"
    );
}
