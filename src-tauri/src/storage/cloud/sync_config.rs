//! Cloud sync configuration values.

/// Sync configuration used for cloud transport operations.
#[derive(Debug, Clone)]
pub struct SyncConfig {
    /// Maximum parallel operations.
    pub max_concurrent: u32,
}

impl Default for SyncConfig {
    fn default() -> Self {
        Self { max_concurrent: 4 }
    }
}
