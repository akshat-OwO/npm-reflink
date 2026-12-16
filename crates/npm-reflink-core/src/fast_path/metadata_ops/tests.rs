use std::{collections::BTreeSet, path::PathBuf};

use super::*;

fn paths(names: impl IntoIterator<Item = String>) -> Vec<PathBuf> {
    names.into_iter().map(PathBuf::from).collect()
}

fn numbered(count: usize) -> Vec<PathBuf> {
    paths((0..count).map(|i| format!("s/p{i:03}")))
}

fn groups_of(names: &[&str]) -> Vec<Vec<String>> {
    let set: BTreeSet<PathBuf> = names.iter().map(PathBuf::from).collect();
    let sorted: Vec<&Path> = set.iter().map(PathBuf::as_path).collect();
    let groups = Groups::of(&sorted);
    (0..groups.len())
        .map(|g| {
            groups
                .get(g)
                .iter()
                .map(|&i| sorted[i].to_str().unwrap().to_owned())
                .collect()
        })
        .collect()
}

#[test]
fn returns_the_first_failing_item_across_an_aliased_group() {
    let mut items = numbered(100);
    items.push(PathBuf::from("s/P050"));
    items.sort();
    let p020 = items.iter().position(|p| p == Path::new("s/p020")).unwrap();
    for _ in 0..50 {
        let result = for_each_entry(&items, 4, PathBuf::as_path, |p| match p.to_str() {
            Some("s/p020" | "s/p050") => Err(p.clone()),
            _ => Ok(()),
        });
        assert_eq!(result, Err(items[p020].clone()));
    }
}

#[test]
fn groups_keep_case_aliases_in_path_order() {
    assert_eq!(
        groups_of(&[
            "/Proj/nm/@ws/Foo",
            "/Proj/nm/@ws/bar",
            "/Proj/nm/@ws/foo",
            "/Proj/nm/@ws/zed",
        ]),
        [
            vec!["/Proj/nm/@ws/Foo", "/Proj/nm/@ws/foo"],
            vec!["/Proj/nm/@ws/bar"],
            vec!["/Proj/nm/@ws/zed"],
        ]
    );
    assert_eq!(
        groups_of(&[
            "nm/JSONStream/node_modules",
            "nm/X/node_modules",
            "nm/a/node_modules/@Scope",
            "nm/a/node_modules/@other",
            "nm/a/node_modules/@scope",
            "nm/x/node_modules/@y",
        ]),
        [
            vec!["nm/JSONStream/node_modules"],
            vec![
                "nm/X/node_modules",
                "nm/a/node_modules/@Scope",
                "nm/a/node_modules/@scope",
                "nm/x/node_modules/@y",
            ],
            vec!["nm/a/node_modules/@other"],
        ]
    );
}

#[test]
fn groups_keep_every_path_together_when_any_is_not_ascii() {
    for names in [
        ["nm/caf\u{e9}", "nm/cafe\u{301}", "nm/other"],
        ["nm/\u{212a}", "nm/k", "nm/other"],
    ] {
        let groups = groups_of(&names);
        assert_eq!(groups.len(), 1, "{groups:?}");
        assert_eq!(groups[0].len(), 3, "{groups:?}");
    }
}
