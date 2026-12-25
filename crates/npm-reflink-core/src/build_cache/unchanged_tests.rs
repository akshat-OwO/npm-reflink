use std::{
    os::unix::fs::{PermissionsExt as _, symlink},
    time::{Duration, SystemTime},
};

use npm_reflink_testing::TempDir;

use super::{
    recorded::{is_as_recorded, matches_record},
    unchanged::check_kept_dependencies,
    *,
};
use crate::store::{RecordState, RecordedNode};

const FILES: [(&str, &str, u32); 5] = [
    ("package.json", "{}", 0o644),
    ("bin/tool", "#!/bin/sh\n", 0o644),
    ("lib/deep/b.js", "module.exports = 2\n", 0o644),
    ("lib/index.js", "module.exports = 1\n", 0o644),
    ("lib/run.sh", "#!/bin/sh\n", 0o755),
];

fn write(path: &Path, text: &str, mode: u32) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    set_mode(path, mode);
}

fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn time_of(path: &Path) -> SystemTime {
    fs::metadata(path).unwrap().modified().unwrap()
}

fn set_time(path: &Path, time: SystemTime) {
    let file = fs::File::options().append(true).open(path).unwrap();
    file.set_modified(time).unwrap();
}

fn edit(path: &Path, text: &str, time: SystemTime) {
    fs::write(path, text).unwrap();
    set_time(path, time);
}

fn install_private_files(entry: &Path, dir: &Path) {
    for (file, text, mode) in FILES {
        let is_linked_bin = file == "bin/tool";
        write(
            &dir.join(file),
            text,
            if is_linked_bin { 0o755 } else { mode },
        );
        set_time(&dir.join(file), time_of(&entry.join(file)));
    }
    symlink("index.js", dir.join("lib/link.js")).unwrap();
}

struct Case {
    name: &'static str,
    change: fn(&Path, &Path),
    is_unchanged: bool,
    record_says_so: bool,
}

const fn unchanged(name: &'static str, change: fn(&Path, &Path)) -> Case {
    Case {
        name,
        change,
        is_unchanged: true,
        record_says_so: true,
    }
}

const fn unchanged_by_contents(name: &'static str, change: fn(&Path, &Path)) -> Case {
    Case {
        record_says_so: false,
        ..unchanged(name, change)
    }
}

const fn changed(name: &'static str, change: fn(&Path, &Path)) -> Case {
    Case {
        is_unchanged: false,
        ..unchanged_by_contents(name, change)
    }
}

const LATER: Duration = Duration::from_nanos(1000);

const CASES: &[Case] = &[
    unchanged("untouched", |_, _| {}),
    unchanged("its own node_modules", |dir, _| {
        write(&dir.join("node_modules/other/package.json"), "{}", 0o644);
    }),
    unchanged("hardlinked", |dir, entry| {
        fs::remove_file(dir.join("lib/index.js")).unwrap();
        fs::hard_link(entry.join("lib/index.js"), dir.join("lib/index.js")).unwrap();
    }),
    unchanged_by_contents("another time", |dir, _| {
        let file = dir.join("lib/index.js");
        set_time(&file, time_of(&file) + LATER);
    }),
    changed("edited, same size", |dir, _| {
        let file = dir.join("lib/index.js");
        let time = time_of(&file) + LATER;
        edit(&file, "module.exports = 3\n", time);
    }),
    changed("edited deeper down", |dir, _| {
        let file = dir.join("lib/deep/b.js");
        let time = time_of(&file) + LATER;
        edit(&file, "module.exports = 3\n", time);
    }),
    changed("edited, other size, old time", |dir, _| {
        let file = dir.join("lib/index.js");
        let time = time_of(&file);
        edit(&file, "module.exports = 10\n", time);
    }),
    changed("a new file", |dir, _| {
        write(&dir.join("lib/new.js"), "", 0o644)
    }),
    changed("a new empty folder", |dir, _| {
        fs::create_dir(dir.join("lib/deep/empty")).unwrap();
    }),
    changed("a node_modules further down", |dir, _| {
        fs::create_dir(dir.join("lib/node_modules")).unwrap();
    }),
    changed("a missing file", |dir, _| {
        fs::remove_file(dir.join("lib/index.js")).unwrap();
    }),
    changed("a missing folder", |dir, _| {
        fs::remove_dir_all(dir.join("lib/deep")).unwrap();
    }),
    changed("a symlink in place of a folder", |dir, _| {
        fs::rename(dir.join("lib/deep"), dir.join("node_modules")).unwrap();
        symlink("../node_modules", dir.join("lib/deep")).unwrap();
    }),
    changed("a renamed file", |dir, _| {
        fs::rename(dir.join("lib/index.js"), dir.join("lib/indez.js")).unwrap();
    }),
    changed("a folder in place of a file", |dir, _| {
        fs::remove_file(dir.join("lib/index.js")).unwrap();
        fs::create_dir(dir.join("lib/index.js")).unwrap();
    }),
    changed("a symlink in place of a file", |dir, _| {
        fs::rename(dir.join("lib/index.js"), dir.join("node_modules")).unwrap();
        symlink("../node_modules", dir.join("lib/index.js")).unwrap();
    }),
    changed("another symlink target", |dir, _| {
        fs::remove_file(dir.join("lib/link.js")).unwrap();
        symlink("run.sh", dir.join("lib/link.js")).unwrap();
    }),
    changed("a new execute bit", |dir, _| {
        set_mode(&dir.join("lib/index.js"), 0o755)
    }),
    changed("a lost execute bit", |dir, _| {
        set_mode(&dir.join("lib/run.sh"), 0o644)
    }),
    changed("a linked command without its execute bit", |dir, _| {
        set_mode(&dir.join("bin/tool"), 0o644);
    }),
];

#[test]
fn a_kept_package_gets_the_same_answer_from_the_entry_record_and_the_store_entry() {
    let temp = TempDir::new().unwrap();
    let published = temp.path().join("published");
    for (file, text, mode) in FILES {
        write(&published.join(file), text, mode);
    }
    symlink("index.js", published.join("lib/link.js")).unwrap();
    let store = Store::new(temp.path().join("store"));
    let integrity = Integrity::from_sha512_bytes([7; 64]);
    let entry = store.ingest_dir(&integrity, &published).unwrap();
    let kept = |name: &str| InstalledDependency {
        name: name.to_owned(),
        dir: temp.path().join(name),
        integrity,
        bundle_path: PathBuf::new(),
        linked_bins: BTreeSet::from([PathBuf::from("bin/tool")]),
        kept: true,
    };

    for has_record in [false, true] {
        if has_record {
            store.file_new_records().unwrap();
        }
        for case in CASES {
            let dependency = kept(&format!("{}, record: {has_record}", case.name));
            install_private_files(entry.path(), &dependency.dir);
            (case.change)(&dependency.dir, entry.path());
            assert_eq!(
                is_as_recorded(&store, &entry, &dependency),
                has_record && case.record_says_so,
                "by the record: {}",
                dependency.name
            );
            assert_eq!(
                check_kept_dependencies(&store, std::slice::from_ref(&dependency), &[]).is_ok(),
                case.is_unchanged,
                "{}",
                dependency.name
            );
        }
    }

    let RecordState::Valid(mut record) = store.entry_record(&integrity, entry.kind()) else {
        panic!("the record was filed");
    };
    let dependency = kept("whole seconds");
    install_private_files(entry.path(), &dependency.dir);
    assert!(matches_record(&record, &dependency));
    for recorded in &mut record.paths {
        if let RecordedNode::File { mtime, .. } = &mut recorded.node {
            mtime.nanos = 0;
            let secs = Duration::from_secs(mtime.secs.unsigned_abs());
            set_time(
                &dependency.dir.join(&recorded.path),
                SystemTime::UNIX_EPOCH + secs,
            );
        }
    }
    assert!(
        !matches_record(&record, &dependency),
        "a time on a whole second proves nothing"
    );
}
