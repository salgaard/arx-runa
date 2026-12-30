use serde::Deserialize;

/// Payload of the `cloud-pause` event: how a cloud holds the app back.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudPause {
    /// Belongs to one connection. Several storages can have the same name.
    pub id: u32,
    /// What the user calls the storage.
    pub storage: String,
    pub state: CloudPauseState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    tag = "kind"
)]
pub enum CloudPauseState {
    /// The cloud has asked the app to wait.
    Waiting { seconds_left: u32 },
    /// The pause is over, but the app is still slow.
    Slowed,
    /// Everything is as usual.
    Over,
}
