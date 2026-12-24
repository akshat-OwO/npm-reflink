use super::*;

const LOADED_EARLY: &str = "loading npm's pacote while the binary answers";

fn accept_the_peer_without_changing_sizes(dir: &Path) -> std::io::Result<()> {
    for file in ["ws/package.json", "package-lock.json"] {
        let path = dir.join(file);
        let text = fs::read_to_string(&path)?;
        assert!(text.contains("\"^01.0.0\""), "{text}");
        fs::write(&path, text.replace("\"^01.0.0\"", "\">=1.0.0\""))?;
    }
    Ok(())
}

#[test]
fn an_expected_hand_over_installs_what_npm_installs() {
    if !assert_npm_available()
        || !resolves_with_fast_path(Strategy::Hoisted)
        || std::thread::available_parallelism().unwrap().get() < 2
    {
        return;
    }
    let h = Harness::new();
    let files = foretold::project_npm_resolves_every_time();
    let vanilla = h.dir("vanilla");
    let hooked = h.dir("hooked");
    for dir in [&vanilla, &hooked] {
        write_project(dir, &files);
    }
    for (case, change, loaded_early, native) in [
        ("no-lockfile", None, false, None),
        ("first-hand-over", None, false, None),
        ("second-hand-over", None, true, Some(false)),
        (
            "not-handed-over",
            Some(accept_the_peer_without_changing_sizes as fn(&Path) -> std::io::Result<()>),
            true,
            Some(true),
        ),
        ("after-a-wrong-guess", None, false, Some(true)),
    ] {
        let mut outputs = Vec::new();
        for (dir, hook) in [(&vanilla, false), (&hooked, true)] {
            if let Some(change) = change {
                change(dir).unwrap();
            }
            let out = h.npm_cmd(dir, hook).arg("install").output().unwrap();
            assert!(out.status.success(), "{case}: {}", stderr_str(&out));
            outputs.push(out);
        }
        let stderr = stderr_str(&outputs[1]);
        assert_eq!(
            stderr.contains(LOADED_EARLY),
            loaded_early,
            "{case}: {stderr}"
        );
        if let Some(native) = native {
            assert_eq!(
                !stderr.contains("status=fallback"),
                native,
                "{case}: {stderr}"
            );
        }
        assert_eq!(npm_summary(&outputs[1]), npm_summary(&outputs[0]), "{case}");
        assert_projects_match(&vanilla, &hooked);
    }
}
