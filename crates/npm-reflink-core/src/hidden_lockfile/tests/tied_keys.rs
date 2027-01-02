use std::collections::BTreeMap;

use serde_json::Value;

use crate::{
    extraneous::edit_lockfile_bins,
    hidden_lockfile::{SW_KEY_ORDER, SourceOrder, stringify_nice_like},
    json_format::JsonFormat,
};

const COMPOSED: &str = "\u{e9}";
const DECOMPOSED: &str = "e\u{301}";

fn lockfile(location: &str, first: &str, second: &str) -> String {
    format!(
        r#"{{
  "name": "{COMPOSED}",
  "packages": {{
    "{location}/{first}": {{
      "version": "1.0.0",
      "bin": {{
        "a": "a.js",
        "{first}": "b.js",
        "{second}": "b.js",
        "z": "z.js"
      }}
    }},
    "{location}/{second}": {{
      "version": "1.0.0"
    }}
  }}
}}
"#
    )
}

#[test]
fn names_with_equal_collation_keep_the_order_of_the_source() {
    for (first, second) in [(COMPOSED, DECOMPOSED), (DECOMPOSED, COMPOSED)] {
        let text = lockfile("packages", first, second);
        let value: Value = serde_json::from_str(&text).unwrap();
        let format = JsonFormat::default();
        assert!(format.matches_text(&text));
        let source = SourceOrder::of(&text);
        let written = stringify_nice_like(source, &value, SW_KEY_ORDER, &format).unwrap();
        assert_eq!(written, text);

        let store = lockfile("store", first, second);
        let value: Value = serde_json::from_str(&store).unwrap();
        let source_location = |loc: &str| loc.replace("store", "packages");
        let source = source.with_locations(&source_location);
        let written = stringify_nice_like(source, &value, SW_KEY_ORDER, &format).unwrap();
        let bins = |text: &str| text[text.find("\"bin\"").unwrap()..].to_owned();
        let end = |text: &str| text.find('}').unwrap();
        let (written, store) = (bins(&written), bins(&store));
        assert_eq!(written[..end(&written)], store[..end(&store)]);
    }
}

#[test]
fn edited_bins_with_equal_collation_keep_the_order_of_the_source() {
    for (first, second) in [(COMPOSED, DECOMPOSED), (DECOMPOSED, COMPOSED)] {
        let text = lockfile("packages", first, second);
        let bins = [("a", "new.js"), (first, "b.js"), (second, "b.js")];
        let bins: BTreeMap<String, String> = bins
            .into_iter()
            .map(|(name, target)| (name.to_owned(), target.to_owned()))
            .collect();
        let edits = BTreeMap::from([(format!("packages/{first}"), Some(bins))]);
        let expected = text
            .replace("a.js", "new.js")
            .replace("\"b.js\",\n        \"z\": \"z.js\"", "\"b.js\"");
        assert_eq!(edit_lockfile_bins(&text, &edits, "\n").unwrap(), expected);
    }
}
