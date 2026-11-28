//! Platform Materialization backends for `npm-reflink`.

#[cfg(test)]
mod tests {
    #[test]
    fn crate_smoke_test() {
        assert_eq!(env!("CARGO_PKG_NAME"), "npm-reflink-fs");
    }
}
