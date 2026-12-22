pub mod config;
pub mod edit;
pub mod extract;
pub mod i18n;
pub mod index;
pub mod model;
pub mod paths;
pub mod query;
pub mod store;
pub mod thumb;

/// Version of the deepdive workspace, taken from `Cargo.toml`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::VERSION;

    #[test]
    fn version_is_workspace_version() {
        assert_eq!(VERSION, "0.1.0-rc.12");
    }
}
