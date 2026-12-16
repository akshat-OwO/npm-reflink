#[cfg(target_os = "macos")]
mod macos;
mod unix;
#[cfg(target_os = "macos")]
pub(super) use macos::verify_no_directory_acl;
pub(super) use unix::effective_uid;
#[cfg(not(target_os = "macos"))]
pub(super) use unix::verify_no_directory_acl;
