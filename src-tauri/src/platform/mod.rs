/// Platform-specific helpers shared across modules.
pub(crate) mod application_directories;
pub(crate) mod confirm_written;
pub(crate) mod files_in_use;
pub(crate) mod permissions;
pub(crate) mod program_of_the_app;
#[cfg(test)]
pub(crate) mod test_directory;
