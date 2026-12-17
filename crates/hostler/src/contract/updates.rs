//! The service's update check (spec §6.7).

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct UpdateStatus {
    /// Increases within a service run, including across snapshot reads and events.
    pub revision: u64,
    pub enabled: bool,
    pub current: String,
    pub latest: Option<String>,
    pub available: bool,
    pub checked_at_ms: Option<i64>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct UpdateCheckRequest {
    pub enabled: Option<bool>,
    #[serde(default)]
    pub now: bool,
}

#[cfg(test)]
pub(crate) fn sample() -> UpdateStatus {
    UpdateStatus {
        revision: 3,
        enabled: true,
        current: "0.0.8".into(),
        latest: Some("0.0.9".into()),
        available: true,
        checked_at_ms: Some(1_700_000_000_000),
        error: None,
    }
}
