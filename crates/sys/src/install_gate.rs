//! All product entry points use the same owner-slot reader as the offline tool.
//! Keep the returned shared run lock alive until process exit. A portable copy
//! has no lock; failure to establish its scope is an error, not `None`.
use std::io;
use std::path::Path;

pub use ref_win_install::RunGuard;

pub fn enter_product(exe: &Path) -> io::Result<Option<RunGuard>> {
    if exe.ancestors().any(|dir| {
        dir.file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case(std::ffi::OsStr::new(".ref-setup")))
    }) {
        return Err(io::Error::other("Cannot start a product from .ref-setup"));
    }
    ref_win_install::enter_product(exe)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn updater_copy_is_not_a_portable_product() {
        assert!(enter_product(Path::new(r"C:\ref\.REF-SETUP\work\abc\updater.exe")).is_err());
    }
}
