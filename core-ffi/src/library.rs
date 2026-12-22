// SPDX-License-Identifier: GPL-3.0-or-later

//! Thin uniffi wrapper over `ishell_core::library`: mirrors its types as
//! uniffi `Record`/`Enum`/`Object`/`Error`, converting at the boundary, so
//! `ishell-core` itself stays free of a `uniffi` dependency (see the module
//! doc on `ishell_core::library` and `docs/core.md` section 0).
//!
//! The exported object is named [`LibraryIndex`], not `Library`: uniffi's
//! Kotlin/JNA backend generates its own internal scaffolding against
//! `com.sun.jna.Library`, and a uniffi object literally named `Library`
//! shadows that import in the same generated file (same-file declarations
//! win over a wildcard import in Kotlin), which fails to compile on the
//! Android side. Caught building this crate's Kotlin bindings for the first
//! time in `ishell-android`'s `:core-ffi` module — `cargo test`/`clippy` here
//! never exercise the generated Kotlin, so it slipped through earlier.

use std::sync::Arc;

use ishell_core::library::{self, Library as CoreLibrary};

#[derive(uniffi::Error, Debug, PartialEq, Eq)]
pub enum LibraryError {
    // Not `message`: that field name collides the same way (Kotlin's
    // `Throwable.message` is already a property), producing an
    // unresolvable duplicate on the generated exception class — see the
    // module doc above.
    Database { detail: String },
    UnknownScan,
}

impl std::fmt::Display for LibraryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LibraryError::Database { detail } => write!(f, "library database error: {detail}"),
            LibraryError::UnknownScan => write!(f, "unknown or already-finished scan id"),
        }
    }
}

impl From<library::LibraryError> for LibraryError {
    fn from(error: library::LibraryError) -> Self {
        match error {
            library::LibraryError::Database(detail) => LibraryError::Database { detail },
            library::LibraryError::UnknownScan => LibraryError::UnknownScan,
        }
    }
}

type Result<T> = std::result::Result<T, LibraryError>;

#[derive(uniffi::Enum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    MediaStore,
    SafTree,
    File,
}

impl From<SourceKind> for library::SourceKind {
    fn from(kind: SourceKind) -> Self {
        match kind {
            SourceKind::MediaStore => library::SourceKind::MediaStore,
            SourceKind::SafTree => library::SourceKind::SafTree,
            SourceKind::File => library::SourceKind::File,
        }
    }
}

impl From<library::SourceKind> for SourceKind {
    fn from(kind: library::SourceKind) -> Self {
        match kind {
            library::SourceKind::MediaStore => SourceKind::MediaStore,
            library::SourceKind::SafTree => SourceKind::SafTree,
            library::SourceKind::File => SourceKind::File,
        }
    }
}

#[derive(uniffi::Record, Debug, Clone)]
pub struct SourceDescriptor {
    pub kind: SourceKind,
    pub root: String,
}

#[derive(uniffi::Record, Debug, Clone)]
pub struct SourceRow {
    pub id: String,
    pub kind: SourceKind,
    pub root: String,
    pub added_at: i64,
}

#[derive(uniffi::Record, Debug, Clone)]
pub struct ScanId {
    pub source_id: String,
    pub scan_seq: i64,
}

#[derive(uniffi::Record, Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanSummary {
    pub added: u32,
    pub updated: u32,
    pub removed: u32,
    pub relinked: u32,
    /// Tracks missing from the queue or from a playlist that have
    /// candidates, none of them certain: something to tell the user.
    pub doubtful: u32,
}

#[derive(uniffi::Record, Debug, Clone)]
pub struct ScannedTrack {
    pub uri: String,
    pub title: String,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub track_no: Option<i64>,
    pub disc_no: Option<i64>,
    pub year: Option<i64>,
    pub duration_ms: Option<i64>,
    pub codec: Option<String>,
    pub bitrate: Option<i64>,
    pub sample_rate: Option<i64>,
    pub size: Option<i64>,
    pub mtime: Option<i64>,
    pub mbid: Option<String>,
    /// Where the file is, when `uri` doesn't say it (MediaStore).
    #[uniffi(default = None)]
    pub path: Option<String>,
    /// See [`FileDetails`]; it may also come later.
    #[uniffi(default = None)]
    pub audio_hash: Option<String>,
    /// `None` if the scanner didn't look, empty if there are none.
    #[uniffi(default = None)]
    pub genres: Option<Vec<String>>,
}

/// A file of a source. `has_details` is whether the app already told what
/// [`FileDetails`] has, for the file as it is now.
#[derive(uniffi::Record, Debug, Clone, PartialEq)]
pub struct FileRow {
    pub recording_id: String,
    pub title: String,
    pub uri: String,
    pub path: Option<String>,
    pub size: Option<i64>,
    pub mtime: Option<i64>,
    pub audio_hash: Option<String>,
    pub has_details: bool,
}

/// What can only be known by reading a whole file. `size` and `mtime` are of
/// the file that was read: if it changed since, the details are ignored.
#[derive(uniffi::Record, Debug, Clone)]
pub struct FileDetails {
    pub uri: String,
    pub size: Option<i64>,
    pub mtime: Option<i64>,
    /// As defined in `docs/adr/0002-track-identity.md`; `None` if there is no
    /// way to calculate it, and it isn't asked for again.
    pub audio_hash: Option<String>,
    /// `None` leaves the one that is known.
    #[uniffi(default = None)]
    pub mbid: Option<String>,
    /// `None` leaves those that are known.
    #[uniffi(default = None)]
    pub genres: Option<Vec<String>>,
}

#[derive(uniffi::Record, Debug, Clone, PartialEq)]
pub struct SearchResult {
    /// How many there are in all pages.
    pub total: u32,
    pub tracks: Vec<TrackRow>,
}

/// A track that playlists, the queue or the history refer to and that is not
/// in the library.
#[derive(uniffi::Record, Debug, Clone, PartialEq)]
pub struct MissingTrack {
    pub identity_id: String,
    pub title: String,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub duration_ms: Option<i64>,
    /// Where it was: a path if there is one, else a uri.
    pub place: Option<String>,
    pub in_queue: bool,
    /// How many playlists have it now; older commits don't count.
    pub playlists: u32,
    pub plays: u32,
    pub candidates: u32,
}

/// Why a recording may be the track that is gone, the strongest first.
#[derive(uniffi::Enum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelinkReason {
    Mbid,
    AudioHash,
    /// Title, artist, album and length.
    Tags,
    /// Where it was, with the size it had.
    Place,
    Title,
    FileName,
}

#[derive(uniffi::Record, Debug, Clone, PartialEq)]
pub struct RelinkCandidate {
    pub track: TrackRow,
    pub reason: RelinkReason,
}

#[derive(uniffi::Record, Debug, Clone, PartialEq)]
pub struct ArtistRow {
    pub name: String,
    pub album_count: u32,
    pub track_count: u32,
}

#[derive(uniffi::Record, Debug, Clone, PartialEq)]
pub struct AlbumRow {
    pub title: Option<String>,
    pub year: Option<i64>,
    pub track_count: u32,
    pub duration_ms: i64,
}

#[derive(uniffi::Record, Debug, Clone, PartialEq)]
pub struct TrackRow {
    pub id: String,
    pub title: String,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub track_no: Option<i64>,
    pub disc_no: Option<i64>,
    pub year: Option<i64>,
    pub duration_ms: Option<i64>,
    pub codec: Option<String>,
    pub bitrate: Option<i64>,
    pub sample_rate: Option<i64>,
    pub mbid: Option<String>,
    pub genres: Vec<String>,
    pub added_at: i64,
    pub updated_at: i64,
    pub uri: String,
}

#[derive(uniffi::Record, Debug, Clone, PartialEq)]
pub struct LocationRow {
    pub source_id: String,
    pub source_kind: SourceKind,
    pub uri: String,
    pub size: Option<i64>,
    pub mtime: Option<i64>,
}

impl From<ScannedTrack> for library::ScannedTrack {
    fn from(track: ScannedTrack) -> Self {
        library::ScannedTrack {
            uri: track.uri,
            title: track.title,
            artist: track.artist,
            album: track.album,
            album_artist: track.album_artist,
            track_no: track.track_no,
            disc_no: track.disc_no,
            year: track.year,
            duration_ms: track.duration_ms,
            codec: track.codec,
            bitrate: track.bitrate,
            sample_rate: track.sample_rate,
            size: track.size,
            mtime: track.mtime,
            mbid: track.mbid,
            path: track.path,
            audio_hash: track.audio_hash,
            genres: track.genres,
        }
    }
}

impl From<library::TrackRow> for TrackRow {
    fn from(row: library::TrackRow) -> Self {
        TrackRow {
            id: row.id,
            title: row.title,
            artist: row.artist,
            album: row.album,
            album_artist: row.album_artist,
            track_no: row.track_no,
            disc_no: row.disc_no,
            year: row.year,
            duration_ms: row.duration_ms,
            codec: row.codec,
            bitrate: row.bitrate,
            sample_rate: row.sample_rate,
            mbid: row.mbid,
            genres: row.genres,
            added_at: row.added_at,
            updated_at: row.updated_at,
            uri: row.uri,
        }
    }
}

impl From<library::FileRow> for FileRow {
    fn from(row: library::FileRow) -> Self {
        FileRow {
            recording_id: row.recording_id,
            title: row.title,
            uri: row.uri,
            path: row.path,
            size: row.size,
            mtime: row.mtime,
            audio_hash: row.audio_hash,
            has_details: row.has_details,
        }
    }
}

impl From<FileDetails> for library::FileDetails {
    fn from(file: FileDetails) -> Self {
        library::FileDetails {
            uri: file.uri,
            size: file.size,
            mtime: file.mtime,
            audio_hash: file.audio_hash,
            mbid: file.mbid,
            genres: file.genres,
        }
    }
}

impl From<library::MissingTrack> for MissingTrack {
    fn from(track: library::MissingTrack) -> Self {
        MissingTrack {
            identity_id: track.identity_id,
            title: track.title,
            artist: track.artist,
            album: track.album,
            duration_ms: track.duration_ms,
            place: track.place,
            in_queue: track.in_queue,
            playlists: track.playlists,
            plays: track.plays,
            candidates: track.candidates,
        }
    }
}

impl From<library::RelinkCandidate> for RelinkCandidate {
    fn from(candidate: library::RelinkCandidate) -> Self {
        RelinkCandidate {
            track: candidate.track.into(),
            reason: match candidate.reason {
                library::RelinkReason::Mbid => RelinkReason::Mbid,
                library::RelinkReason::AudioHash => RelinkReason::AudioHash,
                library::RelinkReason::Tags => RelinkReason::Tags,
                library::RelinkReason::Place => RelinkReason::Place,
                library::RelinkReason::Title => RelinkReason::Title,
                library::RelinkReason::FileName => RelinkReason::FileName,
            },
        }
    }
}

impl From<library::LocationRow> for LocationRow {
    fn from(row: library::LocationRow) -> Self {
        LocationRow {
            source_id: row.source_id,
            source_kind: row.source_kind.into(),
            uri: row.uri,
            size: row.size,
            mtime: row.mtime,
        }
    }
}

impl From<library::ArtistRow> for ArtistRow {
    fn from(row: library::ArtistRow) -> Self {
        ArtistRow {
            name: row.name,
            album_count: row.album_count,
            track_count: row.track_count,
        }
    }
}

impl From<library::AlbumRow> for AlbumRow {
    fn from(row: library::AlbumRow) -> Self {
        AlbumRow {
            title: row.title,
            year: row.year,
            track_count: row.track_count,
            duration_ms: row.duration_ms,
        }
    }
}

impl From<library::SourceRow> for SourceRow {
    fn from(row: library::SourceRow) -> Self {
        SourceRow {
            id: row.id,
            kind: row.kind.into(),
            root: row.root,
            added_at: row.added_at,
        }
    }
}

/// The newest database schema this version opens. A database with a newer
/// one (SQLite's `user_version`) can't be imported.
#[uniffi::export]
pub fn schema_version() -> u32 {
    library::schema_version()
}

/// Opens (or creates) the library database at `db_path`. One made by a newer
/// version is refused, with `Database`, and stays as it was.
#[uniffi::export]
pub fn open_library(db_path: String) -> Result<Arc<LibraryIndex>> {
    Ok(Arc::new(LibraryIndex {
        inner: CoreLibrary::open(&db_path)?,
    }))
}

#[derive(uniffi::Object)]
pub struct LibraryIndex {
    inner: CoreLibrary,
}

impl LibraryIndex {
    /// Not part of the uniffi-exported API (an `Arc<Mutex<Connection>>`
    /// isn't FFI-safe): used only within `core-ffi`, by
    /// `playlist::open_playlist_store`, to share this `Library`'s
    /// connection with a `SqlitePlaylistStore` -- see that module's doc.
    pub(crate) fn shared_connection(
        &self,
    ) -> std::sync::Arc<std::sync::Mutex<rusqlite::Connection>> {
        self.inner.shared_connection()
    }
}

#[uniffi::export]
impl LibraryIndex {
    /// Adds a source without scanning it; if it is already there, nothing
    /// changes.
    pub fn add_source(&self, source: SourceDescriptor) -> Result<SourceRow> {
        let row = self.inner.add_source(library::SourceDescriptor {
            kind: source.kind.into(),
            root: source.root,
        })?;
        Ok(row.into())
    }

    pub fn begin_scan(&self, source: SourceDescriptor) -> Result<ScanId> {
        let scan = self.inner.begin_scan(library::SourceDescriptor {
            kind: source.kind.into(),
            root: source.root,
        })?;
        Ok(ScanId {
            source_id: scan.source_id,
            scan_seq: scan.scan_seq,
        })
    }

    pub fn upsert_batch(&self, scan: ScanId, tracks: Vec<ScannedTrack>) -> Result<()> {
        let scan = library::ScanId {
            source_id: scan.source_id,
            scan_seq: scan.scan_seq,
        };
        let tracks = tracks.into_iter().map(Into::into).collect();
        self.inner.upsert_batch(&scan, tracks)?;
        Ok(())
    }

    pub fn finish_scan(&self, scan: ScanId) -> Result<ScanSummary> {
        let scan = library::ScanId {
            source_id: scan.source_id,
            scan_seq: scan.scan_seq,
        };
        let summary = self.inner.finish_scan(scan)?;
        Ok(ScanSummary {
            added: summary.added,
            updated: summary.updated,
            removed: summary.removed,
            relinked: summary.relinked,
            doubtful: summary.doubtful,
        })
    }

    /// Every file of a source, by uri.
    pub fn files(&self, source_id: String) -> Result<Vec<FileRow>> {
        let files = self.inner.files(&source_id)?;
        Ok(files.into_iter().map(Into::into).collect())
    }

    /// Files of a source to read in full for `add_file_details`, at most
    /// `limit`: first those that playlists, the queue or the history need.
    pub fn files_needing_details(&self, source_id: String, limit: u32) -> Result<Vec<FileRow>> {
        let files = self.inner.files_needing_details(&source_id, limit)?;
        Ok(files.into_iter().map(Into::into).collect())
    }

    /// Stores what was found by reading files, during a scan or not. Returns
    /// how many playlist items got their track back with it.
    pub fn add_file_details(&self, source_id: String, files: Vec<FileDetails>) -> Result<u32> {
        let files = files.into_iter().map(Into::into).collect();
        Ok(self.inner.add_file_details(&source_id, files)?)
    }

    /// Everything that is missing: first what the queue and the playlists
    /// have now.
    pub fn missing_tracks(&self) -> Result<Vec<MissingTrack>> {
        let tracks = self.inner.missing_tracks()?;
        Ok(tracks.into_iter().map(Into::into).collect())
    }

    /// What may be the track of an item, by its `identity_id`, the most
    /// likely first.
    pub fn relink_candidates(&self, identity_id: String) -> Result<Vec<RelinkCandidate>> {
        let found = self.inner.relink_candidates(&identity_id)?;
        Ok(found.into_iter().map(Into::into).collect())
    }

    /// Makes every item and play of an identity be of `recording_id`, which
    /// may be any recording; it can be done again. Returns how many playlist
    /// items, in every commit.
    pub fn relink(&self, identity_id: String, recording_id: String) -> Result<u32> {
        Ok(self.inner.relink(&identity_id, &recording_id)?)
    }

    /// The tracks that have every word of `query`, whole or not, in the
    /// title, artist, album or album artist, whatever the case and accents.
    pub fn search(&self, query: String, limit: u32, offset: u32) -> Result<SearchResult> {
        let result = self.inner.search(&query, limit, offset)?;
        Ok(SearchResult {
            total: result.total,
            tracks: result.tracks.into_iter().map(Into::into).collect(),
        })
    }

    pub fn artists(&self) -> Result<Vec<ArtistRow>> {
        Ok(self.inner.artists()?.into_iter().map(Into::into).collect())
    }

    pub fn albums(&self, artist: String) -> Result<Vec<AlbumRow>> {
        Ok(self
            .inner
            .albums(&artist)?
            .into_iter()
            .map(Into::into)
            .collect())
    }

    pub fn tracks(&self, artist: String, album: Option<String>) -> Result<Vec<TrackRow>> {
        Ok(self
            .inner
            .tracks(&artist, album.as_deref())?
            .into_iter()
            .map(Into::into)
            .collect())
    }

    pub fn track(&self, id: String) -> Result<Option<TrackRow>> {
        Ok(self.inner.track(&id)?.map(Into::into))
    }

    pub fn locations(&self, recording_id: String) -> Result<Vec<LocationRow>> {
        Ok(self
            .inner
            .locations(&recording_id)?
            .into_iter()
            .map(Into::into)
            .collect())
    }

    pub fn sources(&self) -> Result<Vec<SourceRow>> {
        Ok(self.inner.sources()?.into_iter().map(Into::into).collect())
    }

    pub fn remove_source(&self, id: String) -> Result<()> {
        self.inner.remove_source(&id)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::playlist::open_playlist_store;

    fn file(uri: &str, title: &str) -> ScannedTrack {
        ScannedTrack {
            uri: uri.to_string(),
            title: title.to_string(),
            artist: Some("Lia Prado".to_string()),
            album: None,
            album_artist: None,
            track_no: None,
            disc_no: None,
            year: None,
            duration_ms: Some(200_000),
            codec: None,
            bitrate: None,
            sample_rate: None,
            size: Some(1),
            mtime: Some(1),
            mbid: None,
            path: Some(format!("Music/{title}.flac")),
            audio_hash: None,
            genres: Some(vec!["MPB".to_string()]),
        }
    }

    #[test]
    fn a_missing_track_is_found_and_relinked_across_the_ffi() {
        let library = open_library(":memory:".to_string()).unwrap();
        let store = open_playlist_store(library.clone());
        let phone = || SourceDescriptor {
            kind: SourceKind::MediaStore,
            root: "external".to_string(),
        };
        let source = library.add_source(phone()).unwrap();
        let scan = |files: Vec<ScannedTrack>| {
            let scan = library.begin_scan(phone()).unwrap();
            library.upsert_batch(scan.clone(), files).unwrap();
            library.finish_scan(scan).unwrap()
        };
        scan(vec![file("content://1", "Farol")]);

        let found = library.search("FAROL lia".to_string(), 10, 0).unwrap();
        assert_eq!((found.total, found.tracks.len()), (1, 1));
        assert_eq!(found.tracks[0].genres, ["MPB"]);
        store
            .worktree_replace(vec![found.tracks[0].id.clone()])
            .unwrap();

        let files = library
            .files_needing_details(source.id.clone(), 10)
            .unwrap();
        assert_eq!(files, library.files(source.id.clone()).unwrap());
        assert_eq!(files[0].path.as_deref(), Some("Music/Farol.flac"));
        let details = FileDetails {
            uri: files[0].uri.clone(),
            size: files[0].size,
            mtime: files[0].mtime,
            audio_hash: Some("a1:11".to_string()),
            mbid: None,
            genres: None,
        };
        let relinked = library.add_file_details(source.id.clone(), vec![details]);
        assert_eq!(relinked, Ok(0));
        let file_now = &library.files(source.id).unwrap()[0];
        assert!(file_now.has_details);
        assert_eq!(file_now.audio_hash.as_deref(), Some("a1:11"));

        let summary = scan(vec![
            file("content://2", "Farol"),
            file("content://3", "Farol"),
        ]);
        assert_eq!((summary.relinked, summary.doubtful), (0, 1));
        let missing = library.missing_tracks().unwrap();
        let item = &store.worktree().unwrap().items[0];
        assert_eq!(item.identity_id.as_ref(), Some(&missing[0].identity_id));
        assert_eq!((missing[0].in_queue, missing[0].candidates), (true, 2));

        let identity = missing[0].identity_id.clone();
        let candidates = library.relink_candidates(identity.clone()).unwrap();
        assert_eq!(candidates[0].reason, RelinkReason::Tags);
        let chosen = candidates[1].track.id.clone();
        library.relink(identity, chosen.clone()).unwrap();
        assert_eq!(
            store.worktree().unwrap().items[0].recording_id,
            Some(chosen)
        );
        assert!(library.missing_tracks().unwrap().is_empty());
        assert!(schema_version() >= 5);
    }
}
