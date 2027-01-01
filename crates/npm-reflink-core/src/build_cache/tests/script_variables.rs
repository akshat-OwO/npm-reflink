use super::*;

#[test]
fn a_build_is_keyed_by_the_variables_its_scripts_read() {
    let key_of = |fields: Value| {
        let mut changed = inputs();
        changed.package.manifest = manifest(fields);
        id(&changed)
    };
    let pkg = |field: &str, value: Value| {
        let mut fields = json!({"name": "pkg", "version": "1.0.0", "bin": {"pkg": "cli.js"}});
        fields[field] = value;
        key_of(fields)
    };
    for (case, other) in [
        ("string command", pkg("bin", json!("cli.js"))),
        ("command name", pkg("bin", json!({"other": "cli.js"}))),
        ("command file", pkg("bin", json!({"pkg": "other.js"}))),
        ("config", pkg("config", json!({"port": "1"}))),
        ("engines", pkg("engines", json!({"node": "*"}))),
    ] {
        assert_ne!(other, id(&inputs()), "{case}");
    }
    assert_eq!(pkg("license", json!("MIT")), id(&inputs()));
}
