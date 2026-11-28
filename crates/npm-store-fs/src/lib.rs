//! Platform Materialization backends for `npm-store`.

#[cfg(test)]
mod tests {
    #[test]
    fn crate_smoke_test() {
        assert_eq!(env!("CARGO_PKG_NAME"), "npm-store-fs");
    }
}
