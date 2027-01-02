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
