// SPDX-License-Identifier: GPL-3.0-or-later

//! Playlists with git-style history (lazygit metaphor, see
//! `ishell-android`'s `docs/design.md` section 6.3 and `docs/core.md`
//! section 4): one global **worktree** (the current queue), **playlists**
//! that are branches (a name plus a pointer into a commit history), and
//! **commits** that record ordered operations (`insert`/`remove`/`move`)
//! rather than just a final list snapshot.
//!
//! Every piece of logic lives behind the [`PlaylistStore`] trait so that a
//! future CRDT-backed implementation (Loro/p2panda/Automerge, decided in
//! 1.5 alongside sync -- see `docs/core.md` section 7) is purely a new
//! implementation of this same trait: nothing outside this module, and
//! nothing in `core-ffi` beyond the thin wrapper that mirrors these types,
//! needs to know which implementation is behind the handle it holds. The
//! implementation shipped now, [`SqlitePlaylistStore`], is deliberately
//! shaped to make that swap easy: every item has its own stable identity
//! (`item_id`, a ULID minted on insertion, independent of the recording it
//! points at) and every commit stores the *operations* that produced it,
//! not just the resulting list -- the same shape a CRDT log would need.
//! [`SqlitePlaylistStore`] additionally caches each commit's (and the
//! worktree's) resulting list for fast reads; the operations remain the
//! source of truth (see `tests::replaying_operations_reproduces_the_cache`).
//!
//! A playlist's commits form a single shared history DAG, not a tree per
//! playlist -- exactly like git, `playlist.head_commit_id` is just a named
//! pointer into that history, and nothing stops two playlists from sharing
//! an ancestor or even pointing at the very same commit (that's exactly
//! what [`create_playlist`](PlaylistStore::create_playlist) with
//! `from: PlaylistSource::Commit` does: it shares the origin's history
//! rather than copying it).
//!
//! A recording leaving the library (re-scan, source removed) never deletes
//! an item that references it -- see
//! `ishell-android`'s `docs/adr/0002-identity-vs-sources.md` and the
//! `recording_id` column doc in `migrations/0002_playlists.sql`. The item
//! keeps its snapshot (`title`/`artist`/`album`/`duration_ms`, taken at
//! insertion time) and is reported with `available: false` via
//! [`ItemRow::recording_id`] becoming `None`. If a matching recording
//! (re)appears in a later scan, [`relink_orphaned_items`] -- called by
//! [`crate::library::Library::finish_scan`] inside its own transaction --
//! fills `recording_id` back in across every table that carries one,
//! using the same conservative match the Library's own cross-source dedup
//! uses (title/effective-artist/album normalized and non-empty, duration
//! within 2 seconds), minus the fields an item's snapshot never captured
//! (`track_no`/`disc_no`/`mbid`) -- see that function's doc.
//!
//! **Dirty is a property of state, not of a log of actions.** The worktree
//! is dirty exactly when its materialized item list differs (by `item_id`
//! and order) from its base commit's materialized list -- see
//! [`is_dirty`]. Every `worktree_*` mutator still appends to the
//! `worktree_pending_op` table as it goes (an unnormalized, raw record of
//! what was actually called, in order), but that log is never consulted to
//! decide dirtiness or to decide what `commit()` persists -- only
//! [`relink_orphaned_items`] reads it (to relink items an in-progress
//! session already touched). `commit()` instead *diffs* the worktree's
//! current state against its base commit's state ([`compute_net_ops`]) to
//! get the **net** insert/remove/move operations, so e.g. inserting an
//! item and then removing it again nets to nothing, a move that ends up
//! back where it started nets to nothing, and `worktree_replace` with the
//! exact list already there changes nothing at all (it reuses the
//! existing items by `recording_id` rather than removing and reinserting
//! unconditionally) -- all three are simply not dirty, and `commit()`
//! reports [`PlaylistError::NoChanges`] for them, clearing the by-then
//! irrelevant pending-op log either way.
//!
//! `commit()` only ever advances the playlist that's checked out --
//! calling it while **detached** (`checked_out` is `None`, including the
//! very first worktree_state anyone ever builds, before any playlist
//! exists) is [`PlaylistError::DetachedWorktree`], not a silent no-op:
//! there would be no playlist to advance. Use
//! [`PlaylistStore::create_playlist`] with `PlaylistSource::Worktree`
//! instead, which both computes the same net commit and attaches the
//! worktree to the playlist it creates (or, if the net is empty, points
//! the new playlist at the existing base commit without creating a new
//! one at all).
//!
//! [`PlaylistStore::detach`] gets there on purpose, like `git checkout
//! --detach`: it only forgets which playlist is checked out. The items, the
//! base commit and any uncommitted change stay, so nothing is lost and a
//! later `create_playlist` from the worktree still shares the old
//! playlist's history.
//!
//! [`PlaylistStore::append_to_playlist`] is the one way to change a
//! playlist's history **without** going through the worktree: it builds a
//! commit straight on top of the playlist's head (pure inserts at the end)
//! and advances the head, leaving the worktree alone. That is only safe for
//! a playlist that is *not* checked out -- for the checked-out one, the
//! worktree's base would silently fall behind its playlist's head, so it is
//! refused with [`PlaylistError::PlaylistCheckedOut`] (use
//! `worktree_insert` + `commit` there instead).
//!
//! **Activity stats.** [`PlaylistStore::playlist_activity`] totals commits,
//! merges, created playlists and added/removed tracks over a
//! [`TimeRange`], for the app's "stats" mode (the listening side of it is in
//! [`crate::history`]). It reads only what was cached when each commit was
//! made, never a playlist's items, and it counts what *happened*: deleting a
//! playlist changes neither its commits nor the fact that it was created.
//! Two of those facts are only recorded since
//! `library/migrations/0004_playlist_activity.sql`: playlists deleted before
//! it are not counted as created, and merges can only exist after it (no
//! operation in this module makes one yet, so `merges` is 0 today).
//!
//! **Out of scope for this module** (left to 1.5/2.0, see `docs/core.md`):
//! merging between playlists/branches, remotes, and sync. `diff()` reports
//! differences for display; nothing here reconciles them.

mod short;

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex};

use rusqlite::{Connection, OptionalExtension, Row, Transaction};

use crate::history::TimeRange;
use crate::identity;
use crate::normalize;
use crate::now_unix_ms;
use crate::ulid;
use short::short_hash;

/// Errors from any [`PlaylistStore`] operation.
#[derive(Debug)]
pub enum PlaylistError {
    Database(String),
    /// The worktree has operations since its last commit/checkout, and the
    /// requested checkout did not opt into discarding them.
    DirtyWorktree,
    /// `commit()` was called with no playlist checked out -- there is no
    /// head to advance. Use `create_playlist(from: PlaylistSource::Worktree)`
    /// instead, which both commits the net changes and attaches the
    /// worktree to the playlist it creates.
    DetachedWorktree,
    /// `commit()` was called but the worktree's net change relative to its
    /// base commit is empty (see the module doc on net commits).
    NoChanges,
    /// An `item_id` (or `after_item_id` anchor) does not exist in the
    /// worktree.
    UnknownItem,
    UnknownPlaylist,
    UnknownCommit,
    /// A `recording_id` passed to a `worktree_*` mutator does not exist in
    /// the library.
    UnknownRecording,
    /// `create_playlist`/`rename_playlist` would collide with an existing
    /// playlist name.
    DuplicateName,
    /// `append_to_playlist` targeted the playlist that is checked out in the
    /// worktree. Appending behind the worktree's back would leave its base
    /// commit stale relative to the playlist's head; use `worktree_insert`
    /// followed by `commit` instead (see the module doc).
    PlaylistCheckedOut,
    /// `playlist_activity` got a [`TimeRange`] whose `from_ms` is after its
    /// `to_ms`.
    InvalidRange,
}

impl fmt::Display for PlaylistError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PlaylistError::Database(message) => write!(f, "playlist database error: {message}"),
            PlaylistError::DirtyWorktree => write!(
                f,
                "worktree has changes since its last commit; commit them or retry with force"
            ),
            PlaylistError::DetachedWorktree => write!(
                f,
                "no playlist is checked out; use create_playlist(from: PlaylistSource::Worktree) \
                 to commit these changes into a (new) playlist"
            ),
            PlaylistError::NoChanges => {
                write!(f, "nothing to commit: worktree matches its base commit")
            }
            PlaylistError::UnknownItem => write!(f, "no such item in the worktree"),
            PlaylistError::UnknownPlaylist => write!(f, "no such playlist"),
            PlaylistError::UnknownCommit => write!(f, "no such commit"),
            PlaylistError::UnknownRecording => write!(f, "no such recording in the library"),
            PlaylistError::DuplicateName => write!(f, "a playlist with that name already exists"),
            PlaylistError::PlaylistCheckedOut => write!(
                f,
                "playlist is checked out in the worktree; use worktree_insert and commit instead"
            ),
            PlaylistError::InvalidRange => write!(f, "time range starts after it ends"),
        }
    }
}

impl std::error::Error for PlaylistError {}

impl From<rusqlite::Error> for PlaylistError {
    fn from(error: rusqlite::Error) -> Self {
        PlaylistError::Database(error.to_string())
    }
}

type Result<T> = std::result::Result<T, PlaylistError>;

#[derive(Debug, Clone, PartialEq)]
pub struct PlaylistRow {
    pub id: String,
    pub name: String,
    pub track_count: u32,
    /// Short id of `head_commit_id` -- see [`short_hash`] for how it's
    /// derived and why it isn't a ULID prefix.
    pub head_short: String,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CommitRow {
    pub id: String,
    pub short: String,
    pub message: String,
    pub created_at: i64,
    pub added: u32,
    pub removed: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ItemRow {
    pub item_id: String,
    /// `None` when the recording this item pointed at has left the
    /// library -- the item itself is never deleted (see module doc);
    /// `title`/`artist`/`album`/`duration_ms` keep showing the snapshot
    /// taken when the item was inserted.
    pub recording_id: Option<String>,
    pub title: String,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub duration_ms: Option<i64>,
    /// What to ask [`crate::library::Library`] for the candidates of an
    /// unavailable item with. Items of the same track share it.
    pub identity_id: Option<String>,
    /// `recording_id.is_some()`, kept as its own field so callers (and the
    /// `core-ffi`/Kotlin side) don't need to re-derive it.
    pub available: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Worktree {
    pub checked_out: Option<PlaylistRow>,
    pub items: Vec<ItemRow>,
    pub dirty: bool,
}

/// What to create a new playlist from -- see
/// [`PlaylistStore::create_playlist`].
#[derive(Debug, Clone, PartialEq)]
pub enum PlaylistSource {
    /// Snapshot the current worktree. If the worktree has no pending
    /// changes relative to its base commit, the new playlist simply points
    /// at that existing commit (no new commit is created) -- same as
    /// `git branch new-name` from a clean tree. If it does, a new commit is
    /// created from those changes, parented on the worktree's base commit,
    /// and the worktree becomes checked out on the new playlist (its
    /// pending changes are consumed into that commit, not left dangling).
    Worktree,
    /// Point the new playlist directly at an existing commit, sharing its
    /// history -- no commit is copied, the same as `git branch new old`.
    Commit(String),
    /// Start a playlist with no items. Since every playlist needs a head
    /// commit, this mints a fresh empty **root** commit (no parent, no
    /// operations, no items) for it -- the same thing
    /// `PlaylistSource::Worktree` does from a never-committed empty
    /// worktree, like `git commit --allow-empty` as a repository's first
    /// commit. Each empty playlist gets its own root (they're unrelated
    /// histories, not branches of each other). The worktree is not touched
    /// and the new playlist is not checked out.
    Empty,
}

/// A point in playlist history to diff or load, used by
/// [`PlaylistStore::diff`].
#[derive(Debug, Clone, PartialEq)]
pub enum PlaylistRef {
    Worktree,
    Head(String),
    Commit(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffLineKind {
    Added,
    Removed,
    Moved,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub item: ItemRow,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Diff {
    pub lines: Vec<DiffLine>,
    pub unchanged: u32,
}

/// What happened to playlists in a range, for
/// [`PlaylistStore::playlist_activity`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaylistActivity {
    /// Every commit made in range, **merges included** (as `git log` counts
    /// them), so `merges` is a subset of this: never add the two.
    pub commits: u32,
    /// The commits in range that have two parents.
    pub merges: u32,
    /// Playlists created in range, including any deleted since.
    pub branches: u32,
    /// Sum of [`CommitRow::added`] over the same commits as `commits`.
    pub added: u32,
    /// Sum of [`CommitRow::removed`] over the same commits as `commits`.
    pub removed: u32,
}

/// The playlist domain's public contract -- see the module doc for why this
/// exists as a trait rather than inherent methods on
/// [`SqlitePlaylistStore`].
pub trait PlaylistStore {
    fn worktree(&self) -> Result<Worktree>;
    /// Clears the worktree and inserts `recording_ids` in order, as one
    /// batch of remove+insert operations.
    fn worktree_replace(&self, recording_ids: Vec<String>) -> Result<()>;
    /// Inserts `recording_ids` in order, right after `after_item_id` (or at
    /// the start, if `None`).
    fn worktree_insert(
        &self,
        after_item_id: Option<String>,
        recording_ids: Vec<String>,
    ) -> Result<()>;
    fn worktree_remove(&self, item_id: &str) -> Result<()>;
    /// Moves `item_id` to right after `after_item_id` (or to the start, if
    /// `None`).
    fn worktree_move(&self, item_id: &str, after_item_id: Option<String>) -> Result<()>;
    /// Commits the worktree's **net** change relative to its base commit
    /// (see the module doc) onto the checked-out playlist. An empty
    /// `message` gets a generated one (`"+added -removed"`). Errors with
    /// [`PlaylistError::DetachedWorktree`] if no playlist is checked out
    /// (use [`PlaylistStore::create_playlist`] with
    /// `PlaylistSource::Worktree` instead), or with
    /// [`PlaylistError::NoChanges`] if the worktree isn't dirty.
    fn commit(&self, message: &str) -> Result<CommitRow>;
    fn playlists(&self) -> Result<Vec<PlaylistRow>>;
    fn create_playlist(&self, name: &str, from: PlaylistSource) -> Result<PlaylistRow>;
    fn rename_playlist(&self, id: &str, name: &str) -> Result<()>;
    fn delete_playlist(&self, id: &str) -> Result<()>;
    /// Appends `recording_ids` (in the given order) to the end of
    /// `playlist_id` as one new commit parented on its current head, and
    /// advances the head to it -- without touching the worktree. The
    /// commit's operations are plain inserts, the first anchored after the
    /// head's last item (or at the start, if the playlist is empty) and each
    /// following one after the previous. Its message is the generated
    /// `"+N -0"`.
    ///
    /// Errors (all leave everything unchanged): [`PlaylistError::UnknownPlaylist`],
    /// [`PlaylistError::PlaylistCheckedOut`] if `playlist_id` is the
    /// worktree's checked-out playlist (see the module doc),
    /// [`PlaylistError::NoChanges`] if `recording_ids` is empty, and
    /// [`PlaylistError::UnknownRecording`] if any id is not in the library.
    fn append_to_playlist(
        &self,
        playlist_id: &str,
        recording_ids: Vec<String>,
    ) -> Result<CommitRow>;
    /// Loads `playlist_id`'s head commit into the worktree. Errors with
    /// [`PlaylistError::DirtyWorktree`] if the worktree has pending changes
    /// and `force` is false; `force` discards them.
    fn checkout(&self, playlist_id: &str, force: bool) -> Result<()>;
    /// Loads an arbitrary commit into the worktree without moving any
    /// playlist's head (detached, like `git checkout <commit>`). Errors
    /// with [`PlaylistError::DirtyWorktree`] if the worktree has pending
    /// changes -- there is no `force` override for this one; commit or
    /// discard first.
    fn checkout_commit(&self, commit_id: &str) -> Result<()>;
    /// Unlinks the worktree from the checked-out playlist, like `git
    /// checkout --detach`: items (and their `item_id`s), base commit and
    /// uncommitted changes all stay as they are, and the playlist itself is
    /// not touched. Since nothing is discarded, a dirty worktree is fine and
    /// there is no `force`. Does nothing if no playlist is checked out.
    ///
    /// Uncommitted changes can then only be committed to a new playlist
    /// ([`PlaylistStore::create_playlist`] with `PlaylistSource::Worktree`);
    /// checking the old one out again means discarding them.
    fn detach(&self) -> Result<()>;
    /// `playlist_id`'s commits, newest first.
    fn log(&self, playlist_id: &str) -> Result<Vec<CommitRow>>;
    /// Diffs two points in history. When `a` and `b` share an ancestor
    /// commit, items are matched by `item_id` (their stable identity);
    /// otherwise (e.g. two unrelated playlists) they're matched by
    /// `recording_id`, falling back to normalized
    /// title/artist/album when a side has no `recording_id` -- see the
    /// module doc.
    fn diff(&self, a: PlaylistRef, b: PlaylistRef) -> Result<Diff>;
    /// Totals over every playlist for `range`, the same half-open
    /// `[from_ms, to_ms)` in Unix ms UTC as the [`crate::history`] queries:
    /// for local days, the caller passes the local midnights converted to
    /// UTC. Errors with [`PlaylistError::InvalidRange`] if it is backwards.
    ///
    /// A commit counts once however many playlists share it, and still
    /// counts after its playlist is deleted. The empty root commit of
    /// [`PlaylistSource::Empty`] is a commit like any other (it is in
    /// [`PlaylistStore::log`]), adding and removing nothing; creating a
    /// playlist from an existing commit makes a branch but no commit. A
    /// moved track is neither added nor removed.
    fn playlist_activity(&self, range: TimeRange) -> Result<PlaylistActivity>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpKind {
    Insert,
    Remove,
    Move,
}

impl OpKind {
    fn as_db_str(self) -> &'static str {
        match self {
            OpKind::Insert => "insert",
            OpKind::Remove => "remove",
            OpKind::Move => "move",
        }
    }

    /// Only needed by `tests::replaying_operations_reproduces_the_cache`,
    /// which reads `playlist_operation.kind` back out raw to replay it --
    /// production code only ever writes `kind` via [`OpKind::as_db_str`],
    /// never reads it back.
    #[cfg(test)]
    fn from_db_str(value: &str) -> Self {
        match value {
            "insert" => OpKind::Insert,
            "move" => OpKind::Move,
            _ => OpKind::Remove,
        }
    }
}

/// One operation: either a raw, unnormalized action about to be appended to
/// `worktree_pending_op` (an audit trail each `worktree_*` mutator writes,
/// consulted only for [`relink_orphaned_items`] -- see the module doc), or
/// one of the normalized **net** operations [`compute_net_ops`] produces,
/// which is what actually gets persisted to `playlist_operation` on
/// commit. `recording_id`/`title`/`artist`/`album`/`duration_ms` are only
/// populated for `Insert`.
#[derive(Debug, Clone)]
struct PendingOp {
    kind: OpKind,
    item_id: String,
    after_item_id: Option<String>,
    recording_id: Option<String>,
    identity_id: Option<String>,
    title: Option<String>,
    artist: Option<String>,
    album: Option<String>,
    duration_ms: Option<i64>,
}

/// The SQLite-backed [`PlaylistStore`] for 1.0 -- see the module doc.
/// Shares its connection with a [`crate::library::Library`] (construct via
/// [`SqlitePlaylistStore::new`] passing [`crate::library::Library::shared_connection`]),
/// since items snapshot and reference that `Library`'s `recording` table.
pub struct SqlitePlaylistStore {
    conn: Arc<Mutex<Connection>>,
}

impl SqlitePlaylistStore {
    pub fn new(connection: Arc<Mutex<Connection>>) -> Self {
        Self { conn: connection }
    }
}

impl PlaylistStore for SqlitePlaylistStore {
    fn worktree(&self) -> Result<Worktree> {
        let conn = self.conn.lock().unwrap();
        let (checked_out_id, _base_commit_id): (Option<String>, Option<String>) = conn.query_row(
            "SELECT checked_out_playlist_id, base_commit_id FROM worktree WHERE id = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let dirty = is_dirty(&conn)?;
        let checked_out = match checked_out_id {
            Some(id) => Some(load_playlist_row(&conn, &id)?),
            None => None,
        };
        let items = load_worktree_items(&conn)?;
        Ok(Worktree {
            checked_out,
            items,
            dirty,
        })
    }

    fn worktree_replace(&self, recording_ids: Vec<String>) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;

        // Match the target list against what's already there (by
        // recording_id) so replacing the worktree with content it already
        // has reuses the existing items verbatim -- same item_ids, same
        // positions -- instead of removing and reinserting everything
        // under fresh item_ids, which would always show up as dirty even
        // when nothing actually changed (see the module doc).
        let current = load_worktree_items(&tx)?;
        let current_keys: Vec<String> = current.iter().map(replace_match_key).collect();
        let target_keys: Vec<String> = recording_ids.iter().map(|id| format!("rec:{id}")).collect();
        let matched = lcs_indices(
            &current_keys.iter().collect::<Vec<_>>(),
            &target_keys.iter().collect::<Vec<_>>(),
        );
        let target_to_current: HashMap<usize, usize> =
            matched.iter().map(|&(i, j)| (j, i)).collect();
        let matched_current_positions: HashSet<usize> = matched.iter().map(|&(i, _)| i).collect();

        for (i, item) in current.iter().enumerate() {
            if !matched_current_positions.contains(&i) {
                append_pending_op(&tx, &remove_op(&item.item_id))?;
            }
        }

        let mut new_items = Vec::with_capacity(recording_ids.len());
        let mut previous: Option<String> = None;
        for (j, recording_id) in recording_ids.iter().enumerate() {
            let item = if let Some(&i) = target_to_current.get(&j) {
                current[i].clone()
            } else {
                let (title, artist, album, duration_ms) =
                    fetch_recording_snapshot(&tx, recording_id)?;
                let identity_id = identity::identity_for(&tx, recording_id)?;
                let item_id = ulid::new_ulid();
                append_pending_op(
                    &tx,
                    &PendingOp {
                        kind: OpKind::Insert,
                        item_id: item_id.clone(),
                        after_item_id: previous.clone(),
                        recording_id: Some(recording_id.clone()),
                        identity_id: identity_id.clone(),
                        title: Some(title.clone()),
                        artist: artist.clone(),
                        album: album.clone(),
                        duration_ms,
                    },
                )?;
                ItemRow {
                    available: true,
                    item_id,
                    recording_id: Some(recording_id.clone()),
                    identity_id: identity_id.clone(),
                    title,
                    artist,
                    album,
                    duration_ms,
                }
            };
            previous = Some(item.item_id.clone());
            new_items.push(item);
        }

        rewrite_worktree_items(&tx, &new_items)?;

        tx.commit()?;
        Ok(())
    }

    fn worktree_insert(
        &self,
        after_item_id: Option<String>,
        recording_ids: Vec<String>,
    ) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;

        let mut items = load_worktree_items(&tx)?;
        let ops = insert_recordings(&tx, &mut items, after_item_id, &recording_ids)?;
        for op in &ops {
            append_pending_op(&tx, op)?;
        }
        rewrite_worktree_items(&tx, &items)?;

        tx.commit()?;
        Ok(())
    }

    fn worktree_remove(&self, item_id: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;

        let mut items = load_worktree_items(&tx)?;
        let pos = position_of(&items, item_id).ok_or(PlaylistError::UnknownItem)?;
        items.remove(pos);
        append_pending_op(&tx, &remove_op(item_id))?;
        rewrite_worktree_items(&tx, &items)?;

        tx.commit()?;
        Ok(())
    }

    fn worktree_move(&self, item_id: &str, after_item_id: Option<String>) -> Result<()> {
        if after_item_id.as_deref() == Some(item_id) {
            return Ok(());
        }

        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;

        let mut items = load_worktree_items(&tx)?;
        let src = position_of(&items, item_id).ok_or(PlaylistError::UnknownItem)?;
        let moved = items.remove(src);
        let idx = match &after_item_id {
            None => 0,
            Some(anchor) => position_of(&items, anchor).ok_or(PlaylistError::UnknownItem)? + 1,
        };
        items.insert(idx, moved);

        append_pending_op(
            &tx,
            &PendingOp {
                kind: OpKind::Move,
                item_id: item_id.to_string(),
                after_item_id,
                recording_id: None,
                identity_id: None,
                title: None,
                artist: None,
                album: None,
                duration_ms: None,
            },
        )?;
        rewrite_worktree_items(&tx, &items)?;

        tx.commit()?;
        Ok(())
    }

    fn commit(&self, message: &str) -> Result<CommitRow> {
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;
        let now = now_unix_ms();

        let checked_out: Option<String> = tx.query_row(
            "SELECT checked_out_playlist_id FROM worktree WHERE id = 1",
            [],
            |row| row.get(0),
        )?;
        let playlist_id = checked_out.ok_or(PlaylistError::DetachedWorktree)?;

        let (base, base_items) = base_state(&tx)?;
        let current = load_worktree_items(&tx)?;
        let net_ops = compute_net_ops(&base_items, &current);

        if net_ops.is_empty() {
            // Nothing survived normalization (e.g. an insert immediately
            // undone by a remove): clear the now-stale pending-op log and
            // report it as a no-op, same as a worktree that was never
            // touched -- see the module doc.
            tx.execute("DELETE FROM worktree_pending_op", [])?;
            tx.commit()?;
            return Err(PlaylistError::NoChanges);
        }

        let commit_row =
            create_commit_row(&tx, base.as_deref(), Some(message), &net_ops, &current, now)?;

        tx.execute("DELETE FROM worktree_pending_op", [])?;
        tx.execute(
            "UPDATE worktree SET base_commit_id = ?1 WHERE id = 1",
            [&commit_row.id],
        )?;
        tx.execute(
            "UPDATE playlist SET head_commit_id = ?1, updated_at = ?2 WHERE id = ?3",
            (&commit_row.id, now, &playlist_id),
        )?;

        tx.commit()?;
        Ok(commit_row)
    }

    fn playlists(&self) -> Result<Vec<PlaylistRow>> {
        let conn = self.conn.lock().unwrap();
        let rows: Vec<(String, String, String, i64)> = {
            let mut statement = conn.prepare(
                "SELECT id, name, head_commit_id, updated_at FROM playlist ORDER BY name",
            )?;
            statement
                .query_map([], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                })?
                .collect::<rusqlite::Result<_>>()?
        };

        rows.into_iter()
            .map(|(id, name, head_commit_id, updated_at)| {
                Ok(PlaylistRow {
                    track_count: track_count_for_commit(&conn, &head_commit_id)?,
                    head_short: short_hash(&head_commit_id),
                    id,
                    name,
                    updated_at,
                })
            })
            .collect()
    }

    fn create_playlist(&self, name: &str, from: PlaylistSource) -> Result<PlaylistRow> {
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;
        let now = now_unix_ms();

        if playlist_name_taken(&tx, name, None)? {
            return Err(PlaylistError::DuplicateName);
        }

        let head_commit_id = match &from {
            PlaylistSource::Worktree => {
                let (base, base_items) = base_state(&tx)?;
                let current = load_worktree_items(&tx)?;
                let net_ops = compute_net_ops(&base_items, &current);

                let head_commit_id = if net_ops.is_empty() {
                    match base {
                        Some(existing) => existing,
                        None => {
                            // No commit has ever been made: mint an empty
                            // root commit so the new playlist (and the
                            // worktree itself, from now on) has one to
                            // point at, exactly like `git commit
                            // --allow-empty` as the very first commit of a
                            // repository.
                            let commit = create_commit_row(&tx, None, None, &[], &current, now)?;
                            tx.execute(
                                "UPDATE worktree SET base_commit_id = ?1 WHERE id = 1",
                                [&commit.id],
                            )?;
                            commit.id
                        }
                    }
                } else {
                    let commit =
                        create_commit_row(&tx, base.as_deref(), None, &net_ops, &current, now)?;
                    tx.execute(
                        "UPDATE worktree SET base_commit_id = ?1 WHERE id = 1",
                        [&commit.id],
                    )?;
                    commit.id
                };
                tx.execute("DELETE FROM worktree_pending_op", [])?;
                head_commit_id
            }
            PlaylistSource::Commit(commit_id) => {
                let exists: Option<String> = tx
                    .query_row(
                        "SELECT id FROM playlist_commit WHERE id = ?1",
                        [commit_id],
                        |row| row.get(0),
                    )
                    .optional()?;
                exists.ok_or(PlaylistError::UnknownCommit)?
            }
            PlaylistSource::Empty => create_commit_row(&tx, None, None, &[], &[], now)?.id,
        };

        let playlist_id = ulid::new_ulid();
        tx.execute(
            "INSERT INTO playlist (id, name, head_commit_id, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?4)",
            (&playlist_id, name, &head_commit_id, now),
        )?;
        tx.execute(
            "INSERT INTO playlist_creation (playlist_id, created_at) VALUES (?1, ?2)",
            (&playlist_id, now),
        )?;

        if matches!(from, PlaylistSource::Worktree) {
            tx.execute(
                "UPDATE worktree SET checked_out_playlist_id = ?1 WHERE id = 1",
                [&playlist_id],
            )?;
        }

        let row = PlaylistRow {
            track_count: track_count_for_commit(&tx, &head_commit_id)?,
            head_short: short_hash(&head_commit_id),
            id: playlist_id,
            name: name.to_string(),
            updated_at: now,
        };
        tx.commit()?;
        Ok(row)
    }

    fn rename_playlist(&self, id: &str, name: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;

        let exists: Option<String> = tx
            .query_row("SELECT id FROM playlist WHERE id = ?1", [id], |row| {
                row.get(0)
            })
            .optional()?;
        exists.ok_or(PlaylistError::UnknownPlaylist)?;

        if playlist_name_taken(&tx, name, Some(id))? {
            return Err(PlaylistError::DuplicateName);
        }

        tx.execute(
            "UPDATE playlist SET name = ?1, updated_at = ?2 WHERE id = ?3",
            (name, now_unix_ms(), id),
        )?;
        tx.commit()?;
        Ok(())
    }

    fn delete_playlist(&self, id: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;
        let changed = tx.execute("DELETE FROM playlist WHERE id = ?1", [id])?;
        if changed == 0 {
            return Err(PlaylistError::UnknownPlaylist);
        }
        tx.commit()?;
        Ok(())
    }

    fn append_to_playlist(
        &self,
        playlist_id: &str,
        recording_ids: Vec<String>,
    ) -> Result<CommitRow> {
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;
        let now = now_unix_ms();

        let head_commit_id: Option<String> = tx
            .query_row(
                "SELECT head_commit_id FROM playlist WHERE id = ?1",
                [playlist_id],
                |row| row.get(0),
            )
            .optional()?;
        let head_commit_id = head_commit_id.ok_or(PlaylistError::UnknownPlaylist)?;

        let checked_out: Option<String> = tx.query_row(
            "SELECT checked_out_playlist_id FROM worktree WHERE id = 1",
            [],
            |row| row.get(0),
        )?;
        if checked_out.as_deref() == Some(playlist_id) {
            return Err(PlaylistError::PlaylistCheckedOut);
        }

        if recording_ids.is_empty() {
            return Err(PlaylistError::NoChanges);
        }

        // Pure appends are already net (nothing to cancel out), so the ops
        // insert_recordings produces are exactly what gets persisted -- the
        // same chain compute_net_ops would derive from head vs. result.
        let mut items = load_commit_items(&tx, &head_commit_id)?;
        let last_item_id = items.last().map(|item| item.item_id.clone());
        let ops = insert_recordings(&tx, &mut items, last_item_id, &recording_ids)?;

        let commit_row = create_commit_row(&tx, Some(&head_commit_id), None, &ops, &items, now)?;
        tx.execute(
            "UPDATE playlist SET head_commit_id = ?1, updated_at = ?2 WHERE id = ?3",
            (&commit_row.id, now, playlist_id),
        )?;

        tx.commit()?;
        Ok(commit_row)
    }

    fn checkout(&self, playlist_id: &str, force: bool) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;

        let head_commit_id: Option<String> = tx
            .query_row(
                "SELECT head_commit_id FROM playlist WHERE id = ?1",
                [playlist_id],
                |row| row.get(0),
            )
            .optional()?;
        let head_commit_id = head_commit_id.ok_or(PlaylistError::UnknownPlaylist)?;

        if is_dirty(&tx)? && !force {
            return Err(PlaylistError::DirtyWorktree);
        }

        tx.execute("DELETE FROM worktree_pending_op", [])?;
        let items = load_commit_items(&tx, &head_commit_id)?;
        rewrite_worktree_items(&tx, &items)?;
        tx.execute(
            "UPDATE worktree SET checked_out_playlist_id = ?1, base_commit_id = ?2 WHERE id = 1",
            (playlist_id, &head_commit_id),
        )?;

        tx.commit()?;
        Ok(())
    }

    fn checkout_commit(&self, commit_id: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;

        let exists: Option<String> = tx
            .query_row(
                "SELECT id FROM playlist_commit WHERE id = ?1",
                [commit_id],
                |row| row.get(0),
            )
            .optional()?;
        exists.ok_or(PlaylistError::UnknownCommit)?;

        if is_dirty(&tx)? {
            return Err(PlaylistError::DirtyWorktree);
        }

        let items = load_commit_items(&tx, commit_id)?;
        rewrite_worktree_items(&tx, &items)?;
        tx.execute(
            "UPDATE worktree SET checked_out_playlist_id = NULL, base_commit_id = ?1 WHERE id = 1",
            [commit_id],
        )?;

        tx.commit()?;
        Ok(())
    }

    fn detach(&self) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE worktree SET checked_out_playlist_id = NULL WHERE id = 1",
            [],
        )?;
        Ok(())
    }

    fn log(&self, playlist_id: &str) -> Result<Vec<CommitRow>> {
        let conn = self.conn.lock().unwrap();
        let head: Option<String> = conn
            .query_row(
                "SELECT head_commit_id FROM playlist WHERE id = ?1",
                [playlist_id],
                |row| row.get(0),
            )
            .optional()?;
        let mut current = head.ok_or(PlaylistError::UnknownPlaylist)?;
        let mut out = Vec::new();

        loop {
            let (message, created_at, added, removed, parent): (
                String,
                i64,
                u32,
                u32,
                Option<String>,
            ) = conn.query_row(
                "SELECT message, created_at, added, removed, parent_commit_id
                 FROM playlist_commit WHERE id = ?1",
                [&current],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )?;
            out.push(CommitRow {
                short: short_hash(&current),
                id: current.clone(),
                message,
                created_at,
                added,
                removed,
            });
            match parent {
                Some(parent) => current = parent,
                None => break,
            }
        }

        Ok(out)
    }

    fn diff(&self, a: PlaylistRef, b: PlaylistRef) -> Result<Diff> {
        let conn = self.conn.lock().unwrap();
        let (anchor_a, items_a) = resolve_ref(&conn, &a)?;
        let (anchor_b, items_b) = resolve_ref(&conn, &b)?;
        let same_history = is_same_history(&conn, anchor_a.as_deref(), anchor_b.as_deref())?;
        Ok(diff_items(items_a, items_b, same_history))
    }

    fn playlist_activity(&self, range: TimeRange) -> Result<PlaylistActivity> {
        let range = range.validate().map_err(|_| PlaylistError::InvalidRange)?;
        let conn = self.conn.lock().unwrap();
        // Two plain scans of small, narrow tables (one row per commit / per
        // playlist): well under a millisecond at thousands of commits, so
        // neither has an index on created_at.
        let activity = conn.query_row(
            "SELECT COUNT(*), COUNT(merge_parent_commit_id),
                    COALESCE(SUM(added), 0), COALESCE(SUM(removed), 0),
                    (SELECT COUNT(*) FROM playlist_creation
                     WHERE created_at >= ?1 AND created_at < ?2)
             FROM playlist_commit
             WHERE created_at >= ?1 AND created_at < ?2",
            (range.from_ms, range.to_ms),
            |row| {
                Ok(PlaylistActivity {
                    commits: row.get(0)?,
                    merges: row.get(1)?,
                    added: row.get(2)?,
                    removed: row.get(3)?,
                    branches: row.get(4)?,
                })
            },
        )?;
        Ok(activity)
    }
}

/// The worktree's base commit id and its materialized item list (`[]` when
/// there is no base yet -- a worktree that has never been committed or
/// checked out).
fn base_state(conn: &Connection) -> Result<(Option<String>, Vec<ItemRow>)> {
    let base: Option<String> = conn.query_row(
        "SELECT base_commit_id FROM worktree WHERE id = 1",
        [],
        |row| row.get(0),
    )?;
    let items = match &base {
        Some(id) => load_commit_items(conn, id)?,
        None => Vec::new(),
    };
    Ok((base, items))
}

fn item_id_sequence(items: &[ItemRow]) -> Vec<&str> {
    items.iter().map(|item| item.item_id.as_str()).collect()
}

/// Dirty is a property of **state**, not of the `worktree_pending_op` log:
/// the worktree is dirty exactly when its materialized item list differs
/// (by `item_id` and order) from its base commit's materialized list. This
/// means operations that cancel out (insert then remove the same item, a
/// move that ends up back where it started, a `worktree_replace` with the
/// list it already had) are never dirty, even though they did append to
/// the pending-op log -- see the module doc and [`compute_net_ops`].
fn is_dirty(conn: &Connection) -> Result<bool> {
    let (_, base_items) = base_state(conn)?;
    let current = load_worktree_items(conn)?;
    Ok(item_id_sequence(&base_items) != item_id_sequence(&current))
}

fn position_of(items: &[ItemRow], item_id: &str) -> Option<usize> {
    items.iter().position(|item| item.item_id == item_id)
}

fn item_row_from_row(row: &Row<'_>) -> rusqlite::Result<ItemRow> {
    let recording_id: Option<String> = row.get("recording_id")?;
    Ok(ItemRow {
        available: recording_id.is_some(),
        item_id: row.get("item_id")?,
        recording_id,
        identity_id: row.get("identity_id")?,
        title: row.get("title")?,
        artist: row.get("artist")?,
        album: row.get("album")?,
        duration_ms: row.get("duration_ms")?,
    })
}

fn load_worktree_items(conn: &Connection) -> Result<Vec<ItemRow>> {
    let mut statement = conn.prepare(
        "SELECT item_id, recording_id, identity_id, title, artist, album, duration_ms
         FROM worktree_item ORDER BY position",
    )?;
    let rows = statement
        .query_map([], item_row_from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn load_commit_items(conn: &Connection, commit_id: &str) -> Result<Vec<ItemRow>> {
    let mut statement = conn.prepare(
        "SELECT item_id, recording_id, identity_id, title, artist, album, duration_ms
         FROM playlist_commit_item WHERE commit_id = ?1 ORDER BY position",
    )?;
    let rows = statement
        .query_map([commit_id], item_row_from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn rewrite_worktree_items(tx: &Transaction, items: &[ItemRow]) -> Result<()> {
    tx.execute("DELETE FROM worktree_item", [])?;
    for (position, item) in items.iter().enumerate() {
        tx.execute(
            "INSERT INTO worktree_item
                (position, item_id, recording_id, title, artist, album, duration_ms, identity_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![
                position as i64,
                item.item_id,
                item.recording_id,
                item.title,
                item.artist,
                item.album,
                item.duration_ms,
                item.identity_id,
            ],
        )?;
    }
    Ok(())
}

fn write_commit_items(tx: &Transaction, commit_id: &str, items: &[ItemRow]) -> Result<()> {
    for (position, item) in items.iter().enumerate() {
        tx.execute(
            "INSERT INTO playlist_commit_item
                (commit_id, position, item_id, recording_id, title, artist, album, duration_ms,
                 identity_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            rusqlite::params![
                commit_id,
                position as i64,
                item.item_id,
                item.recording_id,
                item.title,
                item.artist,
                item.album,
                item.duration_ms,
                item.identity_id,
            ],
        )?;
    }
    Ok(())
}

fn append_pending_op(tx: &Transaction, op: &PendingOp) -> Result<()> {
    tx.execute(
        "INSERT INTO worktree_pending_op
            (kind, item_id, after_item_id, recording_id, title, artist, album, duration_ms, identity_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        rusqlite::params![
            op.kind.as_db_str(),
            op.item_id,
            op.after_item_id,
            op.recording_id,
            op.title,
            op.artist,
            op.album,
            op.duration_ms,
            op.identity_id,
        ],
    )?;
    Ok(())
}

/// `(title, artist, album, duration_ms)`, as read from `recording` -- the
/// same shape as the snapshot an `ItemRow`/insert operation carries.
type RecordingSnapshot = (String, Option<String>, Option<String>, Option<i64>);

fn fetch_recording_snapshot(conn: &Connection, recording_id: &str) -> Result<RecordingSnapshot> {
    let row: Option<RecordingSnapshot> = conn
        .query_row(
            "SELECT title, artist, album, duration_ms FROM recording WHERE id = ?1",
            [recording_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    row.ok_or(PlaylistError::UnknownRecording)
}

/// `worktree_replace`'s matching key for an existing item: its
/// `recording_id` when it has one, otherwise a key that can never match
/// anything (an orphaned item, with no `recording_id`, never gets reused --
/// there's no `recording_id` in the target list it could legitimately
/// match).
fn replace_match_key(item: &ItemRow) -> String {
    match &item.recording_id {
        Some(recording_id) => format!("rec:{recording_id}"),
        None => format!("orphan:{}", item.item_id),
    }
}

/// Inserts `recording_ids` in order into `items` (an in-memory worktree
/// snapshot) right after `after_item_id` (`None` = at the start), returning
/// the `Insert` operations to stage. Each recording is snapshotted from the
/// library's `recording` table at the moment of insertion.
fn insert_recordings(
    conn: &Connection,
    items: &mut Vec<ItemRow>,
    after_item_id: Option<String>,
    recording_ids: &[String],
) -> Result<Vec<PendingOp>> {
    let start = match &after_item_id {
        None => 0,
        Some(anchor) => position_of(items, anchor).ok_or(PlaylistError::UnknownItem)? + 1,
    };
    let mut cursor = after_item_id;
    let mut ops = Vec::with_capacity(recording_ids.len());

    for (offset, recording_id) in recording_ids.iter().enumerate() {
        let (title, artist, album, duration_ms) = fetch_recording_snapshot(conn, recording_id)?;
        let identity_id = identity::identity_for(conn, recording_id)?;
        let item_id = ulid::new_ulid();

        ops.push(PendingOp {
            kind: OpKind::Insert,
            item_id: item_id.clone(),
            after_item_id: cursor.clone(),
            recording_id: Some(recording_id.clone()),
            identity_id: identity_id.clone(),
            title: Some(title.clone()),
            artist: artist.clone(),
            album: album.clone(),
            duration_ms,
        });

        items.insert(
            start + offset,
            ItemRow {
                available: true,
                item_id: item_id.clone(),
                recording_id: Some(recording_id.clone()),
                identity_id: identity_id.clone(),
                title,
                artist,
                album,
                duration_ms,
            },
        );

        cursor = Some(item_id);
    }

    Ok(ops)
}

/// The minimal insert/remove/move operations (anchored by `item_id`) that
/// replay `base` into `current` -- what `commit()` actually persists to
/// `playlist_operation`, as opposed to the raw, unnormalized
/// `worktree_pending_op` log. Computed from the two materialized states
/// rather than by canceling pairs out of that raw log: that log can contain
/// an insert whose item is later removed, with *other* ops anchored to it
/// in between (e.g. insert A, insert B after A, remove A) -- canceling the
/// insert/remove pair textually would leave B's anchor dangling. Diffing
/// the final materialized states instead sidesteps the problem entirely,
/// since `current` (like any `*_item` cache) only ever holds absolute
/// positions, never anchors, so there is nothing to dangle: the derived
/// ops for the example above are simply `insert(B, after: None)`, with no
/// trace of A. See the module doc.
fn compute_net_ops(base: &[ItemRow], current: &[ItemRow]) -> Vec<PendingOp> {
    let base_ids: Vec<&String> = base.iter().map(|item| &item.item_id).collect();
    let current_ids: Vec<&String> = current.iter().map(|item| &item.item_id).collect();
    let base_id_set: HashSet<&str> = base.iter().map(|item| item.item_id.as_str()).collect();
    let current_id_set: HashSet<&str> = current.iter().map(|item| item.item_id.as_str()).collect();

    let matched = lcs_indices(&base_ids, &current_ids);
    let matched_current_positions: HashSet<usize> = matched.iter().map(|&(_, j)| j).collect();

    let mut ops = Vec::new();

    for item in base {
        if !current_id_set.contains(item.item_id.as_str()) {
            ops.push(remove_op(&item.item_id));
        }
    }

    let mut previous: Option<String> = None;
    for (position, item) in current.iter().enumerate() {
        if !base_id_set.contains(item.item_id.as_str()) {
            ops.push(PendingOp {
                kind: OpKind::Insert,
                item_id: item.item_id.clone(),
                after_item_id: previous.clone(),
                recording_id: item.recording_id.clone(),
                identity_id: item.identity_id.clone(),
                title: Some(item.title.clone()),
                artist: item.artist.clone(),
                album: item.album.clone(),
                duration_ms: item.duration_ms,
            });
        } else if !matched_current_positions.contains(&position) {
            ops.push(PendingOp {
                kind: OpKind::Move,
                item_id: item.item_id.clone(),
                after_item_id: previous.clone(),
                recording_id: None,
                identity_id: None,
                title: None,
                artist: None,
                album: None,
                duration_ms: None,
            });
        }
        previous = Some(item.item_id.clone());
    }

    ops
}

fn remove_op(item_id: &str) -> PendingOp {
    PendingOp {
        kind: OpKind::Remove,
        item_id: item_id.to_string(),
        after_item_id: None,
        recording_id: None,
        identity_id: None,
        title: None,
        artist: None,
        album: None,
        duration_ms: None,
    }
}

/// Creates a new commit row (and its `playlist_operation`/
/// `playlist_commit_item` rows) from already-decided `ops`/`items`; shared
/// by `commit()`, `create_playlist` (`Worktree`/`Empty`) and
/// `append_to_playlist`.
/// Does not touch `worktree`/`playlist` -- callers update those pointers
/// themselves, since the two call sites differ (see their doc comments).
fn create_commit_row(
    tx: &Transaction,
    parent_commit_id: Option<&str>,
    message: Option<&str>,
    ops: &[PendingOp],
    items: &[ItemRow],
    now: i64,
) -> Result<CommitRow> {
    let added = ops.iter().filter(|op| op.kind == OpKind::Insert).count() as u32;
    let removed = ops.iter().filter(|op| op.kind == OpKind::Remove).count() as u32;
    let final_message = match message.map(str::trim) {
        Some(trimmed) if !trimmed.is_empty() => trimmed.to_string(),
        _ => format!("+{added} -{removed}"),
    };

    let commit_id = ulid::new_ulid();
    tx.execute(
        "INSERT INTO playlist_commit (id, parent_commit_id, message, created_at, added, removed)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        (
            &commit_id,
            parent_commit_id,
            &final_message,
            now,
            added,
            removed,
        ),
    )?;

    for (seq, op) in ops.iter().enumerate() {
        tx.execute(
            "INSERT INTO playlist_operation
                (commit_id, seq, kind, item_id, after_item_id, recording_id, title, artist, album,
                 duration_ms, identity_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            rusqlite::params![
                commit_id,
                seq as i64,
                op.kind.as_db_str(),
                op.item_id,
                op.after_item_id,
                op.recording_id,
                op.title,
                op.artist,
                op.album,
                op.duration_ms,
                op.identity_id,
            ],
        )?;
    }

    write_commit_items(tx, &commit_id, items)?;

    Ok(CommitRow {
        short: short_hash(&commit_id),
        id: commit_id,
        message: final_message,
        created_at: now,
        added,
        removed,
    })
}

fn playlist_name_taken(conn: &Connection, name: &str, exclude_id: Option<&str>) -> Result<bool> {
    let existing: Option<String> = conn
        .query_row(
            "SELECT id FROM playlist WHERE name = ?1 AND (?2 IS NULL OR id != ?2)",
            (name, exclude_id),
            |row| row.get(0),
        )
        .optional()?;
    Ok(existing.is_some())
}

fn track_count_for_commit(conn: &Connection, commit_id: &str) -> Result<u32> {
    Ok(conn.query_row(
        "SELECT COUNT(*) FROM playlist_commit_item WHERE commit_id = ?1",
        [commit_id],
        |row| row.get(0),
    )?)
}

fn load_playlist_row(conn: &Connection, id: &str) -> Result<PlaylistRow> {
    let row: Option<(String, String, i64)> = conn
        .query_row(
            "SELECT name, head_commit_id, updated_at FROM playlist WHERE id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let (name, head_commit_id, updated_at) = row.ok_or(PlaylistError::UnknownPlaylist)?;
    Ok(PlaylistRow {
        track_count: track_count_for_commit(conn, &head_commit_id)?,
        head_short: short_hash(&head_commit_id),
        id: id.to_string(),
        name,
        updated_at,
    })
}

/// Resolves a [`PlaylistRef`] to its items (ordered) and, when it has one,
/// the commit id to use as its ancestry anchor for [`is_same_history`]. The
/// worktree's anchor is its *base* commit (not its possibly-dirty current
/// state) -- that's the point at which it diverges from history, which is
/// exactly what matters for deciding whether two refs share a lineage.
fn resolve_ref(conn: &Connection, r: &PlaylistRef) -> Result<(Option<String>, Vec<ItemRow>)> {
    match r {
        PlaylistRef::Worktree => {
            let base: Option<String> = conn.query_row(
                "SELECT base_commit_id FROM worktree WHERE id = 1",
                [],
                |row| row.get(0),
            )?;
            Ok((base, load_worktree_items(conn)?))
        }
        PlaylistRef::Head(playlist_id) => {
            let head: Option<String> = conn
                .query_row(
                    "SELECT head_commit_id FROM playlist WHERE id = ?1",
                    [playlist_id],
                    |row| row.get(0),
                )
                .optional()?;
            let head = head.ok_or(PlaylistError::UnknownPlaylist)?;
            let items = load_commit_items(conn, &head)?;
            Ok((Some(head), items))
        }
        PlaylistRef::Commit(commit_id) => {
            let exists: Option<String> = conn
                .query_row(
                    "SELECT id FROM playlist_commit WHERE id = ?1",
                    [commit_id],
                    |row| row.get(0),
                )
                .optional()?;
            exists.ok_or(PlaylistError::UnknownCommit)?;
            let items = load_commit_items(conn, commit_id)?;
            Ok((Some(commit_id.clone()), items))
        }
    }
}

fn ancestor_chain(conn: &Connection, start: &str) -> Result<Vec<String>> {
    let mut chain = vec![start.to_string()];
    let mut current = start.to_string();
    loop {
        let parent: Option<String> = conn.query_row(
            "SELECT parent_commit_id FROM playlist_commit WHERE id = ?1",
            [&current],
            |row| row.get(0),
        )?;
        match parent {
            Some(parent) => {
                chain.push(parent.clone());
                current = parent;
            }
            None => break,
        }
    }
    Ok(chain)
}

/// Whether `a` and `b` (ancestry anchors from [`resolve_ref`]) share any
/// commit in their histories -- see the module doc and `diff`'s doc comment
/// for what this changes about item matching.
fn is_same_history(conn: &Connection, a: Option<&str>, b: Option<&str>) -> Result<bool> {
    match (a, b) {
        (None, None) => Ok(true),
        (Some(_), None) | (None, Some(_)) => Ok(false),
        (Some(a), Some(b)) if a == b => Ok(true),
        (Some(a), Some(b)) => {
            let chain_a: HashSet<String> = ancestor_chain(conn, a)?.into_iter().collect();
            let chain_b = ancestor_chain(conn, b)?;
            Ok(chain_b.iter().any(|commit| chain_a.contains(commit)))
        }
    }
}

/// Longest common subsequence of `a`/`b` by equality, returned as matched
/// `(index_in_a, index_in_b)` pairs in order -- used instead of a key-only
/// LCS so repeated keys (e.g. the same recording twice in a playlist) are
/// matched to distinct occurrences rather than all collapsing together.
fn lcs_indices(a: &[&String], b: &[&String]) -> Vec<(usize, usize)> {
    let n = a.len();
    let m = b.len();
    let mut table = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            table[i][j] = if a[i] == b[j] {
                table[i + 1][j + 1] + 1
            } else {
                table[i + 1][j].max(table[i][j + 1])
            };
        }
    }

    let mut pairs = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if a[i] == b[j] {
            pairs.push((i, j));
            i += 1;
            j += 1;
        } else if table[i + 1][j] >= table[i][j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    pairs
}

/// Matching key for one side of a diff: `item_id` when comparing within the
/// same history, else `recording_id` (falling back to normalized
/// title/artist/album when a recording_id is absent) -- see `diff`'s doc
/// comment.
fn diff_key(item: &ItemRow, same_history: bool) -> String {
    if same_history {
        return format!("id:{}", item.item_id);
    }
    match &item.recording_id {
        Some(recording_id) => format!("rec:{recording_id}"),
        None => format!(
            "snap:{}:{}:{}",
            normalize::sort_key(&item.title),
            item.artist
                .as_deref()
                .map(normalize::sort_key)
                .unwrap_or_default(),
            item.album
                .as_deref()
                .map(normalize::sort_key)
                .unwrap_or_default(),
        ),
    }
}

fn diff_items(items_a: Vec<ItemRow>, items_b: Vec<ItemRow>, same_history: bool) -> Diff {
    let keys_a: Vec<String> = items_a
        .iter()
        .map(|item| diff_key(item, same_history))
        .collect();
    let keys_b: Vec<String> = items_b
        .iter()
        .map(|item| diff_key(item, same_history))
        .collect();
    let set_a: HashSet<&str> = keys_a.iter().map(String::as_str).collect();
    let set_b: HashSet<&str> = keys_b.iter().map(String::as_str).collect();

    let mut lines = Vec::new();

    for (item, key) in items_a.iter().zip(keys_a.iter()) {
        if !set_b.contains(key.as_str()) {
            lines.push(DiffLine {
                kind: DiffLineKind::Removed,
                item: item.clone(),
            });
        }
    }
    for (item, key) in items_b.iter().zip(keys_b.iter()) {
        if !set_a.contains(key.as_str()) {
            lines.push(DiffLine {
                kind: DiffLineKind::Added,
                item: item.clone(),
            });
        }
    }

    let common_a: Vec<(usize, &String)> = keys_a
        .iter()
        .enumerate()
        .filter(|(_, key)| set_b.contains(key.as_str()))
        .collect();
    let common_b: Vec<(usize, &String)> = keys_b
        .iter()
        .enumerate()
        .filter(|(_, key)| set_a.contains(key.as_str()))
        .collect();

    let common_a_keys: Vec<&String> = common_a.iter().map(|(_, key)| *key).collect();
    let common_b_keys: Vec<&String> = common_b.iter().map(|(_, key)| *key).collect();
    let matched = lcs_indices(&common_a_keys, &common_b_keys);
    let matched_common_b_positions: HashSet<usize> = matched.iter().map(|&(_, j)| j).collect();
    let unchanged = matched.len() as u32;

    for (pos_in_common_b, (orig_b_idx, _)) in common_b.iter().enumerate() {
        if !matched_common_b_positions.contains(&pos_in_common_b) {
            lines.push(DiffLine {
                kind: DiffLineKind::Moved,
                item: items_b[*orig_b_idx].clone(),
            });
        }
    }

    Diff { lines, unchanged }
}

/// The tables that carry a `recording_id` + snapshot and can have items
/// orphaned by a recording leaving the library -- see
/// [`relink_orphaned_items`].
const TABLES_WITH_RECORDING_SNAPSHOTS: &[&str] = &[
    "worktree_item",
    "playlist_commit_item",
    "playlist_operation",
    "worktree_pending_op",
];

/// Re-links items whose `recording_id` was cleared (the recording they
/// pointed at left the library, via the `ON DELETE SET NULL` on
/// `recording_id` -- see `migrations/0002_playlists.sql`) to a recording
/// that has (re)appeared and matches their insertion-time snapshot. Called
/// by [`crate::library::Library::finish_scan`], inside its own
/// transaction, right after it has settled which recordings exist for that
/// scan -- "a step called by it", per the module doc, so that
/// `library::mod` never needs to know these tables exist.
///
/// The match is the same conservative rule as the Library's own
/// cross-source dedup (title, effective artist, and album, normalized and
/// non-empty; duration within 2 seconds) -- but **not** identical: an
/// item's snapshot only ever captured `title`/`artist`/`album`/
/// `duration_ms` (see [`insert_recordings`]), never `track_no`/`disc_no`/
/// `mbid`, so those simply aren't part of this match (there is nothing on
/// the item side to compare them against). A match is necessarily looser
/// than the Library's, which does have those fields on both sides.
///
/// Returns how many items were relinked, across all four tables, for
/// [`crate::library::ScanSummary::relinked`].
pub(crate) fn relink_orphaned_items(tx: &Transaction) -> rusqlite::Result<u32> {
    let mut relinked = 0u32;
    for table in TABLES_WITH_RECORDING_SNAPSHOTS {
        relinked += relink_orphans_in(tx, table)?;
    }
    Ok(relinked)
}

fn relink_orphans_in(tx: &Transaction, table: &str) -> rusqlite::Result<u32> {
    // `title IS NOT NULL` doubles as "this row actually carries a
    // snapshot": on playlist_operation/worktree_pending_op, remove/move
    // rows always have a NULL title (and recording_id), so this excludes
    // them without needing to check `kind` separately.
    /// `(rowid, title, artist, album, duration_ms)` of one candidate row.
    type OrphanRow = (i64, String, Option<String>, Option<String>, Option<i64>);

    let orphans: Vec<OrphanRow> = {
        let mut statement = tx.prepare(&format!(
            "SELECT rowid, title, artist, album, duration_ms FROM {table}
             WHERE recording_id IS NULL AND title IS NOT NULL"
        ))?;
        statement
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };

    let mut relinked = 0u32;
    for (rowid, title, artist, album, duration_ms) in orphans {
        let title_sort = normalize::sort_key(&title);
        let artist_sort = artist
            .as_deref()
            .map(normalize::sort_key)
            .unwrap_or_default();
        let album_sort = album
            .as_deref()
            .map(normalize::sort_key)
            .unwrap_or_default();
        if title_sort.is_empty() || artist_sort.is_empty() || album_sort.is_empty() {
            // An untagged/sparsely-tagged track never relinks -- same
            // conservative stance as the Library's own dedup never
            // matching on NULL/empty fields.
            continue;
        }
        let Some(duration_ms) = duration_ms else {
            continue;
        };

        let matched: Option<String> = tx
            .query_row(
                "SELECT id FROM recording
                 WHERE title_sort = ?1 AND effective_artist_sort = ?2 AND album_sort = ?3
                   AND duration_ms IS NOT NULL AND ABS(duration_ms - ?4) <= 2000
                 ORDER BY id LIMIT 1",
                (&title_sort, &artist_sort, &album_sort, duration_ms),
                |row| row.get(0),
            )
            .optional()?;

        if let Some(recording_id) = matched {
            tx.execute(
                &format!("UPDATE {table} SET recording_id = ?1 WHERE rowid = ?2"),
                (recording_id, rowid),
            )?;
            relinked += 1;
        }
    }
    Ok(relinked)
}
