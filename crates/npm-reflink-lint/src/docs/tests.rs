use super::*;

#[test]
fn checks_visible_words_across_markup_with_source_positions() {
    let rules = Rules::load().unwrap();
    let src = "é https://example.org/?filter[name]=powerful [**Let’s** dive\ninto](https://example.org) the details.\n\n| Heading |\n| --- |\n| Utilize |";
    let found = check(src, &rules, false);
    assert_eq!(
        found.iter().map(|f| (f.id, f.offset)).collect::<Vec<_>>(),
        [
            ("D004", src.find("Let’s").unwrap()),
            ("D001", src.find("Utilize").unwrap())
        ]
    );
}

#[test]
fn excludes_examples_destinations_and_partial_words() {
    let src = "`leverage` [API](utilize) https://example.com/powerful https://example.org/?filter[name]=powerful\n\n~~~sh\nseamless\n~~~\n\n    leverage\n\nLet that sink into the sand. Unleveraged.";
    assert!(check(src, &Rules::load().unwrap(), true).is_empty());
}

#[test]
fn allows_one_rule_for_one_block() {
    let rules = Rules::load().unwrap();
    let src = "<!-- doc-lint-allow W005 -->\n\nOne — two — three — four.\n\nA — B — C — D.";
    let found = check(src, &rules, true);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(
        (found[0].id, found[0].offset),
        ("W005", src.find("A —").unwrap())
    );

    let src = "<!-- doc-lint-allow D001 -->\n\nLeverage powerful tools.\n\nUtilize tools.";
    assert_eq!(
        check(src, &rules, false)
            .iter()
            .map(|f| f.id)
            .collect::<Vec<_>>(),
        ["D002", "D001"]
    );
}

#[test]
fn counts_wrapped_prose_only_on_request() {
    let rules = Rules::load().unwrap();
    let src = "word\n".repeat(301);
    assert!(check(&src, &rules, false).is_empty());
    assert_eq!(
        check(&src, &rules, true)
            .iter()
            .map(|f| f.id)
            .collect::<Vec<_>>(),
        ["W002", "W003", "W001"]
    );
}

#[test]
fn reports_specific_fixes_for_stock_phrases() {
    let rules = Rules::load().unwrap();
    for (id, src) in [
        ("D001", "Leverage the cache."),
        ("D002", "A seamless upgrade."),
        ("D003", "It’s worth  noting that npm runs."),
        ("D004", "Let's dive into npm."),
        ("D005", "Let that sink in."),
        ("D006", "In order to run npm, install Node."),
        ("D007", "Check the end result."),
        ("D008", "It’s not just fast, it’s reliable."),
        ("D009", "Facilitate the upgrade."),
        ("D010", "Unlock the power of caching."),
        ("D011", "Run it!!"),
    ] {
        let found = check(src, &rules, false);
        assert_eq!(found.len(), 1, "{src}: {found:?}");
        assert_eq!(found[0].id, id, "{src}");
    }
}
