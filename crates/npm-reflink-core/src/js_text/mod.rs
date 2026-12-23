#[cfg(test)]
mod tests;

use serde_json::{Number, Value};

const LARGEST_EXPONENT_IN_FULL: i32 = 20;
const SMALLEST_EXPONENT_IN_FULL: i32 = -6;

pub(crate) fn js_string(value: &Value) -> Option<String> {
    Some(match value {
        Value::Null => "null".to_owned(),
        Value::Bool(value) => value.to_string(),
        Value::Number(number) => js_number(number),
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::Null => Some(String::new()),
                item => js_string(item),
            })
            .collect::<Option<Vec<_>>>()?
            .join(","),
        Value::Object(object) if object.contains_key("toString") => return None,
        Value::Object(_) => "[object Object]".to_owned(),
    })
}

pub(crate) fn js_number(number: &Number) -> String {
    let Some(value) = number.as_f64() else {
        return number.to_string();
    };
    if value == 0.0 {
        return "0".to_owned();
    }
    let scientific = format!("{:e}", value.abs());
    let Some((mantissa, exponent)) = scientific
        .split_once('e')
        .and_then(|(mantissa, exponent)| Some((mantissa, exponent.parse::<i32>().ok()?)))
    else {
        return number.to_string();
    };
    let digits = mantissa.replace('.', "");
    let sign = if value < 0.0 { "-" } else { "" };
    if !(SMALLEST_EXPONENT_IN_FULL..=LARGEST_EXPONENT_IN_FULL).contains(&exponent) {
        return format!("{sign}{mantissa}e{exponent:+}");
    }
    let shift = exponent.unsigned_abs() as usize;
    if exponent < 0 {
        return format!("{sign}0.{}{digits}", "0".repeat(shift - 1));
    }
    match digits.split_at_checked(shift + 1) {
        Some((whole, "")) => format!("{sign}{whole}"),
        Some((whole, fraction)) => format!("{sign}{whole}.{fraction}"),
        None => format!("{sign}{digits:0<width$}", width = shift + 1),
    }
}
