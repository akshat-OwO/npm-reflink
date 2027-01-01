use std::{
    fs,
    os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink},
    path::{Path, PathBuf},
    sync::Mutex,
    thread,
    time::{Duration, Instant, SystemTime},
};

use npm_reflink_core::{
    extract::ExtractService,
    git_cache::KeySecret,
    store::{Integrity, Store},
};
use npm_reflink_fs::Materializer;
use npm_reflink_testing::TempDir;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha512};

use crate::worker::{WorkerOptions, open_service};

const TOOL: &str = "native tool";
const PACKAGE: u8 = 1;
const DEPENDENCY: u8 = 2;

struct Fixture {
    dir: TempDir,
    service: ExtractService<Materializer>,
    layout: Layout,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Layout {
    Hoisted,
    Nested,
    Bundled,
    HoistedWithoutStoreEntry,
}

struct Project {
    package: PathBuf,
    dependency: PathBuf,
}

fn sri(seed: u8) -> Integrity {
    Integrity::from_sha512_bytes([seed; 64])
}

fn write_file(path: &Path, body: &str, mode: u32) {
    let dir = path.parent().unwrap();
    fs::create_dir_all(dir).unwrap();
    fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn write_package(dir: &Path) {
    write_file(&dir.join("package.json"), "{}", 0o644);
    write_file(&dir.join("LICENSE"), "shared licence", 0o644);
    write_file(&dir.join("bin/run"), "script", 0o755);
}

fn write_dependency(dir: &Path) {
    write_file(
        &dir.join("package.json"),
        r#"{"name":"dep","bin":{"dep":"NOTICE","unlinked":"LICENSE"}}"#,
        0o644,
    );
    write_file(&dir.join("NOTICE"), "a bin without the execute bit", 0o644);
    write_file(&dir.join("LICENSE"), "shared licence", 0o644);
    write_file(&dir.join("empty.c"), "", 0o644);
    write_file(&dir.join("bin/tool"), TOOL, 0o755);
    write_file(&dir.join("bin/cli"), "#!/usr/bin/env node\r\n", 0o755);
}

fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn link(source: &Path, target: &Path) {
    fs::remove_file(target).unwrap();
    fs::hard_link(source, target).unwrap();
}

fn same_file(a: &Path, b: &Path) -> bool {
    let id = |path| {
        let meta = fs::symlink_metadata(path).unwrap();
        (meta.dev(), meta.ino())
    };
    id(a) == id(b)
}

impl Fixture {
    fn new(layout: Layout) -> Self {
        let dir = TempDir::new().unwrap();
        let store = Store::new(dir.path().join("store"));
        for (seed, write) in [
            (PACKAGE, write_package as fn(&Path)),
            (DEPENDENCY, write_dependency),
        ] {
            if seed == DEPENDENCY && layout == Layout::HoistedWithoutStoreEntry {
                continue;
            }
            store
                .ingest_with(&sri(seed), |staging| {
                    let dir = match (seed, layout) {
                        (DEPENDENCY, Layout::Bundled) => staging.join("node_modules/dep"),
                        _ => staging.to_path_buf(),
                    };
                    write(&dir);
                    Ok(())
                })
                .unwrap();
        }
        let service = open_service(&WorkerOptions {
            store_dir: Some(dir.path().join("store")),
            cacache_dir: Some(dir.path().join("_cacache")),
            threads: None,
        })
        .unwrap();
        Self {
            dir,
            service,
            layout,
        }
    }

    fn project(&self, name: &str) -> Project {
        let node_modules = self.dir.path().join(name).join("node_modules");
        let package = node_modules.join("pkg");
        write_package(&package);
        let dependency = match self.layout {
            Layout::Hoisted | Layout::HoistedWithoutStoreEntry => node_modules.join("dep"),
            Layout::Nested => package.join("node_modules/dep"),
            Layout::Bundled => node_modules.join("bundler/node_modules/dep"),
        };
        write_dependency(&dependency);
        set_mode(&dependency.join("NOTICE"), 0o755);
        Project {
            package,
            dependency,
        }
    }

    fn request(&self, op: &str, project: &Project, records_links: bool) -> Value {
        let mut request = json!({
            "id": 1,
            "op": op,
            "umask": 0o022,
            "src": project.package,
            "dest": project.package,
            "nodeModules": if self.layout == Layout::Nested { vec!["dep"] } else { Vec::new() },
            "key": {
                "integrity": sri(PACKAGE).to_sri(),
                "manifest": { "name": "pkg", "version": "1.0.0" },
                "subtree": "a".repeat(64),
                "npmVersion": "11.6.2",
                "nodeVersion": "22.11.0",
                "nodeAbi": "127",
                "platform": "linux", "arch": "x64",
                "config": {
                    "default":{},"builtin":{},"global":{},"user":{},"project":{},"env":{},"cli":{},
                    "rawEnv":{},
                },
            },
        });
        if records_links {
            request["dependencies"] = json!([{
                "name": "dep",
                "dir": project.dependency,
                "integrity": sri(DEPENDENCY).to_sri(),
                "bins": ["NOTICE"],
            }]);
            if self.layout == Layout::Bundled {
                request["dependencies"][0]["bundlePath"] = json!("node_modules/dep");
            }
        }
        request
    }

    fn save(&self, project: &Project, records_links: bool) -> Value {
        let request = self.request("build-ingest", project, records_links);
        super::build_ingest(&self.service, &request, &json!(1), &|_| Ok(()))["saved"].clone()
    }

    fn restore(&self, project: &Project, records_links: bool) -> Value {
        self.answer(&self.request("build-extract", project, records_links))
    }

    fn write_build_of_an_older_release(
        &self,
        project: &Project,
        records_links: bool,
        output: &str,
    ) {
        let secret = fs::read(self.dir.path().join("store/v2/git/hmac-key")).unwrap();
        let request = self.request("build-extract", project, records_links);
        let key = super::parse_build_key(&request).unwrap();
        let mut key: Value =
            serde_json::from_str(&key.render(&KeySecret::from_bytes(&secret).unwrap())).unwrap();
        key["v"] = json!(2);
        let domains: &[&[u8]] = &[
            b"npm-reflink built store entry\0",
            b"npm-reflink built store entry with a link record\0",
        ];
        for domain in domains {
            let mut hasher = Sha512::new();
            hasher.update(domain);
            hasher.update(key.to_string());
            let id = Integrity::from_sha512_bytes(hasher.finalize().into());
            self.service
                .bridge()
                .store()
                .ingest_with(&id, |staging| {
                    write_package(staging);
                    write_file(&staging.join("built.txt"), output, 0o644);
                    write_file(
                        &staging.join("node_modules/.npm-reflink-links.json"),
                        "[]",
                        0o644,
                    );
                    Ok(())
                })
                .unwrap();
        }
    }

    fn answer(&self, request: &Value) -> Value {
        let answer = super::build_extract(&self.service, request, &json!(1), &|_| Ok(()));
        assert_eq!(answer["ok"], true, "{answer}");
        match answer["hit"].as_bool().unwrap() {
            true => json!("hit"),
            false => answer["reason"].clone(),
        }
    }
}

fn wait_for_key_secret(fixture: &Fixture) {
    let secret = fixture.dir.path().join("store/v2/git/hmac-key");
    let deadline = Instant::now() + Duration::from_secs(30);
    while fs::metadata(&secret).map_or(0, |meta| meta.len()) < 32 {
        assert!(Instant::now() < deadline, "no key secret after a miss");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_link_to_a_dependency_is_restored_or_missed_whole() {
    for layout in [
        Layout::Hoisted,
        Layout::Nested,
        Layout::Bundled,
        Layout::HoistedWithoutStoreEntry,
    ] {
        let fixture = Fixture::new(layout);
        let built = fixture.project("built");
        link(
            &built.dependency.join("bin/tool"),
            &built.package.join("bin/run"),
        );
        symlink("run", built.package.join("bin/alias")).unwrap();
        assert_eq!(fixture.save(&built, true), "saved", "{layout:?}");

        let restored = fixture.project("restored");
        assert_eq!(fixture.restore(&restored, true), "hit", "{layout:?}");
        assert!(same_file(
            &restored.package.join("bin/run"),
            &restored.dependency.join("bin/tool")
        ));
        assert_eq!(
            fs::read_to_string(restored.package.join("bin/alias")).unwrap(),
            TOOL
        );
        let left: Vec<_> = fs::read_dir(restored.package.join("node_modules"))
            .into_iter()
            .flatten()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(
            left,
            if layout == Layout::Nested {
                vec!["dep"]
            } else {
                Vec::new()
            }
        );

        assert_eq!(
            fixture.restore(&fixture.project("older-release"), false),
            "not-recorded",
            "a release that can't read link records must not find the entry"
        );

        type Damage = fn(&Path);
        let cases: [(&str, Damage); 4] = [
            ("absent", |tool| fs::remove_file(tool).unwrap()),
            ("other size", |tool| write_file(tool, "tool", 0o755)),
            ("not executable", |tool| write_file(tool, TOOL, 0o644)),
            ("a folder", |tool| {
                fs::remove_file(tool).unwrap();
                fs::create_dir(tool).unwrap();
            }),
        ];
        for (case, damage) in cases {
            let project = fixture.project(case);
            damage(&project.dependency.join("bin/tool"));
            assert_eq!(fixture.restore(&project, true), "no-link-target", "{case}");
            assert_eq!(
                fs::read_to_string(project.package.join("bin/run")).unwrap(),
                "script",
                "{case}: a miss leaves the package as it was"
            );
        }
    }
}

#[test]
fn a_link_to_a_changed_dependency_file_is_not_saved() {
    let fixture = Fixture::new(Layout::Hoisted);
    let built = fixture.project("built");
    let tool = built.dependency.join("bin/tool");
    write_file(&tool, "edited tool", 0o755);
    link(&tool, &built.package.join("bin/run"));
    assert_eq!(fixture.save(&built, true), "skipped");
}

#[test]
fn a_build_that_changed_a_dependency_is_not_saved() {
    type Build = fn(&Project);
    let cases: [(&str, Build); 7] = [
        ("moved a file out", |p| {
            fs::rename(p.dependency.join("bin/tool"), p.package.join("bin/run")).unwrap();
        }),
        ("removed a file", |p| {
            fs::remove_file(p.dependency.join("LICENSE")).unwrap();
        }),
        ("added a file", |p| {
            write_file(&p.dependency.join("build/stamp"), "", 0o644);
        }),
        ("changed a file", |p| {
            write_file(&p.dependency.join("LICENSE"), "patched", 0o644);
        }),
        ("made a file executable", |p| {
            set_mode(&p.dependency.join("LICENSE"), 0o755);
        }),
        ("made a file not executable", |p| {
            set_mode(&p.dependency.join("bin/tool"), 0o644);
        }),
        ("took the execute bit npm gave a bin", |p| {
            set_mode(&p.dependency.join("NOTICE"), 0o644);
        }),
    ];
    for layout in [Layout::Hoisted, Layout::Bundled] {
        for (case, build) in cases {
            let fixture = Fixture::new(layout);
            let built = fixture.project("built");
            build(&built);
            assert_eq!(fixture.save(&built, true), "skipped", "{layout:?}: {case}");
        }
    }
}

#[test]
fn a_dependency_bin_npm_fixed_counts_as_unchanged() {
    let fixture = Fixture::new(Layout::Hoisted);
    let built = fixture.project("built");
    write_file(
        &built.dependency.join("bin/cli"),
        "#!/usr/bin/env node\n",
        0o755,
    );
    let mut request = fixture.request("build-ingest", &built, true);
    request["dependencies"][0]["bins"] = json!(["NOTICE", "bin/cli"]);
    let answer = super::build_ingest(&fixture.service, &request, &json!(1), &|_| Ok(()));
    assert_eq!(answer["saved"], "saved", "{answer}");

    let mut non_bin = fixture.request("build-ingest", &fixture.project("non-bin"), true);
    write_file(
        &fixture.dir.path().join("non-bin/node_modules/dep/bin/cli"),
        "#!/usr/bin/env node\n",
        0o755,
    );
    let answer = super::build_ingest(&fixture.service, &non_bin, &json!(2), &|_| Ok(()));
    assert_eq!(answer["saved"], "skipped", "{answer}");
    non_bin["dependencies"][0]["bins"] = json!(["NOTICE", "bin/cli"]);
    let answer = super::build_ingest(&fixture.service, &non_bin, &json!(3), &|_| Ok(()));
    assert_eq!(answer["saved"], "present", "{answer}");
}

#[test]
fn edited_or_unchecked_kept_dependencies_miss_and_are_not_saved() {
    let save_with = |fixture: &Fixture, req: &Value| {
        super::build_ingest(&fixture.service, req, &json!(1), &|_| Ok(()))["saved"].clone()
    };
    let restore_with = |fixture: &Fixture, req: &Value| {
        let answer = super::build_extract(&fixture.service, req, &json!(1), &|_| Ok(()));
        assert_eq!(answer["ok"], true, "{answer}");
        match answer["hit"].as_bool().unwrap() {
            true => json!("hit"),
            false => answer["reason"].clone(),
        }
    };

    let fixture = Fixture::new(Layout::Hoisted);
    let saved_project = fixture.project("saved");
    assert_eq!(fixture.save(&saved_project, true), "saved");

    type Edit = fn(&Project);
    let edits: [(&str, Edit); 5] = [
        ("same size", |p| {
            write_file(&p.dependency.join("bin/tool"), "naitve tool", 0o755);
        }),
        ("one byte shorter", |p| {
            write_file(&p.dependency.join("bin/tool"), "native too", 0o755);
        }),
        ("longer", |p| {
            write_file(&p.dependency.join("bin/tool"), "native tool edited", 0o755);
        }),
        ("non-bin crlf stripped", |p| {
            write_file(
                &p.dependency.join("bin/cli"),
                "#!/usr/bin/env node\n",
                0o755,
            );
        }),
        ("symlink replacement", |p| {
            let target = p.dependency.join("bin/tool");
            fs::remove_file(&target).unwrap();
            symlink("cli", target).unwrap();
        }),
    ];
    for (case, edit) in edits {
        let project = fixture.project(case);
        let mut req = fixture.request("build-extract", &project, true);
        edit(&project);
        req["dependencies"][0]["kept"] = json!(true);
        assert_eq!(restore_with(&fixture, &req), "dependency-changed", "{case}");
        assert_eq!(
            fs::read_to_string(
                fixture
                    .dir
                    .path()
                    .join(case)
                    .join("node_modules/pkg/bin/run")
            )
            .unwrap(),
            "script",
            "{case}"
        );

        let save_dir = format!("save-{case}");
        let save_project = fixture.project(&save_dir);
        edit(&save_project);
        let mut save_req = fixture.request("build-ingest", &save_project, true);
        save_req["dependencies"][0]["kept"] = json!(true);
        assert_eq!(save_with(&fixture, &save_req), "skipped", "{case}");
    }

    let clean = fixture.project("clean-kept");
    write_file(
        &clean.dependency.join("bin/cli"),
        "#!/usr/bin/env node\n",
        0o755,
    );
    let mut clean_req = fixture.request("build-extract", &clean, true);
    clean_req["dependencies"][0]["kept"] = json!(true);
    clean_req["dependencies"][0]["bins"] = json!(["NOTICE", "bin/cli"]);
    assert_eq!(restore_with(&fixture, &clean_req), "hit");

    let missing_store = Fixture::new(Layout::HoistedWithoutStoreEntry);
    let fresh = missing_store.project("fresh");
    assert_eq!(missing_store.save(&fresh, true), "saved");
    let mut kept_missing = missing_store.request("build-extract", &fresh, true);
    kept_missing["dependencies"][0]["kept"] = json!(true);
    assert_eq!(
        restore_with(&missing_store, &kept_missing),
        "dependency-changed"
    );
    let mut kept_missing_save = missing_store.request("build-ingest", &fresh, true);
    kept_missing_save["dependencies"][0]["kept"] = json!(true);
    assert_eq!(save_with(&missing_store, &kept_missing_save), "skipped");

    let trans_fixture = Fixture::new(Layout::Hoisted);
    let trans_dir = trans_fixture.dir.path().join("trans/node_modules/trans");
    write_dependency(&trans_dir);
    set_mode(&trans_dir.join("NOTICE"), 0o755);
    let trans_base = trans_fixture.project("trans");
    let mut trans_save = trans_fixture.request("build-ingest", &trans_base, true);
    trans_save["keptDependencies"] = json!([{
        "name": "trans",
        "dir": trans_dir,
        "integrity": sri(DEPENDENCY).to_sri(),
        "bins": ["NOTICE"],
        "kept": true,
    }]);
    assert_eq!(save_with(&trans_fixture, &trans_save), "saved");
    write_file(&trans_dir.join("bin/tool"), "naitve tool", 0o755);
    assert_eq!(save_with(&trans_fixture, &trans_save), "skipped");
    let mut trans_restore = trans_fixture.request("build-extract", &trans_base, true);
    trans_restore["keptDependencies"] = trans_save["keptDependencies"].clone();
    assert_eq!(
        restore_with(&trans_fixture, &trans_restore),
        "dependency-changed"
    );
}

#[test]
fn a_kept_file_is_read_unless_its_size_and_exact_time_are_the_stores() {
    let fixture = Fixture::new(Layout::Hoisted);
    let saved_project = fixture.project("saved");
    assert_eq!(fixture.save(&saved_project, true), "saved");
    let entry = fixture.service.bridge().store().lookup(&sri(DEPENDENCY));
    let published = entry.unwrap().path().to_path_buf();
    let orig_store_time = fs::symlink_metadata(published.join("bin/tool"))
        .unwrap()
        .modified()
        .unwrap();
    let set_time = |path: &Path, time: SystemTime| {
        fs::File::open(path).unwrap().set_modified(time).unwrap();
    };
    let exact = SystemTime::UNIX_EPOCH + Duration::new(1_700_000_000, 123_456_789);
    let whole_second = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);

    for hardlinked in [false, true] {
        for (case, text, stores_time, time, outcome) in [
            ("unedited", TOOL, exact, exact, "hit"),
            (
                "unedited, other time",
                TOOL,
                exact,
                exact + Duration::from_nanos(1000),
                "hit",
            ),
            (
                "edited",
                "naitve tool",
                exact,
                exact + Duration::from_nanos(1000),
                "dependency-changed",
            ),
            (
                "edited, a time cut to the second",
                "naitve tool",
                whole_second,
                whole_second,
                "dependency-changed",
            ),
            (
                "edited, other size",
                "native tools",
                exact,
                exact,
                "dependency-changed",
            ),
            (
                "edited, old time put back",
                "naitve tool",
                exact,
                exact,
                "hit",
            ),
        ] {
            let case = format!("{case}, hardlinked: {hardlinked}");
            let project = fixture.project(&case);
            if hardlinked {
                for file in ["package.json", "LICENSE", "empty.c", "bin/cli", "bin/tool"] {
                    link(&published.join(file), &project.dependency.join(file));
                }
            }
            let tool = project.dependency.join("bin/tool");
            if !hardlinked || text != TOOL {
                set_time(&published.join("bin/tool"), stores_time);
                fs::remove_file(&tool).unwrap();
                write_file(&tool, text, 0o755);
                set_time(&tool, time);
            } else {
                set_time(&published.join("bin/tool"), orig_store_time);
            }
            let mut request = fixture.request("build-extract", &project, true);
            request["dependencies"][0]["kept"] = json!(true);
            assert_eq!(fixture.answer(&request), outcome, "{case}");
        }
    }
}

#[test]
fn a_build_saved_by_an_older_release_is_made_again_once() {
    for records_links in [false, true] {
        let fixture = Fixture::new(Layout::Hoisted);
        let first = fixture.project("first");
        let output = first.package.join("built.txt");
        assert_eq!(fixture.restore(&first, records_links), "not-recorded");
        wait_for_key_secret(&fixture);
        fixture.write_build_of_an_older_release(&first, records_links, "from an edited dependency");

        assert_eq!(fixture.restore(&first, records_links), "not-recorded");
        assert!(!output.exists(), "records_links: {records_links}");

        write_file(&output, "from the published dependency", 0o644);
        assert_eq!(fixture.save(&first, records_links), "saved");
        let second = fixture.project("second");
        assert_eq!(fixture.restore(&second, records_links), "hit");
        assert_eq!(
            fs::read_to_string(second.package.join("built.txt")).unwrap(),
            "from the published dependency",
            "records_links: {records_links}"
        );
    }
}

#[test]
fn an_older_entry_that_lost_a_link_is_compared_once() {
    let fixture = Fixture::new(Layout::Hoisted);
    let built = fixture.project("built");
    link(
        &built.dependency.join("bin/tool"),
        &built.package.join("bin/run"),
    );
    assert_eq!(fixture.save(&built, false), "saved");
    assert_eq!(
        fixture.restore(&fixture.project("first"), true),
        "lost-link"
    );

    let second = fixture.project("second");
    fs::remove_file(second.dependency.join("bin/tool")).unwrap();
    assert_eq!(
        fixture.restore(&second, true),
        "lost-link",
        "without the file, only the note from the first restore can tell"
    );
}

#[test]
fn a_link_to_a_file_npm_made_executable_is_restored() {
    let fixture = Fixture::new(Layout::Hoisted);
    let project = |name| {
        let project = fixture.project(name);
        (project.dependency.join("NOTICE"), project)
    };
    let (source, built) = project("built");
    link(&source, &built.package.join("bin/run"));
    assert_eq!(fixture.save(&built, true), "saved");

    let (source, restored) = project("restored");
    assert_eq!(fixture.restore(&restored, true), "hit");
    assert!(same_file(&source, &restored.package.join("bin/run")));
    let (source, not_executable) = project("not-executable");
    set_mode(&source, 0o644);
    assert_eq!(fixture.restore(&not_executable, true), "no-link-target");
}

#[test]
fn only_an_older_entry_that_lost_a_link_misses() {
    type Build = fn(&Project);
    let cases: [(&str, Build, bool); 4] = [
        (
            "a link to the dependency",
            |p| {
                link(&p.dependency.join("bin/tool"), &p.package.join("bin/run"));
            },
            true,
        ),
        (
            "a file as large as one of the dependency",
            |p| write_file(&p.package.join("bin/run"), "naitve tool", 0o755),
            false,
        ),
        (
            "an empty file like one of the dependency",
            |p| write_file(&p.package.join("build/stamp"), "", 0o644),
            false,
        ),
        (
            "a build output",
            |p| write_file(&p.package.join("build/addon.node"), "compiled", 0o755),
            false,
        ),
    ];
    for (case, build, lost) in cases {
        let fixture = Fixture::new(Layout::Hoisted);
        let built = fixture.project("built");
        build(&built);
        assert_eq!(fixture.save(&built, false), "saved", "{case}");

        let first = fixture.restore(&fixture.project("first"), true);
        if lost {
            assert_eq!(first, "lost-link", "{case}");
            assert_eq!(fixture.save(&built, true), "saved", "{case}");
        } else {
            assert_eq!(first, "hit", "{case}");
            assert_eq!(
                fixture.save(&built, true),
                "present",
                "{case}: checked once"
            );
        }
        assert_eq!(
            fixture.restore(&fixture.project("second"), true),
            "hit",
            "{case}"
        );
        assert_eq!(
            fixture.restore(&fixture.project("older-release"), false),
            "hit",
            "{case}: an older release still finds its own entry"
        );
    }
}

#[test]
fn a_miss_creates_the_key_secret_before_the_save_needs_it() {
    let fixture = Fixture::new(Layout::Hoisted);
    let project = fixture.project("a");
    let secret = fixture.dir.path().join("store/v2/git/hmac-key");
    assert!(!secret.exists());
    assert_eq!(fixture.restore(&project, true), "not-recorded");
    wait_for_key_secret(&fixture);
    let created = fs::read(&secret).unwrap();
    assert_eq!(fixture.save(&project, true), "saved");
    assert_eq!(fs::read(&secret).unwrap(), created);
    assert_eq!(fixture.restore(&fixture.project("b"), true), "hit");
}

#[test]
fn a_store_that_cannot_hold_a_key_secret_only_loses_the_save() {
    let fixture = Fixture::new(Layout::Hoisted);
    let project = fixture.project("a");
    let secrets = fixture.dir.path().join("store/v2/git");
    fs::create_dir_all(&secrets).unwrap();
    set_mode(&secrets, 0o555);
    if fs::write(secrets.join("probe"), "").is_ok() {
        return;
    }
    assert_eq!(fixture.restore(&project, true), "not-recorded");
    assert_eq!(fixture.save(&project, true), Value::Null);
    assert_eq!(fs::read_dir(&secrets).unwrap().count(), 0);
    set_mode(&secrets, 0o755);
    assert_eq!(fixture.save(&project, true), "saved");
}

#[test]
fn a_save_needs_the_project_only_until_it_says_so() {
    let fixture = Fixture::new(Layout::Hoisted);
    let built = fixture.project("built");
    link(
        &built.dependency.join("bin/tool"),
        &built.package.join("bin/run"),
    );
    let messages = Mutex::new(Vec::new());
    let remove_the_project = |message: &Value| {
        messages.lock().unwrap().push(message.clone());
        fs::remove_dir_all(fixture.dir.path().join("built"))
    };
    let request = fixture.request("build-ingest", &built, true);
    let answer = super::build_ingest(&fixture.service, &request, &json!(1), &remove_the_project);
    assert_eq!(answer["saved"], "saved", "{answer}");
    assert_eq!(
        messages.into_inner().unwrap(),
        [json!({ "id": 1, "projectIsRead": true })]
    );

    let restored = fixture.project("restored");
    assert_eq!(fixture.restore(&restored, true), "hit");
    assert_eq!(
        fs::read_to_string(restored.package.join("bin/run")).unwrap(),
        TOOL
    );
}

#[test]
fn an_older_entry_whose_command_is_not_executable_misses() {
    let fixture = Fixture::new(Layout::Hoisted);
    let built = fixture.project("built");
    set_mode(&built.package.join("bin/run"), 0o644);
    assert_eq!(fixture.save(&built, true), "saved");

    for (linked_bins, outcome) in [
        (json!([]), "hit"),
        (json!(["LICENSE", "bin/run"]), "command-not-executable"),
        (json!(["not-shipped"]), "hit"),
    ] {
        let project = fixture.project(&linked_bins.to_string().replace('/', "-"));
        let mut request = fixture.request("build-extract", &project, true);
        request["linkedBins"] = linked_bins;
        assert_eq!(fixture.answer(&request), outcome, "{request}");
    }

    let linked = Fixture::new(Layout::Hoisted);
    let built = linked.project("built");
    link(
        &built.dependency.join("bin/tool"),
        &built.package.join("bin/run"),
    );
    assert_eq!(linked.save(&built, true), "saved");
    let project = linked.project("linked");
    let mut request = linked.request("build-extract", &project, true);
    request["linkedBins"] = json!(["bin/run"]);
    assert_eq!(linked.answer(&request), "hit", "a command that is a link");
}
