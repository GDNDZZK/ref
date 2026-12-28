//! All product entry points use the same owner-slot reader as the offline tool.
//! Keep the returned shared run lock alive until process exit. A portable copy
//! has no lock; failure to establish its scope is an error, not `None`.
pub use ref_win_install::{RunGuard, enter_product};

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::enter_product;

    #[test]
    fn updater_copy_is_not_a_portable_product() {
        assert!(enter_product(Path::new(r"C:\ref\.REF-SETUP\work\abc\updater.exe")).is_err());
    }
}
