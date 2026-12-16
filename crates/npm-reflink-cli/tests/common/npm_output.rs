use super::*;

pub fn parse_single_json_stdout(out: &std::process::Output) -> serde_json::Value {
    let stdout = String::from_utf8_lossy(&out.stdout);
    let trimmed = stdout.trim();
    assert!(
        !trimmed.is_empty(),
        "expected JSON object on stdout, got empty output; stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut stream = serde_json::Deserializer::from_str(trimmed).into_iter::<serde_json::Value>();
    let first = stream
        .next()
        .unwrap_or_else(|| panic!("no JSON on stdout: {stdout:?}"))
        .unwrap_or_else(|e| panic!("invalid JSON on stdout ({e}): {stdout:?}"));
    assert!(
        stream.next().is_none(),
        "expected exactly one JSON object on stdout, got trailing data: {stdout:?}"
    );
    assert!(
        first.is_object(),
        "expected JSON object on stdout, got: {first}"
    );
    first
}

pub fn stderr_str(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

pub fn assert_ok(out: &std::process::Output, label: &str) {
    assert!(
        out.status.success(),
        "{label} failed (exit {:?}):\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}

pub fn strip_npm_summary_duration(line: &str) -> &str {
    line.rsplit_once(" in ")
        .filter(|(_, tail)| {
            let t = tail.trim();
            t.ends_with("ms") || t.ends_with('s') || t.ends_with('m')
        })
        .map_or(line, |(head, _)| head)
}

pub fn npm_summary(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .find(|line| {
            line.starts_with("added ")
                || line.starts_with("removed ")
                || line.starts_with("changed ")
                || line.starts_with("up to date")
        })
        .map(|line| strip_npm_summary_duration(line).to_owned())
        .unwrap_or_default()
}

pub fn npm_error_lines(stderr: &str) -> Vec<String> {
    stderr
        .lines()
        .filter(|line| line.starts_with("npm error") && !line.contains("complete log"))
        .map(str::to_owned)
        .collect()
}
