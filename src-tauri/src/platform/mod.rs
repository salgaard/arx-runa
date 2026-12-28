/// Platform-specific helpers shared across modules.
pub(crate) mod application_directories;
pub(crate) mod confirm_written;
pub(crate) mod files_in_use;
pub(crate) mod permissions;
#[cfg(test)]
pub(crate) mod test_directory;
