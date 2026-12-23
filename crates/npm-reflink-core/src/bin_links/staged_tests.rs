use npm_reflink_testing::TempDir;

use super::{tests::make_plan, *};

#[cfg(unix)]
#[test]
fn workspace_bin_into_node_modules_follows_the_staged_tree() {
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    let mode = |file: &Path| fs::metadata(file).unwrap().permissions().mode() & 0o777;
    for replaces_a_tree in [false, true] {
        let tmp = TempDir::new().unwrap();
        let project = tmp.path();
        let live = project.join("node_modules/reg/script.js");
        let staged_nm = project.join("node_modules.tmp");
        let staged = staged_nm.join("reg/script.js");
        let mut scripts = vec![&staged];
        scripts.extend(replaces_a_tree.then_some(&live));
        for script in scripts {
            fs::create_dir_all(script.parent().unwrap()).unwrap();
            fs::write(script, b"console.log('reg')\n").unwrap();
            fs::set_permissions(script, fs::Permissions::from_mode(0o644)).unwrap();
        }
        let workspace = project.join("packages/a");
        fs::create_dir_all(&workspace).unwrap();
        symlink(
            "../../node_modules/reg/script.js",
            workspace.join("file.js"),
        )
        .unwrap();
        symlink("../../node_modules/reg", workspace.join("dir")).unwrap();
        symlink("../../node_modules/.bin/reg", workspace.join("command")).unwrap();

        let workspace_node = PlannedNode {
            path: "node_modules/a".to_owned(),
            name: "a".to_owned(),
            version: Some("1.0.0".to_owned()),
            kind: PlannedNodeKind::Link {
                link_target: "packages/a".to_owned(),
            },
            mutable: false,
            in_bundle: false,
            has_bundle_dependencies: false,
            optional: false,
            dev: false,
            peer: false,
            dev_optional: false,
            optional_set: Vec::new(),
            bins: BTreeMap::from([
                ("file".to_owned(), "file.js".to_owned()),
                ("dir".to_owned(), "dir/script.js".to_owned()),
                ("command".to_owned(), "command".to_owned()),
                ("unbuilt".to_owned(), "dist/unbuilt.js".to_owned()),
            ]),
        };
        let package_node = PlannedNode {
            path: "node_modules/reg".to_owned(),
            name: "reg".to_owned(),
            kind: PlannedNodeKind::Package {
                integrity: "sha512-reg".to_owned(),
                resolved: None,
                derived: None,
            },
            bins: BTreeMap::from([("reg".to_owned(), "script.js".to_owned())]),
            ..workspace_node.clone()
        };
        let plan = make_plan(vec![workspace_node, package_node]);
        let roots = BTreeMap::from([("node_modules".to_owned(), staged_nm.clone())]);
        let workspaces = ["packages/a"];

        materialize_bin_links(project, &plan, &roots, &workspaces, Umask::new(0o022), 2).unwrap();

        for (name, target) in [
            ("file", "../a/file.js"),
            ("dir", "../a/dir/script.js"),
            ("command", "../a/command"),
        ] {
            assert_eq!(
                fs::read_link(staged_nm.join(".bin").join(name)).unwrap(),
                Path::new(target)
            );
        }
        assert!(fs::symlink_metadata(staged_nm.join(".bin/unbuilt")).is_err());
        assert_eq!(mode(&staged), 0o755);
        if replaces_a_tree {
            assert_eq!(mode(&live), 0o644, "the old tree stays as it was");
        }

        let tool = project.join("tool.js");
        fs::write(&tool, b"console.log('tool')\n").unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o644)).unwrap();
        fs::create_dir_all(workspace.join("node_modules/old")).unwrap();
        symlink(&tool, workspace.join("node_modules/old/cli.js")).unwrap();
        for lost in ["../../node_modules/reg/gone.js", "node_modules/old/cli.js"] {
            fs::remove_dir_all(staged_nm.join(".bin")).unwrap();
            fs::remove_file(workspace.join("file.js")).unwrap();
            symlink(lost, workspace.join("file.js")).unwrap();
            let err =
                materialize_bin_links(project, &plan, &roots, &workspaces, Umask::new(0o022), 2);
            assert!(matches!(err, Err(BinLinksError::UnsafeTarget { .. })));
        }
        assert_eq!(mode(&tool), 0o644);

        fs::remove_dir_all(staged_nm.join(".bin")).unwrap();
        materialize_bin_links(project, &plan, &roots, &[], Umask::new(0o022), 2).unwrap();
        assert!(fs::symlink_metadata(staged_nm.join(".bin/file")).is_ok());
        assert_eq!(mode(&tool), 0o755, "a file: dependency keeps its own tree");
    }
}
