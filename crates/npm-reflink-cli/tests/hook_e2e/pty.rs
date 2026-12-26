use super::*;

#[cfg(all(test, unix))]
pub(super) fn run_in_pty(cmd: &Command) -> Option<Output> {
    type_in_pty(cmd, None)
}

#[cfg(unix)]
pub(super) fn type_in_pty(cmd: &Command, typed: Option<(&Path, &str)>) -> Option<Output> {
    match spawn_in_pty(cmd, typed, None)?.wait_with_output() {
        Ok(output) => Some(output),
        Err(err) => panic!("could not collect Python PTY helper output: {err}"),
    }
}

#[cfg(unix)]
pub(super) fn spawn_in_pty(
    cmd: &Command,
    typed: Option<(&Path, &str)>,
    progress_seen: Option<&Path>,
) -> Option<std::process::Child> {
    let program = cmd.get_program().to_string_lossy().into_owned();
    let args: Vec<String> = cmd
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let mut argv = Vec::with_capacity(args.len() + 1);
    argv.push(program);
    argv.extend(args);

    let py_script = r#"
import fcntl, os, select, signal, sys, termios, time

trigger, text, progress_seen = sys.argv[1:4]
argv = sys.argv[4:]
fd, slave = os.openpty()
pid = os.fork()
if pid == 0:
    os.close(fd)
    os.setsid()
    fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
    for target in (0, 1, 2):
        os.dup2(slave, target)
    if slave > 2:
        os.close(slave)
    os.execvp(argv[0], argv)

chunks = []
sent = False
deadline = time.monotonic() + 120

def read_ready(timeout):
    global progress_seen
    try:
        r, _, _ = select.select([fd], [], [], timeout)
    except InterruptedError:
        return True
    if fd not in r:
        return False
    try:
        data = os.read(fd, 4096)
    except OSError:
        return False
    if data:
        chunks.append(data)
        # One frame can span several reads.
        if progress_seen != "-" and b"Adding packages" in b"".join(chunks):
            with open(progress_seen, "w"):
                pass
            progress_seen = "-"
    return bool(data)

while True:
    if trigger != "-" and not sent and os.path.exists(trigger):
        os.write(fd, text.encode())
        sent = True
    if time.monotonic() > deadline:
        os.killpg(pid, signal.SIGKILL)
    if read_ready(0.02):
        continue
    done_pid, status = os.waitpid(pid, os.WNOHANG)
    if done_pid == pid:
        while read_ready(0.05):
            pass
        break

os.close(slave)
os.close(fd)
sys.stdout.buffer.write(b"".join(chunks))
sys.stdout.buffer.flush()
sys.exit(os.waitstatus_to_exitcode(status))
"#;

    let mut py = Command::new("python3");
    py.arg("-c")
        .arg(py_script)
        .arg(typed.map_or_else(|| "-".into(), |(when, _)| when.as_os_str().to_owned()))
        .arg(typed.map_or("", |(_, text)| text))
        .arg(progress_seen.map_or_else(|| "-".into(), |p| p.as_os_str().to_owned()))
        .args(&argv)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    if let Some(dir) = cmd.get_current_dir() {
        py.current_dir(dir);
    }
    for (k, v) in cmd.get_envs() {
        match v {
            Some(val) => {
                py.env(k, val);
            }
            None => {
                py.env_remove(k);
            }
        }
    }
    match py.spawn() {
        Ok(child) => Some(child),
        Err(err)
            if err.kind() == std::io::ErrorKind::NotFound && std::env::var_os("CI").is_none() =>
        {
            None
        }
        Err(err) => panic!("could not start Python PTY helper: {err}"),
    }
}
