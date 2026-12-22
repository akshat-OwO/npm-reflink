use super::*;

#[test]
fn extract_hook_ingests_new_packages_then_serves_them_and_matches_vanilla_install_and_update() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let first = h.project("first", "");
    let second = h.project("second", "");
    let vanilla = h.project("vanilla", "");

    let out = h.hooked(&first, INSTALL_ARGS);
    let log = stderr_str(&out);
    assert!(log.contains("hook extract hook installed"), "{log}");
    assert_eq!(count(&log, "hook extract miss (not-cached)"), 7, "{log}");
    assert_eq!(count(&log, "hook ingest cacache"), 7, "{log}");
    assert_eq!(h.store_entry_count(), 7);
    let builds = npm_major_version().is_some_and(|major| major < 12);
    assert_eq!(
        log.contains("hook build save saved node_modules/fresh-scripted\n"),
        builds,
        "{log}"
    );
    assert_eq!(h.built_entry_count(), usize::from(builds));

    let out = h.hooked(&second, INSTALL_ARGS);
    let log = stderr_str(&out);
    assert_eq!(count(&log, "hook extract hit (store"), 7, "{log}");
    assert!(!log.contains("hook build hit"), "{log}");
    assert_eq!(count(&log, "hook extract miss"), 0, "{log}");
    assert!(
        log.contains("hook extract hook: hits=7 misses=0 bypassed=0"),
        "{log}"
    );
    assert_store_pristine(&h.store);

    h.vanilla(&vanilla, INSTALL_ARGS);
    assert_project_matches(&vanilla, &first);
    assert_project_matches(&vanilla, &second);
    let installed = snapshot_tree(&vanilla.join("node_modules"));

    let log = stderr_str(&h.hooked(&first, &["update"]));
    assert!(!log.contains("fast-path"), "{log}");
    assert_eq!(count(&log, "hook extract miss (not-cached)"), 1, "{log}");
    assert_eq!(count(&log, "hook ingest cacache"), 1, "{log}");
    let log = stderr_str(&h.hooked(&second, &["update"]));
    assert_eq!(count(&log, "hook extract hit (store"), 1, "{log}");
    h.vanilla(&vanilla, &["update"]);
    assert!(
        fs::read_to_string(vanilla.join("node_modules/fresh-pkg/index.js"))
            .unwrap()
            .contains("v1.1")
    );
    assert_project_matches(&vanilla, &first);
    assert_project_matches(&vanilla, &second);

    assert_eq!(h.store_entry_count(), 8);
    assert_store_pristine(&h.store);

    #[cfg(unix)]
    {
        assert_eq!(
            empty_stored_file(&h.store, "@fresh/scoped", "lib/index.js"),
            1
        );
        let damaged = h.project("damaged", "");
        let log = stderr_str(&h.hooked(&damaged, INSTALL_ARGS));
        assert!(
            log.contains("extract hook: hits=7 misses=0 bypassed=0"),
            "{log}"
        );
        let repaired = h.project("repaired", "");
        let log = stderr_str(&h.hooked(&repaired, INSTALL_ARGS));
        let warning = format!(
            "npm warn npm-reflink discarded a damaged Package Store copy of @fresh/scoped@1.0.0: \
             `lib/index.js` changed size. The last install in {} used it, so run `npm ci` there\n",
            fs::canonicalize(&damaged).unwrap().display()
        );
        assert_eq!(log.matches(&warning).count(), 1, "{log}");
        assert_trees_match_npm(
            &installed,
            &snapshot_tree(&repaired.join("node_modules")),
            true,
        );
        assert_store_pristine(&h.store);
    }
}

#[cfg(unix)]
#[test]
fn extract_hook_falls_back_when_the_worker_crashes_or_hangs() {
    if !assert_npm_available() {
        return;
    }
    let h = Harness::new();
    let warm = h.project("warm", "");
    h.hooked(&warm, INSTALL_ARGS);

    let fake = h.path("fake-worker.cjs");
    fs::write(&fake, FAKE_WORKER).unwrap();
    let vanilla = h.project("vanilla", "");
    h.vanilla(&vanilla, INSTALL_ARGS);

    const HANG_TIMEOUT_MS: &str = "1500";

    for mode in ["crash", "hang"] {
        let wrapper = h.path(&format!("npm-reflink-{mode}"));
        let script = format!(
            "#!/bin/sh\nif [ \"$1\" = worker ]; then unset NODE_OPTIONS; exec node '{}' {mode} '{}' \"$@\"; fi\nexec '{}' \"$@\"\n",
            fake.display(),
            bin_path().display(),
            bin_path().display()
        );
        fs::write(&wrapper, script).unwrap();
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let fake_log = h.path(&format!("{mode}.log"));
        let project = h.project(mode, "");
        let out = {
            let cache = project.with_extension("cache");
            let mut cmd = hooked_npm_cmd(&project, h.tmp.path(), &cache, &h.store, &h.hook, true);
            cmd.args(INSTALL_ARGS)
                .env("NPM_REFLINK_RESOLVE_PREFETCH", "0")
                .env("NPM_REFLINK_PACKUMENT_INDEX", "0")
                .env("NPM_REFLINK_BIN", &wrapper)
                .env("FAKE_WORKER_LOG", &fake_log);
            if mode == "hang" {
                cmd.env("NPM_REFLINK_WORKER_TIMEOUT_MS", HANG_TIMEOUT_MS);
            }
            cmd.output().unwrap()
        };
        assert_ok(&out, &format!("{} {:?}", mode, INSTALL_ARGS));
        let log = stderr_str(&out);
        let fake_events = fs::read_to_string(&fake_log).unwrap_or_else(|err| {
            panic!(
                "{mode}: failed to read fake worker log `{}`: {err}\nstdout:\n{}\nstderr:\n{log}",
                fake_log.display(),
                String::from_utf8_lossy(&out.stdout),
            );
        });
        assert!(log.contains("extract worker unavailable"), "{mode}: {log}");
        match mode {
            "crash" => {
                assert!(
                    fake_events.contains("served 1"),
                    "{mode}: missing `served 1` in fake log:\n{fake_events}\nstderr:\n{log}"
                );
                assert!(
                    fake_events.contains("crash"),
                    "{mode}: missing `crash` in fake log:\n{fake_events}\nstderr:\n{log}"
                );
                assert!(
                    log.contains("worker exited with SIGKILL") || log.contains("stdin EPIPE"),
                    "{mode}: {log}"
                );
            }
            _ => {
                assert!(
                    fake_events.contains("staged"),
                    "{mode}: missing `staged` in fake log:\n{fake_events}\nstderr:\n{log}"
                );
                assert!(
                    log.contains(&format!("timed out after {HANG_TIMEOUT_MS}ms")),
                    "{mode}: {log}"
                );
            }
        }
        assert_project_matches(&vanilla, &project);

        let pid: i32 = fake_events
            .lines()
            .find_map(|l| l.strip_prefix("start pid="))
            .unwrap_or_else(|| {
                panic!("{mode}: missing `start pid=` in fake log:\n{fake_events}\nstderr:\n{log}")
            })
            .parse()
            .unwrap();
        let alive = std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(
            !alive,
            "{mode}: fake worker {pid} still running after npm exited"
        );
    }
    assert_store_pristine(&h.store);
}

#[cfg(test)]
const FAKE_WORKER: &str = r#"'use strict';
const fs = require('node:fs');
const path = require('node:path');
const { spawn } = require('node:child_process');
const [mode, real, ...args] = process.argv.slice(2);
const note = (msg) => fs.appendFileSync(process.env.FAKE_WORKER_LOG, `${msg}\n`);
note(`start pid=${process.pid}`);
let buf = '';
const lines = (chunk, onLine) => {
  buf += chunk;
  let i;
  while ((i = buf.indexOf('\n')) !== -1) {
    const line = buf.slice(0, i + 1);
    buf = buf.slice(i + 1);
    onLine(line);
  }
};
if (mode === 'hang') {
  // Stage a partial package exactly where the real worker would, then never answer.
  process.stdin.on('data', (chunk) => lines(chunk, (line) => {
    const req = JSON.parse(line);
    if (req.op !== 'extract') return;
    const staging = path.join(path.dirname(req.dest), `.npm-reflink-x-${process.pid}-${req.id}-${path.basename(req.dest)}`);
    fs.mkdirSync(staging, { recursive: true });
    fs.writeFileSync(path.join(staging, 'partial'), '');
    note(`staged ${staging}`);
  }));
  setInterval(() => {}, 1000);
} else {
  // Let the real worker answer the first request, then die by SIGKILL on the next one.
  const child = spawn(real, args, { stdio: ['pipe', 'pipe', 'inherit'] });
  let forwarded = false;
  let served = false;
  let wantCrash = false;
  const crash = () => {
    note('crash');
    child.kill('SIGKILL');
    process.kill(process.pid, 'SIGKILL');
  };
  child.stdout.on('data', (chunk) => {
    process.stdout.write(chunk, () => {
      served = true;
      note('served 1');
      if (wantCrash) crash();
    });
  });
  process.stdin.on('data', (chunk) => lines(chunk, (line) => {
    if (!forwarded) {
      forwarded = true;
      child.stdin.write(line);
    } else if (served) {
      crash();
    } else {
      wantCrash = true;
    }
  }));
}
"#;
