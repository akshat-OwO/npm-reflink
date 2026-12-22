use std::path::Path;

use super::{block::find_blocks, *};

const HOOK: &str = "/home/u/.npm-reflink/hook.cjs";

#[test]
fn upsert_replaces_stale_block_in_place_and_drops_duplicates() {
    let old = snippet(Shell::Zsh, Path::new("/old/hook.cjs"));
    let new = snippet(Shell::Zsh, Path::new(HOOK));
    let file = format!("top\n{old}middle\n{old}bottom\n");
    let out = upsert_block(file.as_bytes(), &new).unwrap().unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        format!("top\n{new}middle\nbottom\n")
    );
    let removed = remove_blocks(format!("a\n{new}b\n").as_bytes())
        .unwrap()
        .unwrap();
    assert_eq!(removed, b"a\nb\n");
}

#[test]
fn unterminated_block_is_an_error() {
    let file = format!("x\n{BLOCK_START}\nexport A=1\n");
    assert!(find_blocks(file.as_bytes()).is_err());
    assert!(remove_blocks(file.as_bytes()).is_err());
}

#[cfg(unix)]
#[test]
fn disable_deletes_only_profiles_enable_created_and_never_symlinks() {
    use std::{collections::BTreeMap, fs};

    use npm_reflink_testing::TempDir;

    let tmp = TempDir::new().unwrap();
    let home = tmp.path();
    let env = AdminEnv::for_test(BTreeMap::new(), home, home, false);
    let conf_d = home.join(".config/fish/conf.d");
    let fish = conf_d.join(FISH_FILE);
    fs::create_dir_all(&conf_d).unwrap();

    let dotfiles = home.join("dotfiles");
    fs::create_dir(&dotfiles).unwrap();
    fs::write(dotfiles.join("blank.fish"), "  \n").unwrap();
    std::os::unix::fs::symlink(dotfiles.join("blank.fish"), &fish).unwrap();
    enable(&env, &[Shell::Fish], false, None).unwrap();
    assert!(
        fs::read_to_string(dotfiles.join("blank.fish"))
            .unwrap()
            .contains(BLOCK_START)
    );
    let out = disable(&env).unwrap();
    assert!(out.contains("removed block from"), "{out}");
    assert!(fs::symlink_metadata(&fish).unwrap().is_symlink());
    assert_eq!(
        fs::read_to_string(dotfiles.join("blank.fish")).unwrap(),
        "  \n"
    );

    fs::remove_file(&fish).unwrap();
    fs::write(&fish, "").unwrap();
    enable(&env, &[Shell::Fish], false, None).unwrap();
    disable(&env).unwrap();
    assert_eq!(fs::read(&fish).unwrap(), b"");

    fs::remove_file(&fish).unwrap();
    enable(&env, &[Shell::Fish], false, None).unwrap();
    let created = fs::read_to_string(&fish).unwrap();
    assert!(created.contains(CREATED_NOTE), "{created}");
    assert!(
        enable(&env, &[Shell::Fish], false, None)
            .unwrap()
            .contains("unchanged")
    );
    let out = disable(&env).unwrap();
    assert!(
        out.contains("deleted ~/.config/fish/conf.d/npm-reflink.fish"),
        "{out}"
    );
    assert!(!fish.exists());

    enable(&env, &[Shell::Fish], false, None).unwrap();
    let mut appended = fs::read(&fish).unwrap();
    appended.extend_from_slice(b"  \n");
    fs::write(&fish, &appended).unwrap();
    let out = disable(&env).unwrap();
    assert!(out.contains("removed block from"), "{out}");
    assert_eq!(fs::read(&fish).unwrap(), b"  \n");
    fs::remove_file(&fish).unwrap();

    std::os::unix::fs::symlink(dotfiles.join("new.fish"), &fish).unwrap();
    enable(&env, &[Shell::Fish], false, None).unwrap();
    assert!(dotfiles.join("new.fish").is_file());
    disable(&env).unwrap();
    assert!(fs::symlink_metadata(&fish).unwrap().is_symlink());
    assert!(!dotfiles.join("new.fish").exists());
}
