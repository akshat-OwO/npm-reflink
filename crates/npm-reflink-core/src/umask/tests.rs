use super::*;

#[test]
fn parse_npm_umask_mirrors_npmcli_config() {
    assert_eq!(parse_npm_umask("022"), Some(Umask::new(0o022)));
    assert_eq!(parse_npm_umask("0022"), Some(Umask::new(0o022)));
    assert_eq!(parse_npm_umask("0o22"), Some(Umask::new(0o022)));
    assert_eq!(parse_npm_umask("00"), Some(Umask::new(0)));
    assert_eq!(parse_npm_umask("18"), Some(Umask::new(0o022)));
    assert_eq!(parse_npm_umask("22"), Some(Umask::new(0o026)));
    for raw in [
        "0", "", "0o", "08", "0x12", "-1", "abc", " 022", "1.5", "0o9",
    ] {
        assert_eq!(parse_npm_umask(raw), None, "`{raw}` must be rejected");
    }
}
