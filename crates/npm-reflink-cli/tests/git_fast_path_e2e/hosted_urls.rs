use super::*;

#[test]
fn github_urls_take_the_fast_path() {
    if skip() {
        return;
    }
    let mut f = Fixture::new();
    f.package_json = "{\n  \"name\": \"hosted-url\",\n  \"version\": \"1.0.0\",\n  \
                      \"dependencies\": {\n    \
                      \"hosted\": \"https://github.com/fixture/hosted.git#v1.0\"\n  }\n}\n"
        .to_owned();
    let locked = vanilla_lockfile(&f, "locked");
    let locked = fs::read_to_string(locked.join("package-lock.json")).unwrap();
    let (before, listed) = locked.split_once("\"resolved\": \"git+").unwrap();
    let (_, after) = listed.split_once('#').unwrap();

    let mut cases = vec![("ssh", "git+ssh://git@github.com/fixture/hosted.git", "ci")];
    if npm_major_version().unwrap_or(0) >= 12 {
        cases.push((
            "https",
            "git+https://github.com/fixture/hosted.git",
            "install",
        ));
    }
    for (case, resolved, command) in cases {
        let project = |label: &str| {
            let dir = f.project(&format!("{case}-{label}"), true);
            let lock = format!("{before}\"resolved\": \"{resolved}#{after}");
            fs::write(dir.join("package-lock.json"), lock).unwrap();
            dir
        };
        f.hooked(&project("recorded"), PRIVATE, &[]);
        let (vanilla, hooked) = (project("vanilla"), project("hooked"));
        for (command, status) in [(command, "done"), ("install", "noop")] {
            f.vanilla(&vanilla, &[command]);
            let out = f
                .hooked_args_cmd(&hooked, PRIVATE, &[], &[command])
                .output()
                .unwrap();
            assert_ok(&out, "hooked npm");
            let log = stderr_str(&out);
            assert!(
                log.contains(&format!("fast-path status={status} ")),
                "{case} {command}: {log}"
            );
            assert_project_matches(&vanilla, &hooked);
        }
    }
}
