// SPDX-License-Identifier: GPL-3.0-or-later

//! Thin uniffi wrapper over `ishell_core::playlist`: mirrors its types as
//! uniffi `Record`/`Enum`/`Object`/`Error`, converting at the boundary --
//! same pattern as `core-ffi::library` (see that module's doc).
//!
//! Exposed as its own uniffi object, [`PlaylistStoreHandle`], rather than as
//! more methods on [`crate::library::LibraryIndex`]: the whole point of
//! `ishell_core::playlist::PlaylistStore` being a trait is that Android
//! code programs against a playlist-shaped handle, independent of
//! `LibraryIndex`, so that swapping `SqlitePlaylistStore` for a CRDT-backed
//! implementation in 1.5 doesn't touch this FFI surface either -- bolting
//! playlist methods onto `LibraryIndex` would blur that boundary for no
//! benefit, since the two are already backed by the same shared connection
//! (see [`open_playlist_store`]) rather than needing to be the same object.
//! The handle wraps a concrete `SqlitePlaylistStore` (not `Arc<dyn
//! PlaylistStore>`): uniffi objects need a concrete type, and a second
//! implementation arriving in 1.5 gets its own `open_*` constructor rather
//! than dynamic dispatch here.

use std::sync::Arc;

use ishell_core::playlist::{self, PlaylistStore as _, SqlitePlaylistStore};

use crate::history::TimeRange;
use crate::library::LibraryIndex;

#[derive(uniffi::Error, Debug, PartialEq, Eq)]
pub enum PlaylistError {
    Database { detail: String },
    DirtyWorktree,
    DetachedWorktree,
    NoChanges,
    UnknownItem,
    UnknownPlaylist,
    UnknownCommit,
    UnknownRecording,
    DuplicateName,
    PlaylistCheckedOut,
    InvalidRange,
}

impl std::fmt::Display for PlaylistError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PlaylistError::Database { detail } => write!(f, "playlist database error: {detail}"),
            PlaylistError::DirtyWorktree => write!(f, "worktree has uncommitted changes"),
            PlaylistError::DetachedWorktree => write!(
                f,
                "no playlist is checked out; use createPlaylist(from: Worktree) instead"
            ),
            PlaylistError::NoChanges => write!(f, "nothing to commit"),
            PlaylistError::UnknownItem => write!(f, "unknown item"),
            PlaylistError::UnknownPlaylist => write!(f, "unknown playlist"),
            PlaylistError::UnknownCommit => write!(f, "unknown commit"),
            PlaylistError::UnknownRecording => write!(f, "unknown recording"),
            PlaylistError::DuplicateName => write!(f, "a playlist with that name already exists"),
            PlaylistError::PlaylistCheckedOut => write!(
                f,
                "playlist is checked out; use worktreeInsert and commit instead"
            ),
            PlaylistError::InvalidRange => write!(f, "time range starts after it ends"),
        }
    }
}

impl From<playlist::PlaylistError> for PlaylistError {
    fn from(error: playlist::PlaylistError) -> Self {
        match error {
            playlist::PlaylistError::Database(detail) => PlaylistError::Database { detail },
            playlist::PlaylistError::DirtyWorktree => PlaylistError::DirtyWorktree,
            playlist::PlaylistError::DetachedWorktree => PlaylistError::DetachedWorktree,
            playlist::PlaylistError::NoChanges => PlaylistError::NoChanges,
            playlist::PlaylistError::UnknownItem => PlaylistError::UnknownItem,
            playlist::PlaylistError::UnknownPlaylist => PlaylistError::UnknownPlaylist,
            playlist::PlaylistError::UnknownCommit => PlaylistError::UnknownCommit,
            playlist::PlaylistError::UnknownRecording => PlaylistError::UnknownRecording,
            playlist::PlaylistError::DuplicateName => PlaylistError::DuplicateName,
            playlist::PlaylistError::PlaylistCheckedOut => PlaylistError::PlaylistCheckedOut,
            playlist::PlaylistError::InvalidRange => PlaylistError::InvalidRange,
        }
    }
}

type Result<T> = std::result::Result<T, PlaylistError>;

#[derive(uniffi::Record, Debug, Clone, PartialEq)]
pub struct PlaylistRow {
    pub id: String,
    pub name: String,
    pub track_count: u32,
    pub head_short: String,
    pub updated_at: i64,
}

impl From<playlist::PlaylistRow> for PlaylistRow {
    fn from(row: playlist::PlaylistRow) -> Self {
        PlaylistRow {
            id: row.id,
            name: row.name,
            track_count: row.track_count,
            head_short: row.head_short,
            updated_at: row.updated_at,
        }
    }
}

#[derive(uniffi::Record, Debug, Clone, PartialEq)]
pub struct CommitRow {
    pub id: String,
    pub short: String,
    pub message: String,
    pub created_at: i64,
    pub added: u32,
    pub removed: u32,
}

impl From<playlist::CommitRow> for CommitRow {
    fn from(row: playlist::CommitRow) -> Self {
        CommitRow {
            id: row.id,
            short: row.short,
            message: row.message,
            created_at: row.created_at,
            added: row.added,
            removed: row.removed,
        }
    }
}

#[derive(uniffi::Record, Debug, Clone, PartialEq)]
pub struct ItemRow {
    pub item_id: String,
    pub recording_id: Option<String>,
    pub title: String,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub duration_ms: Option<i64>,
    /// For `LibraryIndex.relinkCandidates` and `relink`.
    pub identity_id: Option<String>,
    pub available: bool,
}

impl From<playlist::ItemRow> for ItemRow {
    fn from(row: playlist::ItemRow) -> Self {
        ItemRow {
            item_id: row.item_id,
            recording_id: row.recording_id,
            title: row.title,
            artist: row.artist,
            album: row.album,
            duration_ms: row.duration_ms,
            identity_id: row.identity_id,
            available: row.available,
        }
    }
}

#[derive(uniffi::Record, Debug, Clone, PartialEq)]
pub struct Worktree {
    pub checked_out: Option<PlaylistRow>,
    pub items: Vec<ItemRow>,
    pub dirty: bool,
}

impl From<playlist::Worktree> for Worktree {
    fn from(worktree: playlist::Worktree) -> Self {
        Worktree {
            checked_out: worktree.checked_out.map(Into::into),
            items: worktree.items.into_iter().map(Into::into).collect(),
            dirty: worktree.dirty,
        }
    }
}

#[derive(uniffi::Enum, Debug, Clone, PartialEq)]
pub enum PlaylistSource {
    Worktree,
    Commit { id: String },
    Empty,
}

impl From<PlaylistSource> for playlist::PlaylistSource {
    fn from(source: PlaylistSource) -> Self {
        match source {
            PlaylistSource::Worktree => playlist::PlaylistSource::Worktree,
            PlaylistSource::Commit { id } => playlist::PlaylistSource::Commit(id),
            PlaylistSource::Empty => playlist::PlaylistSource::Empty,
        }
    }
}

#[derive(uniffi::Enum, Debug, Clone, PartialEq)]
pub enum PlaylistRef {
    Worktree,
    Head { playlist_id: String },
    Commit { id: String },
}

impl From<PlaylistRef> for playlist::PlaylistRef {
    fn from(reference: PlaylistRef) -> Self {
        match reference {
            PlaylistRef::Worktree => playlist::PlaylistRef::Worktree,
            PlaylistRef::Head { playlist_id } => playlist::PlaylistRef::Head(playlist_id),
            PlaylistRef::Commit { id } => playlist::PlaylistRef::Commit(id),
        }
    }
}

#[derive(uniffi::Enum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffLineKind {
    Added,
    Removed,
    Moved,
}

impl From<playlist::DiffLineKind> for DiffLineKind {
    fn from(kind: playlist::DiffLineKind) -> Self {
        match kind {
            playlist::DiffLineKind::Added => DiffLineKind::Added,
            playlist::DiffLineKind::Removed => DiffLineKind::Removed,
            playlist::DiffLineKind::Moved => DiffLineKind::Moved,
        }
    }
}

#[derive(uniffi::Record, Debug, Clone, PartialEq)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub item: ItemRow,
}

impl From<playlist::DiffLine> for DiffLine {
    fn from(line: playlist::DiffLine) -> Self {
        DiffLine {
            kind: line.kind.into(),
            item: line.item.into(),
        }
    }
}

#[derive(uniffi::Record, Debug, Clone, PartialEq)]
pub struct Diff {
    pub lines: Vec<DiffLine>,
    pub unchanged: u32,
}

impl From<playlist::Diff> for Diff {
    fn from(diff: playlist::Diff) -> Self {
        Diff {
            lines: diff.lines.into_iter().map(Into::into).collect(),
            unchanged: diff.unchanged,
        }
    }
}

/// Totals for a range: see `PlaylistStoreHandle::playlistActivity`.
#[derive(uniffi::Record, Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaylistActivity {
    /// Commits made in range, merges included: never add `merges` to this.
    pub commits: u32,
    /// The commits in range that are merges. Always 0 until the core has a
    /// merge operation.
    pub merges: u32,
    /// Playlists created in range, including any deleted since.
    pub branches: u32,
    /// Tracks added by the commits in range.
    pub added: u32,
    /// Tracks removed by the commits in range.
    pub removed: u32,
}

impl From<playlist::PlaylistActivity> for PlaylistActivity {
    fn from(activity: playlist::PlaylistActivity) -> Self {
        PlaylistActivity {
            commits: activity.commits,
            merges: activity.merges,
            branches: activity.branches,
            added: activity.added,
            removed: activity.removed,
        }
    }
}

/// Opens a playlist store sharing `library`'s connection -- see the module
/// doc for why this is a separate object/constructor rather than a method
/// on `LibraryIndex`.
#[uniffi::export]
pub fn open_playlist_store(library: Arc<LibraryIndex>) -> Arc<PlaylistStoreHandle> {
    Arc::new(PlaylistStoreHandle {
        inner: SqlitePlaylistStore::new(library.shared_connection()),
    })
}

#[derive(uniffi::Object)]
pub struct PlaylistStoreHandle {
    inner: SqlitePlaylistStore,
}

#[uniffi::export]
impl PlaylistStoreHandle {
    pub fn worktree(&self) -> Result<Worktree> {
        Ok(self.inner.worktree()?.into())
    }

    pub fn worktree_replace(&self, recording_ids: Vec<String>) -> Result<()> {
        self.inner.worktree_replace(recording_ids)?;
        Ok(())
    }

    pub fn worktree_insert(
        &self,
        after_item_id: Option<String>,
        recording_ids: Vec<String>,
    ) -> Result<()> {
        self.inner.worktree_insert(after_item_id, recording_ids)?;
        Ok(())
    }

    pub fn worktree_remove(&self, item_id: String) -> Result<()> {
        self.inner.worktree_remove(&item_id)?;
        Ok(())
    }

    pub fn worktree_move(&self, item_id: String, after_item_id: Option<String>) -> Result<()> {
        self.inner.worktree_move(&item_id, after_item_id)?;
        Ok(())
    }

    pub fn commit(&self, message: String) -> Result<CommitRow> {
        Ok(self.inner.commit(&message)?.into())
    }

    pub fn playlists(&self) -> Result<Vec<PlaylistRow>> {
        Ok(self
            .inner
            .playlists()?
            .into_iter()
            .map(Into::into)
            .collect())
    }

    pub fn create_playlist(&self, name: String, from: PlaylistSource) -> Result<PlaylistRow> {
        Ok(self.inner.create_playlist(&name, from.into())?.into())
    }

    pub fn rename_playlist(&self, id: String, name: String) -> Result<()> {
        self.inner.rename_playlist(&id, &name)?;
        Ok(())
    }

    pub fn delete_playlist(&self, id: String) -> Result<()> {
        self.inner.delete_playlist(&id)?;
        Ok(())
    }

    /// Appends `recording_ids` to the end of a playlist that is **not**
    /// checked out, as one new commit, without touching the worktree. For
    /// the checked-out playlist this is `PlaylistCheckedOut`; use
    /// `worktree_insert` + `commit` there.
    pub fn append_to_playlist(
        &self,
        playlist_id: String,
        recording_ids: Vec<String>,
    ) -> Result<CommitRow> {
        Ok(self
            .inner
            .append_to_playlist(&playlist_id, recording_ids)?
            .into())
    }

    pub fn checkout(&self, playlist_id: String, force: bool) -> Result<()> {
        self.inner.checkout(&playlist_id, force)?;
        Ok(())
    }

    pub fn checkout_commit(&self, commit_id: String) -> Result<()> {
        self.inner.checkout_commit(&commit_id)?;
        Ok(())
    }

    /// Unlinks the worktree from the checked-out playlist, like `git
    /// checkout --detach`: the items (same `item_id`s), the base commit and
    /// any uncommitted change stay, and the playlist is not touched. Works
    /// on a dirty worktree, since nothing is discarded, and does nothing if
    /// no playlist is checked out. To save the queue afterwards, use
    /// `create_playlist` from `Worktree`.
    pub fn detach(&self) -> Result<()> {
        self.inner.detach()?;
        Ok(())
    }

    pub fn log(&self, playlist_id: String) -> Result<Vec<CommitRow>> {
        Ok(self
            .inner
            .log(&playlist_id)?
            .into_iter()
            .map(Into::into)
            .collect())
    }

    pub fn diff(&self, a: PlaylistRef, b: PlaylistRef) -> Result<Diff> {
        Ok(self.inner.diff(a.into(), b.into())?.into())
    }

    /// Totals over every playlist for `range` (`[fromMs, toMs)`, Unix ms
    /// UTC, like the listening history's queries; `InvalidRange` if it is
    /// backwards). A commit shared by several playlists counts once, and
    /// deleting a playlist doesn't change past totals -- except playlists
    /// deleted before this was recorded (schema 0004), which are missing
    /// from `branches`. A moved track is neither added nor removed.
    pub fn playlist_activity(&self, range: TimeRange) -> Result<PlaylistActivity> {
        Ok(self.inner.playlist_activity(range.into())?.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::open_library;

    #[test]
    fn empty_source_duplicate_name_and_checked_out_append_cross_the_ffi() {
        let library = open_library(":memory:".to_string()).unwrap();
        let store = open_playlist_store(library);

        let empty = store
            .create_playlist("mix".to_string(), PlaylistSource::Empty)
            .unwrap();
        assert_eq!(empty.track_count, 0);
        assert_eq!(
            store.create_playlist("mix".to_string(), PlaylistSource::Empty),
            Err(PlaylistError::DuplicateName)
        );
        assert_eq!(store.playlists().unwrap(), vec![empty]);

        let attached = store
            .create_playlist("queue".to_string(), PlaylistSource::Worktree)
            .unwrap();
        assert_eq!(
            store.append_to_playlist(attached.id, vec!["any".to_string()]),
            Err(PlaylistError::PlaylistCheckedOut)
        );
    }

    #[test]
    fn detach_crosses_the_ffi() {
        let library = open_library(":memory:".to_string()).unwrap();
        let store = open_playlist_store(library);
        let playlist = store
            .create_playlist("estrada".to_string(), PlaylistSource::Worktree)
            .unwrap();
        assert_eq!(
            store.worktree().unwrap().checked_out,
            Some(playlist.clone())
        );

        assert_eq!(store.detach(), Ok(()));
        assert_eq!(store.worktree().unwrap().checked_out, None);
        assert_eq!(store.playlists().unwrap(), vec![playlist]);
        assert_eq!(
            store.commit(String::new()),
            Err(PlaylistError::DetachedWorktree)
        );
        assert_eq!(store.detach(), Ok(()));
    }

    #[test]
    fn playlist_activity_crosses_the_ffi() {
        let library = open_library(":memory:".to_string()).unwrap();
        let store = open_playlist_store(library);
        store
            .create_playlist("mix".to_string(), PlaylistSource::Empty)
            .unwrap();

        assert_eq!(
            store.playlist_activity(TimeRange {
                from_ms: 0,
                to_ms: i64::MAX,
            }),
            Ok(PlaylistActivity {
                commits: 1,
                merges: 0,
                branches: 1,
                added: 0,
                removed: 0,
            })
        );
        assert_eq!(
            store.playlist_activity(TimeRange {
                from_ms: 1,
                to_ms: 0,
            }),
            Err(PlaylistError::InvalidRange)
        );
    }
}
