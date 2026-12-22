use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// Maximum number of entries retained in the in-memory Steam log ring buffer.
pub const MAX_STEAM_LOG_ENTRIES: usize = 200;

/// Redacted diagnostic log entry emitted by `SteamService` and its backends.
///
/// Passwords, Steam Guard codes, refresh tokens, and access tokens must never
/// be included in `message`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SteamLogEntry {
    pub ts_epoch_ms: u64,
    pub level: String,
    pub scope: String,
    pub message: String,
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Thread-safe bounded ring buffer for redacted Steam login and protocol logs.
#[derive(Clone, Debug)]
pub struct SteamLogger {
    entries: Arc<Mutex<VecDeque<SteamLogEntry>>>,
    max_entries: usize,
}

impl Default for SteamLogger {
    fn default() -> Self {
        Self::new(MAX_STEAM_LOG_ENTRIES)
    }
}

impl SteamLogger {
    pub fn new(max_entries: usize) -> Self {
        Self {
            entries: Arc::new(Mutex::new(VecDeque::with_capacity(max_entries.min(256)))),
            max_entries: max_entries.max(1),
        }
    }

    pub fn record(&self, level: &str, scope: &str, message: impl Into<String>) {
        let entry = SteamLogEntry {
            ts_epoch_ms: now_epoch_ms(),
            level: level.to_owned(),
            scope: scope.to_owned(),
            message: message.into(),
        };
        if let Ok(mut guard) = self.entries.lock() {
            if guard.len() >= self.max_entries {
                guard.pop_front();
            }
            guard.push_back(entry);
        }
    }

    pub fn info(&self, scope: &str, message: impl Into<String>) {
        self.record("info", scope, message);
    }

    pub fn warn(&self, scope: &str, message: impl Into<String>) {
        self.record("warn", scope, message);
    }

    pub fn error(&self, scope: &str, message: impl Into<String>) {
        self.record("error", scope, message);
    }

    pub fn debug(&self, scope: &str, message: impl Into<String>) {
        self.record("debug", scope, message);
    }

    pub fn entries(&self) -> Vec<SteamLogEntry> {
        self.entries
            .lock()
            .map(|guard| guard.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn clear(&self) {
        if let Ok(mut guard) = self.entries.lock() {
            guard.clear();
        }
    }
}
