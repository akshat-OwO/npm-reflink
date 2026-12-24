use super::*;

pub fn collect_garbage(store: &Store, opts: &GcOptions) -> Result<GcReport, MaintenanceError> {
    let evict_guard = if opts.dry_run {
        None
    } else {
        match store.try_evict_guard().map_err(Box::new)? {
            EvictLock::Acquired(guard) => Some(guard),
            EvictLock::NoStore => return Ok(GcReport::default()),
            EvictLock::Busy => {
                return Err(MaintenanceError::Busy {
                    root: store.root().to_path_buf(),
                });
            }
            EvictLock::Unsupported => {
                return Err(MaintenanceError::LockUnsupported {
                    root: store.root().to_path_buf(),
                });
            }
        }
    };
    if !opts.dry_run
        && let Some(_lock) = store.try_check_lock()
    {
        let _ = store.file_new_records();
    }
    let layout = scan(store)?;
    let retention = if opts.older_than.is_zero() {
        Duration::ZERO
    } else {
        opts.older_than.saturating_add(LRU_TOUCH_INTERVAL)
    };
    let entry_cutoff = opts.now.checked_sub(retention).unwrap_or(UNIX_EPOCH);
    let staging_cutoff = opts
        .now
        .checked_sub(STALE_STAGING_AGE)
        .unwrap_or(UNIX_EPOCH);

    let mut report = GcReport::default();
    let mut present: BTreeSet<Integrity> = BTreeSet::new();
    let mut expired: Vec<EntryInfo> = Vec::new();
    for entry in layout.entries {
        if entry.last_used < entry_cutoff {
            expired.push(entry);
        } else {
            present.insert(entry.integrity);
            report.kept += 1;
        }
    }
    expired.sort_by(|a, b| a.last_used.cmp(&b.last_used).then(a.path.cmp(&b.path)));

    let mut retired: Vec<(EntryInfo, u64, PathBuf)> = Vec::new();
    for entry in expired {
        let mut sizes = TreeSizes::default();
        let bytes = sizes.add_tree(&entry.path).map_or(0, |()| sizes.logical);
        if opts.dry_run {
            report.removed_bytes += bytes;
            report.removed.push(entry);
            continue;
        }
        match retire_entry(&entry, entry_cutoff) {
            Ok(Some(tombstone)) => retired.push((entry, bytes, tombstone)),
            Ok(None) => {
                present.insert(entry.integrity);
                report.kept += 1;
            }
            Err(err) => {
                present.insert(entry.integrity);
                report.kept += 1;
                report.failures.push(err);
            }
        }
    }
    let mut expired_indexes: Vec<PackumentIndexFile> = Vec::new();
    for record in layout.packument_indexes {
        if record.last_used < entry_cutoff {
            expired_indexes.push(record);
        } else {
            report.kept_packument_indexes += 1;
        }
    }
    expired_indexes.sort_by(|a, b| a.last_used.cmp(&b.last_used).then(a.path.cmp(&b.path)));
    for record in expired_indexes {
        if !opts.dry_run
            && let Err(source) = fs::remove_file(&record.path)
            && source.kind() != io::ErrorKind::NotFound
        {
            report.kept_packument_indexes += 1;
            report.failures.push(MaintenanceError::Remove {
                path: record.path,
                source,
            });
            continue;
        }
        report.removed_bytes += record.size;
        report.removed_packument_indexes.push(record.path);
    }

    if !opts.dry_run {
        let _ = store.retain_install_scripts(&present);
        for record in &layout.records {
            let entry = store.entry_path_of(&record.integrity, record.kind);
            if matches!(fs::symlink_metadata(entry), Err(err) if err.kind() == io::ErrorKind::NotFound)
            {
                let _ = fs::remove_file(&record.path);
            }
        }
    }
    drop(evict_guard);

    for (entry, bytes, tombstone) in retired {
        match remove_tree_force(&tombstone) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(source) => {
                report.kept += 1;
                report.failures.push(MaintenanceError::Remove {
                    path: tombstone,
                    source,
                });
                continue;
            }
        }
        report.removed_bytes += bytes;
        report.removed.push(entry);
    }

    for cache in layout.compile_caches {
        if cache.mtime >= entry_cutoff {
            continue;
        }
        let mut sizes = TreeSizes::default();
        let bytes = sizes.add_tree(&cache.path).map_or(0, |()| sizes.logical);
        if !opts.dry_run
            && let Err(source) = remove_tree_force(&cache.path)
            && source.kind() != io::ErrorKind::NotFound
        {
            report.failures.push(MaintenanceError::Remove {
                path: cache.path,
                source,
            });
            continue;
        }
        report.removed_bytes += bytes;
        report.removed_compile_caches.push(cache.path);
    }

    for staging in layout.staging {
        if !staging.is_older_than(staging_cutoff) {
            continue;
        }
        if !opts.dry_run
            && let Err(source) = remove_tree_force(&staging.path)
            && source.kind() != io::ErrorKind::NotFound
        {
            report.failures.push(MaintenanceError::Remove {
                path: staging.path,
                source,
            });
            continue;
        }
        report.stale_staging.push(staging.path);
    }

    Ok(report)
}

pub(super) fn retire_entry(
    entry: &EntryInfo,
    cutoff: SystemTime,
) -> Result<Option<PathBuf>, MaintenanceError> {
    let Some(shard) = entry.path.parent() else {
        return Ok(None);
    };
    match ensure_dir_owner_writable(&entry.path) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(MaintenanceError::Retire {
                path: entry.path.clone(),
                source,
            });
        }
    }

    let tombstone = shard.join(tombstone_name());
    match rename_managed(&entry.path, &tombstone) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            let _ = seal_entry_root(&entry.path, entry.kind);
            return Err(MaintenanceError::Retire {
                path: entry.path.clone(),
                source,
            });
        }
    }

    let touched_since_scan = fs::symlink_metadata(&tombstone)
        .and_then(|m| m.modified())
        .is_ok_and(|mtime| mtime >= cutoff);
    if touched_since_scan && rename_managed(&tombstone, &entry.path).is_ok() {
        match seal_entry_root(&entry.path, entry.kind) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(MaintenanceError::Retire {
                    path: entry.path.clone(),
                    source,
                });
            }
        }
        return Ok(None);
    }
    Ok(Some(tombstone))
}

fn tombstone_name() -> String {
    let pid = std::process::id();
    let seq = TOMBSTONE_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    format!("{STAGING_PREFIX}gc-{pid}-{nanos:08x}{seq:08x}")
}
