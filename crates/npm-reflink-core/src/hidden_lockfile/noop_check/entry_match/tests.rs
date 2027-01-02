use super::differs_only_in_left_out_lines;

#[test]
fn only_fields_the_linked_layout_drops_may_be_missing() {
    let locked = "{\n  \"version\": \"1.0.0\",\n  \"integrity\": \"sha512-a\",\n  \"dev\": true,\n  \"license\": \"MIT\",\n  \"peer\": true\n}";
    for (installed, matches) in [
        (locked, true),
        (
            "{\n  \"version\": \"1.0.0\",\n  \"license\": \"MIT\"\n}",
            true,
        ),
        (
            "{\n  \"version\": \"1.0.0\",\n  \"license\": \"ISC\"\n}",
            false,
        ),
        ("{\n  \"version\": \"1.0.0\"\n}", false),
        ("{\n  \"license\": \"MIT\"\n}", false),
        (
            "{\n  \"version\": \"1.0.0\",\n  \"license\": \"MIT\",\n  \"os\": \"x\"\n}",
            false,
        ),
        ("{}", false),
        ("", false),
    ] {
        assert_eq!(
            differs_only_in_left_out_lines(installed, locked),
            matches,
            "{installed}"
        );
    }
}

#[test]
fn a_line_is_skipped_only_when_it_is_one_dropped_field_of_the_package() {
    for (what, installed, locked) in [
        (
            "a nested field",
            "{\n  \"version\": \"1.0.0\",\n  \"engines\": {\n    \"node\": \">=16\"\n  }\n}",
            "{\n  \"version\": \"1.0.0\",\n  \"engines\": {\n    \"dev\": \"1\",\n    \"node\": \">=16\"\n  }\n}",
        ),
        (
            "a nested field at the end",
            "{\n  \"engines\": {\n    \"node\": \">=16\"\n  }\n}",
            "{\n  \"engines\": {\n    \"node\": \">=16\",\n    \"peer\": \"1\"\n  }\n}",
        ),
        (
            "a nested field indented like the package's",
            "{\n  \"engines\": {\n  \"node\": \">=16\"\n  }\n}",
            "{\n  \"engines\": {\n  \"dev\": \"1\",\n  \"node\": \">=16\"\n  }\n}",
        ),
        (
            "two fields on a line",
            "{\n  \"version\": \"1.0.0\",\n  \"hasInstallScript\": true\n}",
            "{\n  \"version\": \"1.0.0\",\n  \"integrity\": \"sha512-a\", \"license\": \"MIT\",\n  \"hasInstallScript\": true\n}",
        ),
        (
            "two fields on the last line",
            "{\n  \"version\": \"1.0.0\"\n}",
            "{\n  \"version\": \"1.0.0\",\n  \"dev\": true, \"license\": \"MIT\"\n}",
        ),
        (
            "a longer name",
            "{\n  \"version\": \"1.0.0\"\n}",
            "{\n  \"version\": \"1.0.0\",\n  \"peers\": true\n}",
        ),
    ] {
        assert!(!differs_only_in_left_out_lines(installed, locked), "{what}");
    }
}
