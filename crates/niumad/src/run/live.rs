//! The transcript of a task's runs: what the task page draws while the owner
//! watches, and what stays in `sessions/<task>.jsonl`.

use std::{
    collections::{HashMap, VecDeque},
    fs::{self, OpenOptions},
    io::{self, Write as _},
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, PoisonError},
};

use jiff::Timestamp;
use niuma_acp::{PlanStatus, Text, ToolKind, Update};
use niuma_core::model::{LiveBlock, LiveEntry, PlanItem, PlanState, ToolStatus};

use crate::home::write_atomic;

/// How many entries a snapshot holds, and memory keeps.
const SHOWN: usize = 200;
/// The most a task's file holds; a compaction leaves half of it.
const FILE_LIMIT: u64 = 5 * 1024 * 1024;
const OUTPUT_LIMIT: usize = 8 * 1024;
const TEXT_LIMIT: usize = 64 * 1024;

pub(crate) struct Transcript {
    path: PathBuf,
    state: Mutex<State>,
}

struct State {
    entries: VecDeque<Slot>,
    /// The next frame is the whole of `entries`.
    reset: bool,
    /// Bytes in the file.
    size: u64,
}

struct Slot {
    entry: LiveEntry,
    unsent: bool,
    unsaved: bool,
}

impl Slot {
    /// A tool that still runs is written once it ends.
    fn settled(&self) -> bool {
        !matches!(
            self.entry.block,
            LiveBlock::Tool {
                status: ToolStatus::Pending | ToolStatus::Running,
                ..
            }
        )
    }
}

impl Transcript {
    /// Goes on with what earlier runs left in `path`.
    pub fn open(path: PathBuf) -> Self {
        let entries = tail(&path)
            .into_iter()
            .map(|entry| Slot {
                entry,
                unsent: false,
                unsaved: false,
            })
            .collect();
        let size = fs::metadata(&path).map_or(0, |found| found.len());
        Self {
            path,
            state: Mutex::new(State {
                entries,
                reset: false,
                size,
            }),
        }
    }

    pub fn put(&self, id: String, block: LiveBlock, now: Timestamp) {
        self.edit(id, now, |old| match old {
            Some(old) => {
                *old = block;
                None
            }
            None => Some(block),
        });
    }

    /// Merges what a runtime reported into the entry it is about. Ids start
    /// with `prefix`, which keeps those of one turn apart from the others'.
    pub fn update(&self, prefix: &str, update: &Update, now: Timestamp) {
        match update {
            Update::Message { id, text } => {
                self.edit(format!("{prefix}m{id}"), now, |old| match old {
                    Some(LiveBlock::Message { text: old }) => {
                        apply(old, text);
                        None
                    }
                    Some(_) => None,
                    None => Some(LiveBlock::Message { text: whole(text) }),
                });
            }
            Update::Thought { id, text } => {
                self.edit(format!("{prefix}t{id}"), now, |old| match old {
                    Some(LiveBlock::Thought { text: old }) => {
                        apply(old, text);
                        None
                    }
                    Some(_) => None,
                    None => Some(LiveBlock::Thought { text: whole(text) }),
                });
            }
            Update::Tool {
                id,
                title,
                kind,
                status,
                output,
                locations,
                ..
            } => self.put(
                format!("{prefix}c{id}"),
                LiveBlock::Tool {
                    title: title.clone(),
                    kind: kind_name(*kind).to_owned(),
                    status: tool_status(*status),
                    output: shortened(output),
                    locations: locations
                        .iter()
                        .map(|location| match location.line {
                            Some(line) => format!("{}:{line}", location.path.display()),
                            None => location.path.display().to_string(),
                        })
                        .collect(),
                },
                now,
            ),
            Update::Plan(items) => self.put(
                format!("{prefix}plan"),
                LiveBlock::Plan { items: plan(items) },
                now,
            ),
            Update::Notice(text) => {
                let id = format!("{prefix}n{:x}", rand::random::<u32>());
                self.put(id, LiveBlock::Notice { text: text.clone() }, now);
            }
            Update::Usage { .. } | Update::Options(_) | Update::Title(_) | Update::Other => {}
        }
    }

    /// The next frame is a snapshot.
    pub fn watch(&self) {
        self.lock().reset = true;
    }

    /// What a watcher has not been sent: whether it is the whole transcript,
    /// and the entries.
    pub fn changes(&self) -> Option<(bool, Vec<LiveEntry>)> {
        let mut state = self.lock();
        let reset = std::mem::take(&mut state.reset);
        let entries: Vec<LiveEntry> = state
            .entries
            .iter_mut()
            .filter_map(|slot| {
                let send = std::mem::take(&mut slot.unsent) || reset;
                send.then(|| slot.entry.clone())
            })
            .collect();
        (reset || !entries.is_empty()).then_some((reset, entries))
    }

    /// Every entry there is, as it is now.
    pub fn all(&self) -> Vec<LiveEntry> {
        let state = self.lock();
        let mut entries = read(&self.path);
        for Slot { entry, .. } in &state.entries {
            match entries.iter_mut().rev().find(|old| old.id == entry.id) {
                Some(old) => old.clone_from(entry),
                None => entries.push(entry.clone()),
            }
        }
        entries
    }

    /// Writes everything that is not in the file yet.
    pub fn save(&self) {
        let mut state = self.lock();
        self.write(&mut state, true);
    }

    /// Changes the entry `id` in place, or adds the block `change` returns for
    /// a new one.
    fn edit(
        &self,
        id: String,
        now: Timestamp,
        change: impl FnOnce(Option<&mut LiveBlock>) -> Option<LiveBlock>,
    ) {
        let mut state = self.lock();
        if let Some(slot) = state.entries.iter_mut().rev().find(|s| s.entry.id == id) {
            change(Some(&mut slot.entry.block));
            slot.unsent = true;
            slot.unsaved = true;
            return;
        }
        let Some(block) = change(None) else {
            return;
        };
        // A new entry: what came before is settled.
        self.write(&mut state, false);
        if state.entries.len() == SHOWN {
            if state.entries.front().is_some_and(|slot| slot.unsaved) {
                self.write(&mut state, true);
            }
            state.entries.pop_front();
        }
        state.entries.push_back(Slot {
            entry: LiveEntry { id, ts: now, block },
            unsent: true,
            unsaved: true,
        });
    }

    fn write(&self, state: &mut State, all: bool) {
        let mut lines = Vec::new();
        for slot in &mut state.entries {
            if slot.unsaved && (all || slot.settled()) {
                slot.unsaved = false;
                push_line(&mut lines, &slot.entry);
            }
        }
        if lines.is_empty() {
            return;
        }
        let appended = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .and_then(|mut file| file.write_all(&lines));
        match appended {
            Ok(()) => state.size += lines.len() as u64,
            Err(error) => tracing::warn!(path = %self.path.display(), %error, "cannot write"),
        }
        if state.size > FILE_LIMIT {
            match compact(&self.path) {
                Ok(size) => state.size = size,
                Err(error) => tracing::warn!(path = %self.path.display(), %error, "cannot cut"),
            }
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The last entries of a task's file, a later line replacing an earlier one.
pub(crate) fn tail(path: &Path) -> Vec<LiveEntry> {
    let mut entries = read(path);
    entries.drain(..entries.len().saturating_sub(SHOWN));
    entries
}

pub(crate) fn read(path: &Path) -> Vec<LiveEntry> {
    let text = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "cannot read");
            return Vec::new();
        }
    };
    let mut entries: Vec<LiveEntry> = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::new();
    for line in text.split(|byte| *byte == b'\n') {
        // A line cut by a crash is left out.
        let Ok(entry) = serde_json::from_slice::<LiveEntry>(line) else {
            continue;
        };
        match at.get(&entry.id) {
            Some(&index) => entries[index] = entry,
            None => {
                at.insert(entry.id.clone(), entries.len());
                entries.push(entry);
            }
        }
    }
    entries
}

fn push_line(lines: &mut Vec<u8>, entry: &LiveEntry) {
    if serde_json::to_writer(&mut *lines, entry).is_ok() {
        lines.push(b'\n');
    }
}

/// Keeps the newest entries in half the limit; returns the new size.
fn compact(path: &Path) -> io::Result<u64> {
    let entries = read(path);
    let mut kept = Vec::new();
    let mut size = 0;
    for entry in entries.iter().rev() {
        let mut line = Vec::new();
        push_line(&mut line, entry);
        size += line.len() as u64;
        if size > FILE_LIMIT / 2 {
            break;
        }
        kept.push(line);
    }
    kept.reverse();
    let bytes = kept.concat();
    write_atomic(path, &bytes)?;
    Ok(bytes.len() as u64)
}

/// Applies a change of a message's text, keeping at most its end.
pub(crate) fn apply(target: &mut String, text: &Text) {
    match text {
        Text::Delta(more) => target.push_str(more),
        Text::Replace(all) => all.clone_into(target),
    }
    if target.len() > TEXT_LIMIT {
        let cut = target.ceil_char_boundary(target.len() - TEXT_LIMIT);
        target.drain(..cut);
    }
}

fn whole(text: &Text) -> String {
    let mut whole = String::new();
    apply(&mut whole, text);
    whole
}

/// The end of a tool's output, which is where it says how it went.
fn shortened(output: &str) -> String {
    if output.len() <= OUTPUT_LIMIT {
        return output.to_owned();
    }
    let cut = output.ceil_char_boundary(output.len() - OUTPUT_LIMIT);
    format!("…{}", &output[cut..])
}

pub(crate) fn plan(items: &[niuma_acp::PlanItem]) -> Vec<PlanItem> {
    items
        .iter()
        .map(|item| PlanItem {
            text: item.content.clone(),
            state: match item.status {
                PlanStatus::Pending => PlanState::Todo,
                PlanStatus::InProgress => PlanState::Active,
                PlanStatus::Completed | PlanStatus::Cancelled => PlanState::Done,
            },
        })
        .collect()
}

const fn kind_name(kind: ToolKind) -> &'static str {
    match kind {
        ToolKind::Read => "read",
        ToolKind::Edit => "edit",
        ToolKind::Delete => "delete",
        ToolKind::Move => "move",
        ToolKind::Search => "search",
        ToolKind::Execute => "execute",
        ToolKind::Think => "think",
        ToolKind::Fetch => "fetch",
        ToolKind::SwitchMode => "switch_mode",
        ToolKind::Other => "other",
    }
}

const fn tool_status(status: niuma_acp::ToolStatus) -> ToolStatus {
    match status {
        niuma_acp::ToolStatus::Pending => ToolStatus::Pending,
        niuma_acp::ToolStatus::Running => ToolStatus::Running,
        niuma_acp::ToolStatus::Done => ToolStatus::Done,
        niuma_acp::ToolStatus::Failed => ToolStatus::Failed,
        niuma_acp::ToolStatus::Cancelled => ToolStatus::Cancelled,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Temp(PathBuf);

    impl Temp {
        fn new() -> Self {
            Self(std::env::temp_dir().join(format!("niumad-live-{:016x}", rand::random::<u64>())))
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            // A leftover temporary file fails no test.
            let _ = fs::remove_file(&self.0);
        }
    }

    fn message(id: &str, delta: &str) -> Update {
        Update::Message {
            id: id.to_owned(),
            text: Text::Delta(delta.to_owned()),
        }
    }

    fn tool(status: niuma_acp::ToolStatus, output: &str) -> Update {
        Update::Tool {
            id: "1".to_owned(),
            title: "cargo test".to_owned(),
            kind: ToolKind::Execute,
            status,
            output: output.to_owned(),
            locations: Vec::new(),
            raw_input: None,
        }
    }

    #[test]
    fn deltas_and_tool_patches_merge_into_one_entry_each() {
        let file = Temp::new();
        let now = Timestamp::UNIX_EPOCH;
        let live = Transcript::open(file.0.clone());
        live.watch();
        live.update("a-", &message("1", "Hel"), now);
        assert_eq!(
            live.changes().map(|(reset, e)| (reset, e.len())),
            Some((true, 1))
        );
        live.update("a-", &message("1", "lo"), now);
        live.update("a-", &tool(niuma_acp::ToolStatus::Running, ""), now);
        let (reset, changed) = live.changes().unwrap();
        assert!(!reset);
        assert_eq!(changed.len(), 2);
        assert_eq!(
            changed[0].block,
            LiveBlock::Message {
                text: "Hello".to_owned()
            }
        );
        live.update("a-", &tool(niuma_acp::ToolStatus::Done, "ok"), now);
        let (_, changed) = live.changes().unwrap();
        assert_eq!(changed.len(), 1);
        assert_eq!(live.changes(), None);
        live.save();
        let kept = Transcript::open(file.0.clone());
        kept.watch();
        let (_, entries) = kept.changes().unwrap();
        assert_eq!(entries.len(), 2);
        assert!(matches!(
            &entries[1].block,
            LiveBlock::Tool {
                status: ToolStatus::Done,
                output,
                ..
            } if output == "ok"
        ));
    }

    #[test]
    fn the_file_stays_under_its_limit_and_keeps_the_newest() {
        let file = Temp::new();
        let live = Transcript::open(file.0.clone());
        let big = "x".repeat(OUTPUT_LIMIT);
        for n in 0..800 {
            let block = LiveBlock::Notice { text: big.clone() };
            live.put(format!("n{n}"), block, Timestamp::UNIX_EPOCH);
        }
        live.save();
        assert!(fs::metadata(&file.0).unwrap().len() <= FILE_LIMIT);
        assert_eq!(tail(&file.0).last().unwrap().id, "n799");
    }
}
