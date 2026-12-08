//! Undo/redo history: entries of text splices with cursor state, typing bursts coalesced.

use std::time::{Duration, Instant};

use crate::types::CursorPos;

/// Bursts of the same kind of typing within this idle window merge into one undo step.
pub(crate) const COALESCE_IDLE: Duration = Duration::from_millis(1000);

/// Oldest entries drop past this many undo steps.
pub(crate) const LIMIT: usize = 1000;

/// One replaced char range: `removed` was at `start`, `inserted` took its place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Splice {
    pub start: CursorPos,
    pub removed: String,
    pub inserted: String,
}

/// What produced an entry; only `Insert` and `Delete` bursts coalesce.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EditKind {
    Insert,
    Delete,
    Other,
}

/// The selection/cursor state around an edit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CaretState {
    pub cursor: CursorPos,
    pub anchor: Option<CursorPos>,
}

#[derive(Debug, Clone)]
pub(crate) struct Entry {
    pub splices: Vec<Splice>,
    pub before: CaretState,
    pub after: CaretState,
    pub kind: EditKind,
    pub at: Instant,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct History {
    undo: Vec<Entry>,
    redo: Vec<Entry>,
    /// The last undo entry may still absorb a following edit of the same kind.
    open: bool,
}

impl History {
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Stop the current burst (cursor jump, newline, explicit break).
    pub fn seal(&mut self) {
        self.open = false;
    }

    pub fn record(&mut self, entry: Entry) {
        if entry.splices.is_empty() {
            return;
        }
        self.redo.clear();
        if self.open
            && entry.kind != EditKind::Other
            && let Some(last) = self.undo.last_mut()
            && last.kind == entry.kind
            && entry.at.saturating_duration_since(last.at) < COALESCE_IDLE
            && last.after.cursor == entry.before.cursor
        {
            last.splices.extend(entry.splices);
            last.after = entry.after;
            last.at = entry.at;
            return;
        }
        self.open = entry.kind != EditKind::Other;
        self.undo.push(entry);
        if self.undo.len() > LIMIT {
            self.undo.remove(0);
        }
    }

    pub fn pop_undo(&mut self) -> Option<Entry> {
        self.open = false;
        let e = self.undo.pop()?;
        Some(e)
    }

    pub fn push_redo(&mut self, e: Entry) {
        self.redo.push(e);
    }

    pub fn pop_redo(&mut self) -> Option<Entry> {
        self.open = false;
        self.redo.pop()
    }

    /// Re-push an entry that was redone, without clearing the redo stack.
    pub fn push_undo_keep_redo(&mut self, e: Entry) {
        self.undo.push(e);
    }
}
