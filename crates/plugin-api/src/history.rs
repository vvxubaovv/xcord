//! Command history contributed by the shell's terminal input.

use std::ops::Deref;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

/// One submitted command line.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CommandHistoryEntry {
    pub id: u64,
    pub command: String,
    pub profile_id: String,
    pub profile_name: String,
    #[serde(default)]
    pub uses: u64,
    /// Unix timestamp in milliseconds.
    #[serde(default)]
    pub last_used: i64,
    #[serde(default)]
    pub pinned: bool,
}

pub trait CommandHistoryService {
    fn snapshot(&self) -> Vec<CommandHistoryEntry>;
    fn record(&self, command: &str, profile_id: &str, profile_name: &str);
    fn remove(&self, id: u64);
    fn toggle_pin(&self, id: u64);
    fn clear(&self);
}

/// Service wrapper fetched by the GPUI shell.
#[derive(Clone)]
pub struct CommandHistory(pub Arc<dyn CommandHistoryService>);

impl Deref for CommandHistory {
    type Target = dyn CommandHistoryService;
    fn deref(&self) -> &Self::Target {
        &*self.0
    }
}
