use std::{os::unix::process::CommandExt as _, process::Stdio, sync::mpsc, thread, time::Duration};

use super::*;

const FORWARDING: &str = r#"const fs = require('node:fs');
const path = require('node:path');
const file = path.join(__dirname, 'forwarding');
const forwards = (event, listener) =>
  event === 'SIGTERM' && ['handleSignal', 'forward'].includes(listener.name);
process.on('newListener', (event, listener) => {
  if (forwards(event, listener)) process.nextTick(() => fs.writeFileSync(file, ''));
});
process.on('removeListener', (event, listener) => {
  if (forwards(event, listener)) process.nextTick(() => fs.rmSync(file, { force: true }));
});
"#;

pub(super) struct StopsScriptsOnFailure {
    group: String,
}

impl Drop for StopsScriptsOnFailure {
    fn drop(&mut self) {
        if thread::panicking() {
            let _ = Command::new("kill")
                .args(["-KILL", "--", &self.group])
                .status();
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum SignalGoesTo {
    Npm,
    ForegroundScript,
}

pub(super) fn terminate_once(
    started: &Path,
    npm: &mut Command,
    signal_goes_to: SignalGoesTo,
) -> (Output, StopsScriptsOnFailure) {
    let preload = TempDir::new().unwrap();
    if signal_goes_to == SignalGoesTo::ForegroundScript {
        let file = preload.path().join("forwarding.cjs");
        fs::write(&file, FORWARDING).unwrap();
        let hook = npm
            .get_envs()
            .find(|(name, _)| *name == "NODE_OPTIONS")
            .and_then(|(_, value)| value?.to_str())
            .unwrap_or_default();
        let options = format!("{hook} {}", node_options_for_hook(&file));
        npm.env("NODE_OPTIONS", options.trim());
    }
    let npm = npm
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .unwrap();
    let pid = npm.id().to_string();
    let scripts = StopsScriptsOnFailure {
        group: format!("-{pid}"),
    };
    wait_for(started);
    if signal_goes_to == SignalGoesTo::ForegroundScript {
        wait_for(&preload.path().join("forwarding"));
    }
    let sent = Command::new("kill").args(["-TERM", &pid]).status().unwrap();
    assert!(sent.success());
    let (ended, end) = mpsc::channel();
    thread::spawn(move || ended.send(npm.wait_with_output()));
    let out = end
        .recv_timeout(Duration::from_secs(60))
        .expect("npm and its scripts should close their output after SIGTERM")
        .unwrap();
    (out, scripts)
}
