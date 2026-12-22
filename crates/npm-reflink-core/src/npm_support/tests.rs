use std::{fs, path::Path};

use super::list_supported_npm_majors;

#[test]
fn user_docs_name_the_supported_npm_majors() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for (file, claim) in [
        (
            "docs/platforms.md",
            format!("| npm | {}.", list_supported_npm_majors("and")),
        ),
        (
            "README.md",
            format!("with npm {}.", list_supported_npm_majors("or")),
        ),
    ] {
        let text = fs::read_to_string(repo.join(file)).unwrap();
        assert!(text.contains(&claim), "{file} does not say `{claim}`");
    }
}
