//! Core Package Store, lockfile model, and Script Policy primitives.

pub mod lockfile;
pub mod script_policy;
pub mod store;

#[cfg(test)]
mod tests {
    #[test]
    fn crate_smoke_test() {
        assert_eq!(env!("CARGO_PKG_NAME"), "npm-reflink-core");
    }
}
