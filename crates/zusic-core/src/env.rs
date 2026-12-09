//! Environment and runtime dependency status models.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DependencyStatus {
    Ready,
    Missing,
    Installing,
    Warning,
    Failed,
}

impl DependencyStatus {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Ready => "Ready",
            Self::Missing => "Missing",
            Self::Installing => "Installing",
            Self::Warning => "Warning",
            Self::Failed => "Failed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DependencyItem {
    pub id: String,
    pub name: String,
    pub required: bool,
    pub installable: bool,
    pub status: DependencyStatus,
    pub version: Option<String>,
    pub path: Option<String>,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct EnvironmentReport {
    pub items: Vec<DependencyItem>,
    pub ffmpeg_path: Option<String>,
    pub ffmpeg_version: Option<String>,
    pub all_ready: bool,
    pub missing_installable_ids: Vec<String>,
}
