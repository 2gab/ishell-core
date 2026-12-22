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
            path: None,
            audio_hash: None,
            genres: None,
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
            added_at: row.added_at,
            updated_at: row.updated_at,
            uri: row.uri,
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

/// Opens (or creates) the library database at `db_path`.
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
