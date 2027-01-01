use std::cmp::Ordering;

use serde_json::Value;

const PREFERRED: [&str; 8] = [
    "name",
    "version",
    "lockfileVersion",
    "resolved",
    "integrity",
    "requires",
    "packages",
    "dependencies",
];

const PUNCTUATION: &str = " _-,;:!?.'\"()[]{}@*/\\&#%`^+<=>|~$";

pub fn npm_lockfile_text(value: &Value) -> String {
    npm_json_text(value, "  ", "\n")
}

pub fn npm_json_text(value: &Value, indent: &str, newline: &str) -> String {
    let mut out = String::new();
    write(value, indent, 0, &mut out);
    out.push('\n');
    out.replace('\n', newline)
}

fn write(value: &Value, indent: &str, depth: usize, out: &mut String) {
    let close = |out: &mut String, end: char| {
        out.push('\n');
        out.push_str(&indent.repeat(depth));
        out.push(end);
    };
    match value {
        Value::Array(items) if !items.is_empty() => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                out.push_str(if i == 0 { "\n" } else { ",\n" });
                out.push_str(&indent.repeat(depth + 1));
                write(item, indent, depth + 1, out);
            }
            close(out, ']');
        }
        Value::Object(obj) if !obj.is_empty() => {
            let mut entries: Vec<(&String, &Value)> = obj.iter().collect();
            entries.sort_by(|(a, av), (b, bv)| {
                let by_kind = av.is_object().cmp(&bv.is_object());
                by_kind.then_with(|| compare_keys(a, b))
            });
            out.push('{');
            for (i, (key, value)) in entries.into_iter().enumerate() {
                out.push_str(if i == 0 { "\n" } else { ",\n" });
                out.push_str(&indent.repeat(depth + 1));
                out.push_str(&Value::from(key.as_str()).to_string());
                out.push_str(": ");
                write(value, indent, depth + 1, out);
            }
            close(out, '}');
        }
        _ => out.push_str(&value.to_string()),
    }
}

fn compare_keys(a: &str, b: &str) -> Ordering {
    let preferred = |key| PREFERRED.iter().position(|p| *p == key);
    match (preferred(a), preferred(b)) {
        (Some(x), Some(y)) => x.cmp(&y),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => collation(a).cmp(&collation(b)).then_with(|| b.cmp(a)),
    }
}

fn collation(key: &str) -> Vec<(bool, usize, char)> {
    key.chars()
        .map(|c| match PUNCTUATION.find(c) {
            Some(rank) => (false, rank, ' '),
            None => (true, 0, c.to_ascii_lowercase()),
        })
        .collect()
}
