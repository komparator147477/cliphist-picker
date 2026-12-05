//! Commands an agent (e.g. Claude Code) hands over for the user to run:
//! `cliphist-picker push` stores them, the picker's Agent tab lists them.
//!
//! They live in `$XDG_STATE_HOME/cliphist-picker/agent.jsonl`, one JSON object
//! per line, oldest first. Every change rewrites the file under a lock on
//! `agent.lock` and replaces it with a rename, so readers need no lock.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

/// Entries older than this are dropped on the next push.
const MAX_AGE_SECS: u64 = 7 * 24 * 3600;
const MAX_ENTRIES: usize = 100;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentEntry {
    /// Unique and increasing: the push time in nanoseconds, bumped on collision.
    pub id: u64,
    /// Push time, unix seconds.
    pub ts: u64,
    pub cmd: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub cwd: String,
    #[serde(default)]
    pub copied: bool,
}

impl AgentEntry {
    /// Single-line text for the list row.
    pub fn label(&self) -> String {
        let mut lines = self.cmd.lines();
        let first = lines.next().unwrap_or_default();
        if lines.next().is_some() {
            format!("{first} …")
        } else {
            first.to_string()
        }
    }

    /// What the search matches against.
    pub fn search_text(&self) -> String {
        format!("{} {}", self.cmd, self.note)
    }
}

fn state_dir() -> PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(std::env::temp_dir)
        .join("cliphist-picker")
}

pub fn store_path() -> PathBuf {
    state_dir().join("agent.jsonl")
}

/// Entries newest first; malformed lines are skipped.
pub fn parse(text: &str) -> Vec<AgentEntry> {
    let mut entries: Vec<AgentEntry> = text
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    entries.sort_by_key(|e| std::cmp::Reverse(e.id));
    entries
}

/// The file contents for `entries` (newest first): oldest first, one per line.
pub fn serialize(entries: &[AgentEntry]) -> String {
    let mut out = String::new();
    for e in entries.iter().rev() {
        out.push_str(&serde_json::to_string(e).expect("serializing an entry"));
        out.push('\n');
    }
    out
}

/// Drop entries older than MAX_AGE_SECS and keep the newest MAX_ENTRIES.
pub fn prune(entries: &mut Vec<AgentEntry>, now: u64) {
    entries.retain(|e| e.ts.saturating_add(MAX_AGE_SECS) >= now);
    entries.truncate(MAX_ENTRIES);
}

/// All entries, newest first. A missing file is an empty list.
pub fn load() -> Result<Vec<AgentEntry>> {
    match fs::read_to_string(store_path()) {
        Ok(text) => Ok(parse(&text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e).context("reading the agent store"),
    }
}

/// Read, change and rewrite the store while holding its lock.
fn update<T>(change: impl FnOnce(&mut Vec<AgentEntry>) -> T) -> Result<T> {
    let dir = state_dir();
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .with_context(|| format!("creating {}", dir.display()))?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("agent.lock"))
        .context("opening the agent store lock")?;
    lock.lock().context("locking the agent store")?;
    let mut entries = load()?;
    let out = change(&mut entries);
    let tmp = dir.join("agent.jsonl.tmp");
    fs::write(&tmp, serialize(&entries)).context("writing the agent store")?;
    fs::rename(&tmp, store_path()).context("replacing the agent store")?;
    Ok(out)
}

fn now() -> std::time::Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

/// Add a command and prune old ones. Returns the new entry.
pub fn push(cmd: &str, note: &str, cwd: &str) -> Result<AgentEntry> {
    let now = now();
    update(|entries| {
        let newest = entries.first().map_or(0, |e| e.id);
        let entry = AgentEntry {
            id: (now.as_nanos() as u64).max(newest + 1),
            ts: now.as_secs(),
            cmd: cmd.to_string(),
            note: note.to_string(),
            cwd: cwd.to_string(),
            copied: false,
        };
        entries.insert(0, entry.clone());
        prune(entries, now.as_secs());
        entry
    })
}

pub fn mark_copied(id: u64) -> Result<()> {
    update(|entries| {
        for e in entries.iter_mut().filter(|e| e.id == id) {
            e.copied = true;
        }
    })
}

/// "just now", "5 min ago", "3 h ago", "2 d ago".
pub fn age(now: u64, ts: u64) -> String {
    let secs = now.saturating_sub(ts);
    match secs {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", secs / 60),
        3600..86400 => format!("{} h ago", secs / 3600),
        _ => format!("{} d ago", secs / 86400),
    }
}

pub fn now_secs() -> u64 {
    now().as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: u64, ts: u64, cmd: &str) -> AgentEntry {
        AgentEntry {
            id,
            ts,
            cmd: cmd.into(),
            note: String::new(),
            cwd: String::new(),
            copied: false,
        }
    }

    #[test]
    fn round_trip_keeps_newest_first() {
        let entries = vec![
            entry(3, 30, "c"),
            entry(2, 20, "b\nmore"),
            entry(1, 10, "a"),
        ];
        let text = serialize(&entries);
        assert!(text.lines().next().unwrap().contains("\"id\":1"));
        assert_eq!(parse(&text), entries);
    }

    #[test]
    fn parse_skips_bad_lines_and_fills_defaults() {
        let entries = parse("garbage\n{\"id\":5,\"ts\":1,\"cmd\":\"ls\"}\n\n{\"id\":\"x\"}\n");
        assert_eq!(entries, vec![entry(5, 1, "ls")]);
    }

    #[test]
    fn prune_drops_old_and_extra() {
        let now = 10 * 86400;
        let mut entries: Vec<AgentEntry> = (0..150)
            .rev()
            .map(|i| entry(i, now - 1000 + i, "x"))
            .collect();
        entries.push(entry(0, now - 8 * 86400, "old"));
        prune(&mut entries, now);
        assert_eq!(entries.len(), MAX_ENTRIES);
        assert_eq!(entries[0].id, 149);
        assert!(entries.iter().all(|e| e.cmd != "old"));
    }

    #[test]
    fn label_is_first_line() {
        assert_eq!(entry(1, 0, "sudo ls").label(), "sudo ls");
        assert_eq!(entry(1, 0, "cd /x\nmake").label(), "cd /x …");
        assert_eq!(entry(1, 0, "").label(), "");
    }

    #[test]
    fn age_buckets() {
        assert_eq!(age(100, 100), "just now");
        assert_eq!(age(100, 200), "just now");
        assert_eq!(age(400, 100), "5 min ago");
        assert_eq!(age(3 * 3600 + 5, 0), "3 h ago");
        assert_eq!(age(2 * 86400, 0), "2 d ago");
    }
}
