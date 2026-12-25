use proptest::prelude::*;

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

proptest! {
    #[test]
    fn umask_modes_never_grant_masked_group_other_or_execute_bits(
        mask_raw in any::<u32>(),
        exec_raw in any::<u32>(),
    ) {
        let umask = Umask::new(mask_raw);
        prop_assert_eq!(umask.bits(), mask_raw & 0o777);

        let fmode = umask.file_mode(exec_raw);
        prop_assert_eq!(fmode & !0o777, 0);
        prop_assert_eq!(fmode & 0o600, 0o600);
        prop_assert_eq!((fmode & 0o077) & umask.bits(), 0);
        prop_assert_eq!(fmode & 0o111, (exec_raw & 0o111) & !umask.bits());

        let dmode = umask.dir_mode();
        prop_assert_eq!(dmode & !0o777, 0);
        prop_assert_eq!(dmode & 0o700, 0o700);
        prop_assert_eq!((dmode & 0o077) & umask.bits(), 0);
        prop_assert_eq!(umask.exec_mode(), dmode);
    }

    #[test]
    fn umask_union_is_commutative_associative_and_idempotent(
        a in 0u32..=0o777,
        b in 0u32..=0o777,
        c in 0u32..=0o777,
    ) {
        let ua = Umask::new(a);
        let ub = Umask::new(b);
        let uc = Umask::new(c);
        prop_assert_eq!(ua.union(ub), ub.union(ua));
        prop_assert_eq!(ua.union(ub).union(uc), ua.union(ub.union(uc)));
        prop_assert_eq!(ua.union(ua), ua);
    }

    #[test]
    fn parse_npm_umask_roundtrips_octal_and_positive_decimal(bits in 0u32..=0o777) {
        prop_assert_eq!(parse_npm_umask(&format!("0o{bits:03o}")), Some(Umask::new(bits)));
        prop_assert_eq!(parse_npm_umask(&format!("0{bits:03o}")), Some(Umask::new(bits)));
        if bits > 0 {
            prop_assert_eq!(parse_npm_umask(&bits.to_string()), Some(Umask::new(bits)));
        }
    }
}
