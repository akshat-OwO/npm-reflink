use super::*;

fn scan(major: u32, args: &[&str]) -> (Vec<Item>, Vec<String>) {
    let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    let mut scanner = Scanner::new(NoptTables::for_npm_major(Some(major)), &args);
    let mut items = Vec::new();
    while let Some(item) = scanner.next_item() {
        let stop = matches!(item, Item::EndOfOptions { .. });
        items.push(item);
        if stop {
            break;
        }
    }
    (items, scanner.into_rest())
}

fn positionals(major: u32, args: &[&str]) -> Vec<String> {
    let (items, rest) = scan(major, args);
    let mut out: Vec<String> = items
        .into_iter()
        .filter_map(|i| match i {
            Item::Positional(t) => Some(t.text),
            _ => None,
        })
        .collect();
    out.extend(rest);
    out
}

#[test]
fn tables_are_sorted_and_select_by_major() {
    assert!(tables::KEYS.windows(2).all(|w| w[0].0 <= w[1].0));
    assert!(tables::SHORTHANDS.windows(2).all(|w| w[0].0 <= w[1].0));
    let all_majors = (1u8 << tables::NPM_VERSIONS.len()) - 1;
    assert!(
        tables::KEYS
            .iter()
            .all(|k| k.2 != 0 && k.2 & !all_majors == 0)
    );
    assert!(
        NoptTables::for_npm_major(Some(10))
            .key_type("strict-allow-scripts")
            .is_none()
    );
    assert!(
        NoptTables::for_npm_major(Some(11))
            .key_type("strict-allow-scripts")
            .is_some()
    );
    assert_eq!(NoptTables::for_npm_major(Some(9)).mask, 1);
    assert_eq!(
        NoptTables::for_npm_major(None).mask,
        NoptTables::for_npm_major(Some(99)).mask
    );
}

#[test]
fn resolves_shorthands_globs_and_abbreviations_like_nopt() {
    let t = NoptTables::for_npm_major(Some(11));
    assert_eq!(t.resolve_short("--registry"), None);
    assert_eq!(t.resolve_short("--reg"), Some(vec!["--registry"]));
    assert_eq!(t.resolve_short("-g"), Some(vec!["--global"]));
    assert_eq!(t.resolve_short("-s"), Some(vec!["--loglevel", "silent"]));
    assert_eq!(t.resolve_short("-gC"), Some(vec!["--global", "--prefix"]));
    assert_eq!(
        t.resolve_short("--cach"),
        Some(vec!["--call", "--all", "--call", "--usage"])
    );
    assert_eq!(t.resolve_short("--regis"), None);
    assert_eq!(t.key_abbrev("regis"), Some("registry"));
    assert_eq!(t.key_abbrev("cache"), Some("cache"));
    assert_eq!(t.key_abbrev("cach"), None);
    assert_eq!(t.resolve_short("--porc"), Some(vec!["--parseable"]));
}

#[test]
fn reads_values_the_way_nopt_does() {
    assert_eq!(
        positionals(11, &["--reg", "https://r.example", "ci"]),
        ["ci"]
    );
    assert_eq!(positionals(11, &["--cache", "install", "ci"]), ["ci"]);
    assert_eq!(positionals(11, &["--cache", "-g", "ci"]), ["ci"]);
    assert_eq!(positionals(11, &["-m", "-g", "ci"]), ["ci"]);
    assert_eq!(positionals(11, &["-m", "install", "ci"]), ["ci"]);
    assert_eq!(positionals(11, &["--json", "ls"]), ["ls"]);
    assert_eq!(positionals(11, &["--json", "true", "ci"]), ["ci"]);
    assert_eq!(positionals(11, &["--global=ci"]), ["ci"]);
    assert_eq!(positionals(11, &["--color", "always", "ci"]), ["ci"]);
    assert_eq!(positionals(11, &["--cach", "/x", "ci"]), ["/x", "ci"]);
    assert_eq!(positionals(11, &["--no-cache", "/x", "ci"]), ["/x", "ci"]);
    assert_eq!(positionals(11, &["--no-registry", "true", "ci"]), ["ci"]);
    assert_eq!(positionals(11, &["--no-loglevel", "warn", "ci"]), ["ci"]);
    assert_eq!(positionals(11, &["--no-depth", "3", "ci"]), ["ci"]);
    assert_eq!(positionals(11, &["--no-browser", "firefox", "ci"]), ["ci"]);
    assert_eq!(positionals(11, &["--frobnicate", "x", "ci"]), ["x", "ci"]);
    assert_eq!(positionals(11, &["--frobnicate=x", "ci"]), ["ci"]);
    assert_eq!(positionals(11, &["--cache", "--", "ci"]), ["ci"]);
}
