//! Persistent command history recorded from terminal submissions.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use xcord_cordis::{Context, Plugin, PluginMeta, Result};
use xcord_plugin_api::{
    services, Command, CommandHistory, CommandHistoryEntry, CommandHistoryService, Commands, I18n,
    Runtime, RuntimeHandle, Sessions, Ui, UiCommand,
};

struct HistoryInner {
    entries: Vec<CommandHistoryEntry>,
    next_id: u64,
}

struct HistoryState {
    inner: Arc<Mutex<HistoryInner>>,
    path: PathBuf,
    runtime: RuntimeHandle,
    sessions: Sessions,
}

impl HistoryState {
    fn persist(&self) {
        let entries = match self.inner.lock() {
            Ok(inner) => inner.entries.clone(),
            Err(_) => return,
        };
        let Ok(data) = serde_json::to_vec_pretty(&entries) else {
            return;
        };
        let path = self.path.clone();
        self.runtime.spawn(async move {
            if let Err(error) = tokio::fs::write(&path, data).await {
                log::warn!("could not persist command history: {error}");
            }
        });
    }
}

impl CommandHistoryService for HistoryState {
    fn snapshot(&self) -> Vec<CommandHistoryEntry> {
        let Ok(inner) = self.inner.lock() else {
            return Vec::new();
        };
        let mut entries = inner.entries.clone();
        entries.sort_by(|a, b| {
            b.pinned
                .cmp(&a.pinned)
                .then_with(|| b.last_used.cmp(&a.last_used))
                .then_with(|| b.id.cmp(&a.id))
        });
        entries
    }

    fn record(&self, command: &str, profile_id: &str, profile_name: &str) {
        let command = command.trim();
        if command.is_empty() {
            return;
        }
        let now = chrono::Utc::now().timestamp_millis();
        let limit = self
            .sessions
            .settings()
            .command_history_limit
            .max(1)
            .min(100_000);
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        if let Some(entry) = inner
            .entries
            .iter_mut()
            .find(|entry| entry.command == command && entry.profile_id == profile_id)
        {
            entry.uses = entry.uses.saturating_add(1);
            entry.last_used = now;
            if !profile_name.is_empty() {
                entry.profile_name = profile_name.to_string();
            }
        } else {
            let id = inner.next_id;
            inner.next_id = id.saturating_add(1);
            inner.entries.push(CommandHistoryEntry {
                id,
                command: command.to_string(),
                profile_id: profile_id.to_string(),
                profile_name: profile_name.to_string(),
                uses: 1,
                last_used: now,
                pinned: false,
            });
        }
        enforce_limit(&mut inner.entries, profile_id, limit);
        drop(inner);
        self.persist();
    }

    fn remove(&self, id: u64) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.entries.retain(|entry| entry.id != id);
        }
        self.persist();
    }

    fn toggle_pin(&self, id: u64) {
        if let Ok(mut inner) = self.inner.lock() {
            if let Some(entry) = inner.entries.iter_mut().find(|entry| entry.id == id) {
                entry.pinned = !entry.pinned;
            }
        }
        self.persist();
    }

    fn clear(&self) {
        if let Ok(mut inner) = self.inner.lock() {
            // Pinned commands are explicitly protected from bulk removal.
            inner.entries.retain(|entry| entry.pinned);
        }
        self.persist();
    }
}

fn enforce_limit(entries: &mut Vec<CommandHistoryEntry>, profile_id: &str, limit: usize) {
    let mut count = entries
        .iter()
        .filter(|entry| entry.profile_id == profile_id)
        .count();
    while count > limit {
        let victim = entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.profile_id == profile_id && !entry.pinned)
            .min_by_key(|(_, entry)| entry.last_used)
            .map(|(index, _)| index);
        let Some(index) = victim else {
            break;
        };
        entries.remove(index);
        count -= 1;
    }
}

#[derive(Clone)]
pub struct CommandHistoryPlugin;

impl Plugin for CommandHistoryPlugin {
    fn meta(&self) -> PluginMeta {
        PluginMeta::new("command-history", "Command History")
            .description("Persistent per-session command lines with search, pins and LRU limits")
            .author("xcord")
            .capabilities(&["history", "commands", "ui"])
    }

    fn inject(&self) -> &'static [&'static str] {
        &[
            services::RUNTIME,
            services::SESSIONS,
            services::COMMANDS,
            services::I18N,
            services::UI_HOST,
        ]
    }

    fn apply(&self, ctx: Context, _config: serde_json::Value) -> Result<()> {
        let runtime = (*ctx.require::<Runtime>(services::RUNTIME)?).handle();
        let sessions = (*ctx.require::<Sessions>(services::SESSIONS)?).clone();
        let path = xcord_store::config_dir().join("command-history.json");
        let entries = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<Vec<CommandHistoryEntry>>(&text).ok())
            .unwrap_or_default();
        let next_id = entries
            .iter()
            .map(|entry| entry.id)
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        let state = Arc::new(HistoryState {
            inner: Arc::new(Mutex::new(HistoryInner { entries, next_id })),
            path,
            runtime,
            sessions,
        });
        ctx.provide(
            services::COMMAND_HISTORY,
            CommandHistory(state as Arc<dyn CommandHistoryService>),
        )?;

        let commands = (*ctx.require::<Commands>(services::COMMANDS)?).clone();
        let ui = (*ctx.require::<Ui>(services::UI_HOST)?).clone();
        let i18n = (*ctx.require::<I18n>(services::I18N)?).clone();
        let label = i18n.t("app", "Command history");
        let handle = commands.register(Command::new(
            "history.toggle",
            label,
            "History",
            move |_| ui.send(UiCommand::ToggleCommandHistory),
        ));
        ctx.effect("unregister command history command", move || {
            commands.unregister(handle);
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: u64, profile: &str, last_used: i64, pinned: bool) -> CommandHistoryEntry {
        CommandHistoryEntry {
            id,
            command: format!("cmd-{id}"),
            profile_id: profile.to_string(),
            profile_name: profile.to_string(),
            uses: 1,
            last_used,
            pinned,
        }
    }

    #[test]
    fn lru_keeps_pinned_entries_and_evicts_oldest() {
        let mut entries = vec![
            entry(1, "p", 10, false),
            entry(2, "p", 20, true),
            entry(3, "p", 5, false),
            entry(4, "p", 30, false),
            entry(5, "other", 1, false),
        ];
        enforce_limit(&mut entries, "p", 2);
        let ids = entries.iter().map(|entry| entry.id).collect::<Vec<_>>();
        assert!(ids.contains(&2), "pinned entry must be retained");
        assert!(
            ids.contains(&4),
            "most recently used entry must be retained"
        );
        assert!(!ids.contains(&1));
        assert!(!ids.contains(&3));
        assert!(ids.contains(&5), "other profiles have their own limit");
    }
}
