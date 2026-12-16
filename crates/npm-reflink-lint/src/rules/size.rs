use crate::{Rule, Violation, classify::Class, lex::Lang};

const PRODUCTION_LIMIT: usize = 500;
const TEST_LIMIT: usize = 800;
const JS_WIDTH: usize = 100;

pub fn line_count(src: &str) -> usize {
    src.matches('\n').count() + usize::from(!src.is_empty() && !src.ends_with('\n'))
}

pub(super) fn check(rel: &str, src: &str, class: Class) -> Vec<Violation> {
    let mut out = Vec::new();
    let (limit, kind) = if class.test {
        (TEST_LIMIT, "test")
    } else {
        (PRODUCTION_LIMIT, "production")
    };
    let lines = line_count(src);
    if lines > limit {
        let message = format!("{lines} lines; {kind} files may have at most {limit}");
        out.push(Violation::new(Rule::MaxLines, rel, 1, message));
    }
    if class.lang == Lang::Js {
        for (i, line) in src.split('\n').enumerate() {
            let width = line.trim_end_matches('\r').chars().count();
            if width > JS_WIDTH {
                let message = format!("line is {width} chars; at most {JS_WIDTH} allowed");
                out.push(Violation::new(Rule::JsLineWidth, rel, i + 1, message));
            }
        }
    }
    out
}
