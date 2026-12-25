use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

use super::*;

const SWITCHING: &str = "npm warn npm-reflink NPM_REFLINK_HARDLINKS=0: this node_modules shares";
const STILL_SHARED: &str = "npm warn npm-reflink NPM_REFLINK_HARDLINKS=0: files in this \
                            node_modules may still be shared";
const DEEPER: &str = "node_modules/keep/dist/node_modules/deeper/index.js";

struct Trees {
    vanilla: PathBuf,
    hooked: PathBuf,
    elsewhere: PathBuf,
}

impl Trees {
    fn installed_with_hardlinks(
        h: &Harness,
        label: &str,
        strategy: Strategy,
        from: &Files,
    ) -> Self {
        let trees = Self {
            vanilla: h.dir_for(&format!("{label}-vanilla"), strategy),
            hooked: h.dir_for(&format!("{label}-hooked"), strategy),
            elsewhere: h.tmp.path().join(format!("{label}-elsewhere.js")),
        };
        fs::write(&trees.elsewhere, "deeper\n").unwrap();
        fs::set_permissions(&trees.elsewhere, fs::Permissions::from_mode(0o444)).unwrap();
        for (dir, hook) in [(&trees.vanilla, false), (&trees.hooked, true)] {
            write_project(dir, from);
            h.npm(dir, hook, &["ci"]);
            let deeper = dir.join(DEEPER);
            fs::create_dir_all(deeper.parent().unwrap()).unwrap();
            if hook {
                fs::hard_link(&trees.elsewhere, deeper).unwrap();
            } else {
                fs::write(deeper, "deeper\n").unwrap();
            }
            fs::write(dir.join("node_modules/keep/README.md"), "edited\n").unwrap();
            add_build_output(dir);
        }
        assert_eq!(fs::metadata(&trees.elsewhere).unwrap().nlink(), 2);
        trees
    }

    fn install(&self, h: &Harness, label: &str, args: &[&str], envs: &[(&str, &str)]) -> String {
        let plain = h.npm(&self.vanilla, false, args);
        let out = private_npm(h, &self.hooked, args, envs);
        let stderr = stderr_str(&out);
        assert!(out.status.success(), "{label}: {stderr}");
        assert_eq!(npm_summary(&out), npm_summary(&plain), "{label}: {stderr}");
        assert_projects_match(&self.vanilla, &self.hooked);
        stderr
    }

    fn assert_own_files(&self, label: &str) {
        assert_eq!(
            shared_or_read_only(&self.hooked),
            Vec::<PathBuf>::new(),
            "{label}"
        );
        assert_eq!(
            fs::read_to_string(&self.elsewhere).unwrap(),
            "deeper\n",
            "{label}"
        );
        for folder in [&self.hooked, &self.hooked.join("node_modules")] {
            let left: Vec<_> = fs::read_dir(folder)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .filter(|name| name.contains("npm-reflink"))
                .collect();
            assert_eq!(left, Vec::<String>::new(), "{label}");
        }
    }
}

fn private_npm(h: &Harness, dir: &Path, args: &[&str], envs: &[(&str, &str)]) -> Output {
    h.npm_cmd(dir, true)
        .env("NPM_REFLINK_HARDLINKS", "0")
        .envs(envs.iter().copied())
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn turning_hardlinks_off_gives_the_whole_tree_its_own_files_once() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let old = h.project_files("gen-old", OLD);
    let new = h.project_files("gen-new", NEW);
    let only_manifest = vec![new[0].clone()];
    for (label, strategy, to, args, warnings) in [
        ("nothing", Strategy::Hoisted, &old, &["install"][..], 1),
        ("changes", Strategy::Hoisted, &new, &["install"], 1),
        ("linked", Strategy::Linked, &new, &["install"], 1),
        (
            "npm-resolves",
            Strategy::Hoisted,
            &only_manifest,
            &["install", "--silent"],
            0,
        ),
    ] {
        let trees = Trees::installed_with_hardlinks(&h, label, strategy, &old);
        if label == "nothing" {
            let shared = shared_or_read_only(&trees.hooked);
            for flag in ["--dry-run", "--package-lock-only"] {
                let out = private_npm(&h, &trees.hooked, &["install", flag], &[]);
                let stderr = stderr_str(&out);
                assert!(!stderr.contains(SWITCHING), "{flag}: {stderr}");
                assert_eq!(shared_or_read_only(&trees.hooked), shared, "{flag}");
            }
        }
        for dir in [&trees.vanilla, &trees.hooked] {
            write_project(dir, to);
        }
        let stderr = trees.install(&h, label, args, &[]);
        assert_eq!(
            stderr.matches(SWITCHING).count(),
            warnings,
            "{label}: {stderr}"
        );
        assert!(!stderr.contains(STILL_SHARED), "{label}: {stderr}");
        trees.assert_own_files(label);

        let stderr = trees.install(&h, label, &["install"], &[]);
        assert!(!stderr.contains(SWITCHING), "{label}: {stderr}");
        assert!(
            stderr.contains("own files: recorded") || stderr.contains("\"recorded\":true"),
            "{label}: {stderr}"
        );
        trees.assert_own_files(label);
    }
}

#[test]
fn a_switch_that_stops_halfway_says_so_and_the_next_install_finishes_it() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let old = h.project_files("gen-old", OLD);
    for (label, fault, why) in [
        (
            "disk-full",
            "shared-file-copied@1=ENOSPC",
            Some("no space left"),
        ),
        ("worker-killed", "shared-file-replaced@1", Some("stopped")),
        ("npm-killed", "shared-file-replaced@1=KILL_BOTH", None),
    ] {
        let trees = Trees::installed_with_hardlinks(&h, label, Strategy::Hoisted, &old);
        let faults = [("NPM_REFLINK_TEST_FAULT", fault)];
        if let Some(why) = why {
            let stderr = trees.install(&h, label, &["install"], &faults);
            let told = stderr
                .lines()
                .find(|line| line.starts_with(STILL_SHARED))
                .unwrap_or_else(|| panic!("{label}: {stderr}"));
            assert!(told.contains(why), "{label}: {told}");
        } else {
            let out = private_npm(&h, &trees.hooked, &["install"], &faults);
            assert!(!out.status.success(), "{label}: {}", stderr_str(&out));
        }
        assert_eq!(
            fs::read_to_string(&trees.elsewhere).unwrap(),
            "deeper\n",
            "{label}"
        );

        trees.install(&h, label, &["install"], &[]);
        trees.assert_own_files(label);
    }
}

#[test]
fn updates_with_private_files_stay_private_and_match_npm() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let one = h.project_files("gen-one", ONE_TOOL);
    let two = h.project_files("gen-two", TWO_TOOLS);
    let own_scripts = with_own_script(&one);
    let workspace = with_prepared_workspace(&one);
    let workspace_add = with_prepared_workspace(&two);
    let ignores_every_script = npm_major_version().is_some_and(|major| major >= 11);
    let trees = Trees {
        vanilla: h.dir("private-vanilla"),
        hooked: h.dir("private-hooked"),
        elsewhere: h.tmp.path().join("elsewhere.js"),
    };
    fs::write(&trees.elsewhere, "deeper\n").unwrap();
    for (label, files, command_missing, command) in [
        ("first", &one, false, "ci"),
        ("add", &two, false, "install"),
        ("remove", &one, false, "install"),
        ("command-missing", &two, true, "install"),
        ("own-scripts", &own_scripts, false, "install"),
        ("own-scripts-add", &two, false, "install"),
        ("workspace", &workspace, false, "install"),
        ("workspace-add", &workspace_add, false, "install"),
    ] {
        for dir in [&trees.vanilla, &trees.hooked] {
            write_project(dir, files);
            if command_missing {
                fs::remove_file(dir.join("node_modules/tool-a/cli.js")).unwrap();
            }
        }
        let args: &[&str] = if label.starts_with("workspace") {
            &[command, "--ignore-scripts"]
        } else {
            &[command]
        };
        let stderr = trees.install(&h, label, args, &[]);
        assert!(!stderr.contains(SWITCHING), "{label}: {stderr}");
        assert_eq!(
            stderr.contains("in-place update: added="),
            matches!(label, "add" | "remove" | "own-scripts-add")
                || (label == "workspace-add" && ignores_every_script),
            "{label}: {stderr}"
        );
        if label != "first" && !command_missing {
            assert!(
                stderr.contains("own files: recorded") || stderr.contains("\"recorded\":true"),
                "{label}: {stderr}"
            );
        }
        trees.assert_own_files(label);
    }
    for dir in [&trees.vanilla, &trees.hooked] {
        let prepared = fs::read_to_string(dir.join("packages/ws/prepared")).unwrap_or_default();
        let runs = if ignores_every_script { "" } else { "1 1 " };
        assert_eq!(prepared, runs, "{}", dir.display());
    }
}
