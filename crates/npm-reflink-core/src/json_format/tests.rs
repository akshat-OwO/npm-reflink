use super::*;

#[test]
fn matches_text_checks_opening_indent_and_trailing_newline() {
    let sp2 = JsonFormat::default();
    let tab = JsonFormat::detect("{\n\t\"a\": 1\n}\n");
    let crlf = JsonFormat::detect("{\r\n  \"a\": 1\r\n}\r\n");
    let double_nl = JsonFormat::detect("{\n\n  \"a\": 1\n\n}\n\n");

    assert!(sp2.matches_text("{\n  \"name\": \"a\"\n}\n"));
    assert!(!sp2.matches_text("{\n    \"name\": \"a\"\n}\n"));
    assert!(!sp2.matches_text("{\n\t\"name\": \"a\"\n}\n"));
    assert!(!sp2.matches_text("{\r\n  \"name\": \"a\"\r\n}\r\n"));
    assert!(!sp2.matches_text("{\"name\":\"a\"}"));
    assert!(!sp2.matches_text("\u{feff}{\n  \"name\": \"a\"\n}\n"));
    assert!(!sp2.matches_text("{\n  \"name\": \"a\"\n}"));
    assert!(!sp2.matches_text("{\n  \"name\": \"a\"\n}\r\n"));
    assert!(!sp2.matches_text("{\n  \"name\": \"a\"\n}\n\n"));

    assert!(tab.matches_text("{\n\t\"name\": \"a\"\n}\n"));
    assert!(!tab.matches_text("{\n  \"name\": \"a\"\n}\n"));

    assert!(crlf.matches_text("{\r\n  \"name\": \"a\"\r\n}\r\n"));
    assert!(!crlf.matches_text("{\n  \"name\": \"a\"\n}\n"));

    assert!(double_nl.matches_text("{\n\n  \"name\": \"a\"\n\n}\n\n"));
    assert!(!double_nl.matches_text("{\n  \"name\": \"a\"\n}\n"));

    assert!(sp2.matches_text("{\n  \"name\": \"a\",\n  \"packages\": {\n    \"\": {}\n  }\n}\n"));
    assert!(!sp2.matches_text("{\n  \"name\": \"a\",\n  \"packages\": {\n\t\"\": {}\n  }\n}\n"));
    assert!(
        !sp2.matches_text("{\n  \"name\": \"a\",\n  \"packages\": {\n      \"\": {}\n  }\n}\n")
    );
    assert!(
        !sp2.matches_text("{\n  \"name\": \"a\",\r\n  \"packages\": {\n    \"\": {}\n  }\n}\n")
    );
    assert!(!crlf.matches_text(
        "{\r\n  \"name\": \"a\",\n  \"packages\": {\r\n    \"\": {}\r\n  }\r\n}\r\n"
    ));
}

#[test]
fn lockfile_header_fields_follow_npm_order() {
    let format = JsonFormat::default();
    assert!(format.matches_text("{\n  \"lockfileVersion\": 3,\n  \"requires\": true\n}\n"));
    assert!(!format.matches_text("{\n  \"requires\": true,\n  \"lockfileVersion\": 3\n}\n"));
    assert!(!format.matches_text("{\n  \"requires\" : true,\n  \"lockfileVersion\": 3\n}\n"));
    assert!(!format.matches_text("{\n  \"requires\": true,\n  \"lockfileVersion\"\t: 3\n}\n"));
}
