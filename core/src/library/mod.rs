// SPDX-License-Identifier: GPL-3.0-or-later

//! The on-device music library index: the Android side scans files
//! (MediaStore and SAF trees) and hands what it found to [`Library`], which
//! indexes it into the app's single SQLite database and answers ranger-style
//! browse queries (artists -> albums -> tracks). This module is pure Rust —
//! no `uniffi` — so the desktop TUI can depend on it directly later; the
//! `uniffi` wrapper lives in `core-ffi`.
//!
//! Identity note (see `ishell-android`'s `docs/adr/0002-identity-vs-sources.md`): a
//! [`Recording`]'s `id` is a ULID generated locally the first time this
//! device sees it, and never leaves the device. This module does not yet
//! implement the fingerprint/MBID resolution described in `docs/core.md`
//! section 2 — that is a later task. The one piece of cross-source dedup it
//! *does* do is narrower, purely local, and deliberately conservative: when
//! [`Library::upsert_batch`] sees a brand new URI, it only even attempts to
//! match it against an existing recording when the scanned track has a
//! title, an album, and an artist-or-album_artist that are all present and
//! non-empty after normalization — untagged or sparsely tagged tracks are
//! never deduped (NULL never matches NULL) and always get their own
//! recording. When those are present, a match additionally requires: the
//! candidate recording has no location already in the *same* source (dedup
//! is cross-source only); both sides have a `duration_ms` and they're within
//! 2 seconds of each other (missing duration on either side means no
//! dedup); and, if both sides have an MBID, it's equal (equal MBIDs confirm
//! a match, different MBIDs veto one even if everything else lines up). When
//! all of that holds, e.g. the same album indexed via both MediaStore and a
//! SAF tree, the new location attaches to the existing recording instead of
//! creating a duplicate, so it ends up as one recording with two locations.
//! That is a convenience for this device's own index, not the portable
//! `RecordingRef` identity resolution that scrobbles/playlists will need
//! across devices and accounts.

mod migrations;

use crate::identity::{self, Change, Traits, agree, clean_id};
use crate::normalize;
use crate::ulid;

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};

use rusqlite::{Connection, OptionalExtension, Row};

/// Errors from any `Library` operation. Wraps `rusqlite::Error` behind this
/// module's own type so callers (including `core-ffi`) never need to know
/// this is backed by SQLite.
#[derive(Debug)]
pub enum LibraryError {
    Database(String),
    UnknownScan,
}

impl fmt::Display for LibraryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LibraryError::Database(message) => write!(f, "library database error: {message}"),
            LibraryError::UnknownScan => {
                write!(
                    f,
                    "scan id was not returned by begin_scan on this Library, or was already finished"
                )
            }
        }
    }
}

impl std::error::Error for LibraryError {}

impl From<rusqlite::Error> for LibraryError {
    fn from(error: rusqlite::Error) -> Self {
        LibraryError::Database(error.to_string())
    }
}

type Result<T> = std::result::Result<T, LibraryError>;

pub use crate::identity::RelinkReason;

/// A track that playlists, the queue or the history refer to and that is not
/// in the library, for [`Library::missing_tracks`].
#[derive(Debug, Clone, PartialEq)]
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
    /// How many [`Library::relink_candidates`] it has.
    pub candidates: u32,
}

/// A page of what [`Library::search`] found.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SearchResult {
    /// How many there are in all pages.
    pub total: u32,
    pub tracks: Vec<TrackRow>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RelinkCandidate {
    pub track: TrackRow,
    pub reason: RelinkReason,
}

/// The newest database schema this version reads, and the one it writes: for
/// apps to tell whether they can import a database.
pub fn schema_version() -> u32 {
    migrations::SCHEMA_VERSION
}

/// Where a scanned file was found. Mirrors `source.kind` in the schema as
/// text (`mediastore`/`saf_tree`/`file`) rather than a SQL `CHECK`
/// constraint, so a future kind doesn't need a migration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    MediaStore,
    SafTree,
    File,
}

impl SourceKind {
    pub(crate) fn as_db_str(self) -> &'static str {
        match self {
            SourceKind::MediaStore => "mediastore",
            SourceKind::SafTree => "saf_tree",
            SourceKind::File => "file",
        }
    }

    fn from_db_str(value: &str) -> Self {
        match value {
            "mediastore" => SourceKind::MediaStore,
            "saf_tree" => SourceKind::SafTree,
            _ => SourceKind::File,
        }
    }
}

/// Identifies a source to scan, before it necessarily exists in the
/// database — `Library::begin_scan` finds-or-creates the matching `source`
/// row by `(kind, root)`.
#[derive(Debug, Clone)]
pub struct SourceDescriptor {
    pub kind: SourceKind,
    pub root: String,
}

#[derive(Debug, Clone)]
pub struct SourceRow {
    pub id: String,
    pub kind: SourceKind,
    pub root: String,
    pub added_at: i64,
}

/// A scan in progress against one source. Opaque to callers beyond passing
/// it to `upsert_batch`/`finish_scan`; `source_id`/`scan_seq` are public only
/// because `core-ffi` needs them to define its own mirrored uniffi record.
#[derive(Debug, Clone)]
pub struct ScanId {
    pub source_id: String,
    pub scan_seq: i64,
}

#[derive(Debug, Default, Clone, Copy)]
struct ScanCounters {
    added: u32,
    updated: u32,
    /// Recordings replaced by another at the same uri; the others are only
    /// known at the end.
    removed: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanSummary {
    pub added: u32,
    pub updated: u32,
    pub removed: u32,
    /// How many playlist items got their track back because this scan found
    /// it: every item of the queue and of every commit that has it counts,
    /// so one track may count many times.
    pub relinked: u32,
    /// How many tracks missing from the queue or from a playlist have
    /// candidates, but none certain enough to be chosen without the user.
    pub doubtful: u32,
}

/// One file as reported by the Android-side scanner for a given source. Not
/// yet a `Recording` — `upsert_batch` decides whether it is a new recording,
/// an update to an existing one, or an unchanged re-scan.
#[derive(Debug, Clone, Default)]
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
    /// Where the file is, for people and for telling files apart, when `uri`
    /// doesn't say it (MediaStore).
    pub path: Option<String>,
    /// See [`FileDetails::audio_hash`]. If it isn't known during the scan, it
    /// can come later.
    pub audio_hash: Option<String>,
    /// In the order of the tag, one by one. `None` if the scanner didn't
    /// look, which is not the same as there being none.
    pub genres: Option<Vec<String>>,
}

/// A file of a source, for [`Library::files`] and
/// [`Library::files_needing_details`].
#[derive(Debug, Clone, PartialEq)]
pub struct FileRow {
    pub recording_id: String,
    /// Of the recording.
    pub title: String,
    pub uri: String,
    pub path: Option<String>,
    pub size: Option<i64>,
    pub mtime: Option<i64>,
    pub audio_hash: Option<String>,
    /// Whether the app already told what [`FileDetails`] has, for the file
    /// as it is now.
    pub has_details: bool,
}

/// What can only be known by reading a whole file, which is too slow for a
/// scan. See [`Library::add_file_details`].
#[derive(Debug, Clone, Default)]
pub struct FileDetails {
    pub uri: String,
    /// The file that was read: if it is not the one in the library any more,
    /// the details are ignored.
    pub size: Option<i64>,
    pub mtime: Option<i64>,
    /// Of the audio without the tags, as `docs/adr/0002-track-identity.md`
    /// defines it. `None` if there is no way to calculate it: the app is not
    /// asked again until the file changes.
    pub audio_hash: Option<String>,
    /// `None` leaves the one that is known.
    pub mbid: Option<String>,
    /// `None` leaves those that are known.
    pub genres: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ArtistRow {
    pub name: String,
    pub album_count: u32,
    pub track_count: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AlbumRow {
    pub title: Option<String>,
    pub year: Option<i64>,
    pub track_count: u32,
    pub duration_ms: i64,
}

#[derive(Debug, Clone, PartialEq)]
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
    /// The preferred location's URI — see [`PREFERRED_LOCATION_ORDER_BY`] for
    /// which one that is when a recording has more than one. A recording
    /// always has at least one location (rows with zero are deleted by
    /// `finish_scan`/`remove_source`), so this is never absent.
    pub uri: String,
}

/// One place a recording's file was found (one source contributes at most
/// one location per recording, but a recording can have several across
/// sources — see the `location` table doc in `migrations/0001_init.sql`).
#[derive(Debug, Clone, PartialEq)]
pub struct LocationRow {
    pub source_id: String,
    pub source_kind: SourceKind,
    pub uri: String,
    pub size: Option<i64>,
    pub mtime: Option<i64>,
}

/// Picks, among a recording's locations, the one the UI should play/read
/// from: the one seen in the most recent scan (highest `last_seen_scan` —
/// each source bumps its own counter on every `begin_scan`, so this is a
/// per-source "most recently confirmed present" signal); ties (e.g. two
/// sources each freshly scanned once) break by source kind, preferring
/// `mediastore` over `saf_tree` over `file`, since MediaStore is the default
/// source (ADR 0006 level 1). Used both by `locations()` (first row) and by
/// the `uri` column of `tracks()`/`track()`.
pub(crate) const PREFERRED_LOCATION_ORDER_BY: &str = "ORDER BY l.last_seen_scan DESC, \
     CASE s.kind WHEN 'mediastore' THEN 0 WHEN 'saf_tree' THEN 1 ELSE 2 END";

/// Between the genres of a row of [`track_select`]: no tag has it, since
/// [`set_genres`] leaves out control characters.
const GENRE_SEPARATOR: char = '\u{1f}';

/// Selects recordings, `r`, with what [`track_row_from_sql`] needs.
fn track_select() -> String {
    format!(
        "SELECT r.*,
                (SELECT l.uri FROM location l JOIN source s ON s.id = l.source_id
                 WHERE l.recording_id = r.id {PREFERRED_LOCATION_ORDER_BY} LIMIT 1) AS uri,
                (SELECT group_concat(g.name, char(31) ORDER BY g.position)
                 FROM recording_genre g WHERE g.recording_id = r.id) AS genres
         FROM recording r"
    )
}

/// Replaces the genres of a recording: trimmed, without repeated ones.
fn set_genres(conn: &Connection, recording_id: &str, genres: &[String]) -> rusqlite::Result<()> {
    conn.execute(
        "DELETE FROM recording_genre WHERE recording_id = ?1",
        [recording_id],
    )?;
    let mut keys: Vec<String> = Vec::new();
    for genre in genres {
        let name = genre.replace(char::is_control, " ");
        let name = name.trim();
        let key = normalize::sort_key(name);
        if key.is_empty() || keys.contains(&key) {
            continue;
        }
        conn.prepare_cached(
            "INSERT INTO recording_genre (recording_id, position, name, name_sort)
             VALUES (?1, ?2, ?3, ?4)",
        )?
        .execute((recording_id, keys.len() as i64, name, &key))?;
        keys.push(key);
    }
    Ok(())
}

fn track_row_from_sql(row: &Row<'_>) -> rusqlite::Result<TrackRow> {
    Ok(TrackRow {
        id: row.get("id")?,
        title: row.get("title")?,
        artist: row.get("artist")?,
        album: row.get("album")?,
        album_artist: row.get("album_artist")?,
        track_no: row.get("track_no")?,
        disc_no: row.get("disc_no")?,
        year: row.get("year")?,
        duration_ms: row.get("duration_ms")?,
        codec: row.get("codec")?,
        bitrate: row.get("bitrate")?,
        sample_rate: row.get("sample_rate")?,
        mbid: row.get("mbid")?,
        genres: row
            .get::<_, Option<String>>("genres")?
            .map(|genres| genres.split(GENRE_SEPARATOR).map(str::to_string).collect())
            .unwrap_or_default(),
        added_at: row.get("added_at")?,
        updated_at: row.get("updated_at")?,
        uri: row.get("uri")?,
    })
}

fn track_by_id(conn: &Connection, id: &str) -> rusqlite::Result<Option<TrackRow>> {
    conn.prepare_cached(&format!("{} WHERE r.id = ?1", track_select()))?
        .query_row([id], track_row_from_sql)
        .optional()
}

fn source_row_from_sql(row: &Row<'_>) -> rusqlite::Result<SourceRow> {
    Ok(SourceRow {
        id: row.get(0)?,
        kind: SourceKind::from_db_str(&row.get::<_, String>(1)?),
        root: row.get(2)?,
        added_at: row.get(3)?,
    })
}

const FILE_SELECT: &str = "SELECT l.recording_id, r.title, l.uri, l.path, l.size, l.mtime, \
     l.audio_hash, l.details_at IS NOT NULL AS has_details \
     FROM location l JOIN recording r ON r.id = l.recording_id";

fn file_row_from_sql(row: &Row<'_>) -> rusqlite::Result<FileRow> {
    Ok(FileRow {
        recording_id: row.get("recording_id")?,
        title: row.get("title")?,
        uri: row.get("uri")?,
        path: row.get("path")?,
        size: row.get("size")?,
        mtime: row.get("mtime")?,
        audio_hash: row.get("audio_hash")?,
        has_details: row.get("has_details")?,
    })
}

/// "Unknown artist", the fallback used when a recording has neither
/// `album_artist` nor `artist` tagged.
const UNKNOWN_ARTIST: &str = "unknown artist";

fn effective_artist(album_artist: &Option<String>, artist: &Option<String>) -> String {
    album_artist
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| artist.as_deref().filter(|value| !value.trim().is_empty()))
        .unwrap_or(UNKNOWN_ARTIST)
        .to_string()
}

use crate::now_unix_ms;

/// The on-device library database: one SQLite file, one shared, protected
/// connection. `&self` methods lock internally, so `Library` is safe to
/// share (e.g. as an `Arc<Library>` across uniffi's FFI boundary) and call
/// from multiple threads concurrently; calls simply queue behind the lock
/// rather than racing. The connection is reference-counted (see
/// [`Library::shared_connection`]) so other modules that read/write the same
/// database file -- today, [`crate::playlist::SqlitePlaylistStore`], which
/// joins against the `recording` table -- use this same connection instead
/// of opening a second one.
pub struct Library {
    conn: Arc<Mutex<Connection>>,
    active_scans: Mutex<HashMap<(String, i64), ScanCounters>>,
}

impl Library {
    /// Opens (creating if needed) the library database at `db_path`,
    /// enabling WAL journaling and foreign key enforcement, and applying any
    /// pending schema migrations.
    ///
    /// A database made by a newer version is refused, and left untouched:
    /// this one would write to it without knowing what the new parts need.
    pub fn open(db_path: &str) -> Result<Self> {
        let conn = Connection::open(db_path)?;
        let version = migrations::version_of(&conn)?;
        if version > i64::from(schema_version()) {
            return Err(LibraryError::Database(format!(
                "schema {version} is newer than {}, the last one this version knows",
                schema_version()
            )));
        }
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))?;
        migrations::apply(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            active_scans: Mutex::new(HashMap::new()),
        })
    }

    /// The `Arc` behind this `Library`'s connection, for other in-process
    /// modules that need to read/write the same database -- see the struct
    /// doc. Not meant for `core-ffi` to hand out raw SQL access; it exists
    /// only so sibling modules in `core` can share one connection.
    pub fn shared_connection(&self) -> Arc<Mutex<Connection>> {
        self.conn.clone()
    }

    /// Adds a source without scanning it; if it is already there, nothing
    /// changes.
    pub fn add_source(&self, source: SourceDescriptor) -> Result<SourceRow> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO source (id, kind, root, added_at, scan_seq) VALUES (?1, ?2, ?3, ?4, 0)
             ON CONFLICT (kind, root) DO NOTHING",
            (
                ulid::new_ulid(),
                source.kind.as_db_str(),
                &source.root,
                now_unix_ms(),
            ),
        )?;
        let row = conn.query_row(
            "SELECT id, kind, root, added_at FROM source WHERE kind = ?1 AND root = ?2",
            (source.kind.as_db_str(), &source.root),
            source_row_from_sql,
        )?;
        Ok(row)
    }

    pub fn begin_scan(&self, source: SourceDescriptor) -> Result<ScanId> {
        let conn = self.conn.lock().unwrap();
        let now = now_unix_ms();

        conn.execute(
            "INSERT INTO source (id, kind, root, added_at, scan_seq)
             VALUES (?1, ?2, ?3, ?4, 1)
             ON CONFLICT (kind, root) DO UPDATE SET scan_seq = scan_seq + 1",
            (ulid::new_ulid(), source.kind.as_db_str(), &source.root, now),
        )?;

        let (source_id, scan_seq) = conn.query_row(
            "SELECT id, scan_seq FROM source WHERE kind = ?1 AND root = ?2",
            (source.kind.as_db_str(), &source.root),
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
        )?;

        self.active_scans
            .lock()
            .unwrap()
            .insert((source_id.clone(), scan_seq), ScanCounters::default());

        Ok(ScanId {
            source_id,
            scan_seq,
        })
    }

    pub fn upsert_batch(&self, scan: &ScanId, tracks: Vec<ScannedTrack>) -> Result<()> {
        let mut counters = {
            let scans = self.active_scans.lock().unwrap();
            *scans
                .get(&(scan.source_id.clone(), scan.scan_seq))
                .ok_or(LibraryError::UnknownScan)?
        };

        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;
        let now = now_unix_ms();

        for track in tracks {
            upsert_one(&tx, scan, &track, now, &mut counters)?;
        }

        tx.commit()?;
        self.active_scans
            .lock()
            .unwrap()
            .insert((scan.source_id.clone(), scan.scan_seq), counters);
        Ok(())
    }

    pub fn finish_scan(&self, scan: ScanId) -> Result<ScanSummary> {
        let counters = self
            .active_scans
            .lock()
            .unwrap()
            .remove(&(scan.source_id.clone(), scan.scan_seq))
            .ok_or(LibraryError::UnknownScan)?;

        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;

        // What goes away now is remembered as it last was.
        identity::refresh(
            &tx,
            "SELECT recording_id FROM location WHERE source_id = ?1 AND last_seen_scan != ?2",
            (&scan.source_id, scan.scan_seq),
        )?;
        tx.execute(
            "DELETE FROM location WHERE source_id = ?1 AND last_seen_scan != ?2",
            (&scan.source_id, scan.scan_seq),
        )?;

        let removed = tx.execute(
            "DELETE FROM recording
             WHERE id NOT IN (SELECT DISTINCT recording_id FROM location)",
            [],
        )? as u32;

        // Now that this scan has settled which recordings exist, some of the
        // tracks that had gone may be back.
        let outcome = identity::relink_missing(&tx)?;

        tx.commit()?;

        Ok(ScanSummary {
            added: counters.added,
            updated: counters.updated,
            removed: counters.removed + removed,
            relinked: outcome.relinked,
            doubtful: outcome.doubtful,
        })
    }

    /// Every file of a source, by uri. Empty if there is no such source.
    pub fn files(&self, source_id: &str) -> Result<Vec<FileRow>> {
        let conn = self.conn.lock().unwrap();
        let rows = conn
            .prepare(&format!(
                "{FILE_SELECT} WHERE l.source_id = ?1 ORDER BY l.uri"
            ))?
            .query_map([source_id], file_row_from_sql)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Files of a source whose [`FileDetails`] are still missing, at most
    /// `limit`: first those that playlists, the queue or the history need.
    pub fn files_needing_details(&self, source_id: &str, limit: u32) -> Result<Vec<FileRow>> {
        let conn = self.conn.lock().unwrap();
        let rows = conn
            .prepare(&format!(
                "{FILE_SELECT} WHERE l.source_id = ?1 AND l.details_at IS NULL
                 ORDER BY EXISTS (
                     SELECT 1 FROM track_identity WHERE recording_id = l.recording_id
                 ) DESC, l.uri LIMIT ?2"
            ))?
            .query_map((source_id, limit), file_row_from_sql)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Stores what the app found out by reading files, during a scan or not,
    /// and looks for missing tracks with it. Returns how many playlist items
    /// got their track back, counted as in [`ScanSummary::relinked`].
    pub fn add_file_details(&self, source_id: &str, files: Vec<FileDetails>) -> Result<u32> {
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;
        let now = now_unix_ms();
        for file in files {
            let recording_id: Option<String> = tx
                .query_row(
                    "UPDATE location SET audio_hash = ?1, details_at = ?2
                     WHERE source_id = ?3 AND uri = ?4 AND size IS ?5 AND mtime IS ?6
                     RETURNING recording_id",
                    (
                        clean_id(file.audio_hash.as_deref()),
                        now,
                        source_id,
                        &file.uri,
                        file.size,
                        file.mtime,
                    ),
                    |row| row.get(0),
                )
                .optional()?;
            let Some(recording_id) = recording_id else {
                continue;
            };
            tx.execute(
                "UPDATE recording SET mbid = COALESCE(?1, mbid) WHERE id = ?2",
                (clean_id(file.mbid.as_deref()), &recording_id),
            )?;
            if let Some(genres) = &file.genres {
                set_genres(&tx, &recording_id, genres)?;
            }
        }
        let outcome = identity::relink_missing(&tx)?;
        tx.commit()?;
        Ok(outcome.relinked)
    }

    /// Everything that is missing: first what the queue and the playlists
    /// have now, by title, then what is only in older commits or in the
    /// history.
    pub fn missing_tracks(&self) -> Result<Vec<MissingTrack>> {
        let conn = self.conn.lock().unwrap();
        let candidates = identity::candidate_counts(&conn)?;
        let mut tracks = conn
            .prepare(
                "WITH queued AS (
                    SELECT DISTINCT identity_id FROM worktree_item WHERE recording_id IS NULL
                 ), listed AS (
                    SELECT i.identity_id, COUNT(DISTINCT p.id) AS playlists
                    FROM playlist p JOIN playlist_commit_item i ON i.commit_id = p.head_commit_id
                    WHERE i.recording_id IS NULL GROUP BY i.identity_id
                 ), played AS (
                    SELECT identity_id, COUNT(*) AS plays FROM play
                    WHERE recording_id IS NULL GROUP BY identity_id
                 ), committed AS (
                    SELECT DISTINCT identity_id FROM playlist_commit_item
                    WHERE recording_id IS NULL
                 )
                 SELECT t.id, t.title, COALESCE(t.artist, t.album_artist) AS artist, t.album,
                        t.duration_ms, COALESCE(t.path, t.uri) AS place,
                        queued.identity_id IS NOT NULL AS in_queue,
                        COALESCE(playlists, 0) AS playlists, COALESCE(plays, 0) AS plays
                 FROM track_identity t
                 LEFT JOIN queued ON queued.identity_id = t.id
                 LEFT JOIN listed ON listed.identity_id = t.id
                 LEFT JOIN played ON played.identity_id = t.id
                 LEFT JOIN committed ON committed.identity_id = t.id
                 WHERE t.recording_id IS NULL
                   AND COALESCE(queued.identity_id, listed.identity_id, played.identity_id,
                                committed.identity_id) IS NOT NULL",
            )?
            .query_map([], |row| {
                let identity_id: String = row.get("id")?;
                Ok(MissingTrack {
                    title: row.get("title")?,
                    artist: row.get("artist")?,
                    album: row.get("album")?,
                    duration_ms: row.get("duration_ms")?,
                    place: row.get("place")?,
                    in_queue: row.get("in_queue")?,
                    playlists: row.get("playlists")?,
                    plays: row.get("plays")?,
                    candidates: candidates.get(&identity_id).copied().unwrap_or(0),
                    identity_id,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        tracks.sort_by_cached_key(|track| {
            let only_past = !track.in_queue && track.playlists == 0;
            let title = normalize::sort_key(&track.title);
            (only_past, title, track.identity_id.clone())
        });
        Ok(tracks)
    }

    /// What in the library may be the track of an item
    /// ([`crate::playlist::ItemRow::identity_id`]), the most likely first.
    /// Empty if nothing is, or if there is no such identity.
    pub fn relink_candidates(&self, identity_id: &str) -> Result<Vec<RelinkCandidate>> {
        let conn = self.conn.lock().unwrap();
        let mut found = Vec::new();
        for (id, reason) in identity::candidates(&conn, identity_id)?.unwrap_or_default() {
            if let Some(track) = track_by_id(&conn, &id)? {
                found.push(RelinkCandidate { track, reason });
            }
        }
        Ok(found)
    }

    /// Makes every item and play of an identity be of `recording_id`, in
    /// every commit, without making a new one. Any recording will do, not
    /// only a candidate, and it can be done again if it was the wrong one.
    /// Returns how many playlist items, counted as in
    /// [`ScanSummary::relinked`].
    pub fn relink(&self, identity_id: &str, recording_id: &str) -> Result<u32> {
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;
        if track_by_id(&tx, recording_id)?.is_none() {
            return Err(LibraryError::Database("no such recording".to_string()));
        }
        let rows = identity::relink(&tx, identity_id, recording_id)?
            .ok_or_else(|| LibraryError::Database("no such track identity".to_string()))?;
        tx.commit()?;
        Ok(rows)
    }

    pub fn artists(&self) -> Result<Vec<ArtistRow>> {
        let conn = self.conn.lock().unwrap();
        let mut statement = conn.prepare(
            "SELECT MIN(effective_artist) AS name,
                    COUNT(DISTINCT CASE WHEN album_sort IS NOT NULL THEN album_sort END) AS album_count,
                    COUNT(*) AS track_count
             FROM recording
             GROUP BY effective_artist_sort
             ORDER BY effective_artist_sort",
        )?;
        let rows = statement
            .query_map([], |row| {
                Ok(ArtistRow {
                    name: row.get("name")?,
                    album_count: row.get("album_count")?,
                    track_count: row.get("track_count")?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn albums(&self, artist: &str) -> Result<Vec<AlbumRow>> {
        let conn = self.conn.lock().unwrap();
        let mut statement = conn.prepare(
            "SELECT MIN(album) AS title,
                    MAX(year) AS year,
                    COUNT(*) AS track_count,
                    SUM(COALESCE(duration_ms, 0)) AS duration_ms
             FROM recording
             WHERE effective_artist_sort = ?1
             GROUP BY album_sort
             ORDER BY album_sort",
        )?;
        let rows = statement
            .query_map([normalize::sort_key(artist)], |row| {
                Ok(AlbumRow {
                    title: row.get("title")?,
                    year: row.get("year")?,
                    track_count: row.get("track_count")?,
                    duration_ms: row.get("duration_ms")?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn tracks(&self, artist: &str, album: Option<&str>) -> Result<Vec<TrackRow>> {
        let conn = self.conn.lock().unwrap();
        let artist_sort = normalize::sort_key(artist);
        let album_sort = album.map(normalize::sort_key);

        let mut statement = conn.prepare(&format!(
            "{} WHERE r.effective_artist_sort = ?1 AND r.album_sort IS ?2
             ORDER BY r.disc_no, r.track_no, r.title_sort",
            track_select()
        ))?;
        let rows = statement
            .query_map((artist_sort, album_sort), track_row_from_sql)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// The tracks that have every word of `query`, whole or not, in the
    /// title, artist, album or album artist, in any order and whatever the
    /// case and accents. By artist, album and number; `offset` skips the
    /// ones of the previous pages. Nothing is found by no words.
    pub fn search(&self, query: &str, limit: u32, offset: u32) -> Result<SearchResult> {
        let query = normalize::fold(query);
        let words: Vec<&str> = query.split_whitespace().collect();
        if words.is_empty() {
            return Ok(SearchResult::default());
        }
        let conn = self.conn.lock().unwrap();
        // SQLite can't fold accents, and an index of folded text would have
        // to be kept up to date: reading every title is quick enough.
        let mut statement = conn.prepare(
            "SELECT id, title, artist, album, album_artist FROM recording
             ORDER BY effective_artist_sort, album_sort, disc_no, track_no, title_sort, id",
        )?;
        let mut rows = statement.query([])?;
        let mut found = Vec::new();
        while let Some(row) = rows.next()? {
            let mut text = String::new();
            for column in 1..=4 {
                // No word goes from one field to the next.
                if let Some(field) = row.get::<_, Option<String>>(column)? {
                    text.push_str(&normalize::fold(&field));
                    text.push('\n');
                }
            }
            if words.iter().all(|word| text.contains(word)) {
                found.push(row.get::<_, String>(0)?);
            }
        }
        let page = found.iter().skip(offset as usize).take(limit as usize);
        let tracks = page.filter_map(|id| track_by_id(&conn, id).transpose());
        Ok(SearchResult {
            total: found.len() as u32,
            tracks: tracks.collect::<rusqlite::Result<_>>()?,
        })
    }

    pub fn track(&self, id: &str) -> Result<Option<TrackRow>> {
        let conn = self.conn.lock().unwrap();
        Ok(track_by_id(&conn, id)?)
    }

    /// All of a recording's locations, preferred one first (see
    /// [`PREFERRED_LOCATION_ORDER_BY`]) — the same ordering `tracks()`/
    /// `track()` use to pick their single `uri` column, exposed in full so
    /// callers can show every source a recording was found in.
    pub fn locations(&self, recording_id: &str) -> Result<Vec<LocationRow>> {
        let conn = self.conn.lock().unwrap();
        let mut statement = conn.prepare(&format!(
            "SELECT l.source_id, s.kind, l.uri, l.size, l.mtime
             FROM location l JOIN source s ON s.id = l.source_id
             WHERE l.recording_id = ?1
             {PREFERRED_LOCATION_ORDER_BY}"
        ))?;
        let rows = statement
            .query_map([recording_id], |row| {
                Ok(LocationRow {
                    source_id: row.get(0)?,
                    source_kind: SourceKind::from_db_str(&row.get::<_, String>(1)?),
                    uri: row.get(2)?,
                    size: row.get(3)?,
                    mtime: row.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn sources(&self) -> Result<Vec<SourceRow>> {
        let conn = self.conn.lock().unwrap();
        let mut statement =
            conn.prepare("SELECT id, kind, root, added_at FROM source ORDER BY added_at")?;
        let rows = statement
            .query_map([], source_row_from_sql)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Removes a source and every location it owns (`ON DELETE CASCADE`),
    /// then removes any recording left with zero remaining locations.
    pub fn remove_source(&self, id: &str) -> Result<()> {
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;
        identity::refresh(
            &tx,
            "SELECT recording_id FROM location WHERE source_id = ?1",
            [id],
        )?;
        tx.execute("DELETE FROM source WHERE id = ?1", [id])?;
        tx.execute(
            "DELETE FROM recording WHERE id NOT IN (SELECT DISTINCT recording_id FROM location)",
            [],
        )?;
        // Another source may have the same music.
        identity::relink_missing(&tx)?;
        tx.commit()?;
        Ok(())
    }
}

/// Finds an existing recording whose normalized metadata exactly matches
/// `track` — the conservative cross-source dedup described in the module
/// doc — so a new location in a different source can attach to it instead
/// of creating a duplicate recording. Callers must only call this once
/// they've verified `title_sort`/`effective_artist_sort`/`album_sort` are
/// all non-empty and `duration_ms` is present; this function assumes that
/// precondition and enforces the rest (different source, duration within
/// 2s, MBID agreement).
#[allow(clippy::too_many_arguments)]
fn find_dedup_match(
    tx: &rusqlite::Transaction<'_>,
    source_id: &str,
    title_sort: &str,
    effective_artist_sort: &str,
    album_sort: &str,
    track_no: Option<i64>,
    disc_no: Option<i64>,
    duration_ms: i64,
    mbid: &Option<String>,
) -> rusqlite::Result<Option<String>> {
    tx.query_row(
        "SELECT id FROM recording
         WHERE title_sort = ?1 AND effective_artist_sort = ?2 AND album_sort = ?3
           AND track_no IS ?4 AND disc_no IS ?5
           AND duration_ms IS NOT NULL AND ABS(duration_ms - ?6) <= 2000
           AND (?7 IS NULL OR mbid IS NULL OR mbid = ?7)
           AND NOT EXISTS (
               SELECT 1 FROM location WHERE recording_id = recording.id AND source_id = ?8
           )
         LIMIT 1",
        (
            title_sort,
            effective_artist_sort,
            album_sort,
            track_no,
            disc_no,
            duration_ms,
            mbid,
            source_id,
        ),
        |row| row.get(0),
    )
    .optional()
}

fn upsert_one(
    tx: &rusqlite::Transaction<'_>,
    scan: &ScanId,
    track: &ScannedTrack,
    now: i64,
    counters: &mut ScanCounters,
) -> rusqlite::Result<()> {
    let existing_location = tx
        .query_row(
            "SELECT recording_id, size, mtime FROM location WHERE source_id = ?1 AND uri = ?2",
            (&scan.source_id, &track.uri),
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<i64>>(1)?,
                    row.get::<_, Option<i64>>(2)?,
                ))
            },
        )
        .optional()?;

    let title_sort = normalize::sort_key(&track.title);
    let artist_sort = track.artist.as_deref().map(normalize::sort_key);
    let album_sort = track.album.as_deref().map(normalize::sort_key);
    let album_artist_sort = track.album_artist.as_deref().map(normalize::sort_key);
    let artist = effective_artist(&track.album_artist, &track.artist);
    let artist_key_sort = normalize::sort_key(&artist);
    let mbid = clean_id(track.mbid.as_deref());
    let audio_hash = clean_id(track.audio_hash.as_deref());
    let has_details = audio_hash.is_some() && track.genres.is_some();
    let details_at = has_details.then_some(now);

    let existing_location = match existing_location {
        Some((recording_id, size, mtime)) if size != track.size || mtime != track.mtime => {
            let known = tx.query_row(
                "SELECT * FROM recording WHERE id = ?1",
                [&recording_id],
                Traits::from_row,
            )?;
            let known_hash: Option<String> = tx.query_row(
                "SELECT audio_hash FROM location WHERE source_id = ?1 AND uri = ?2",
                (&scan.source_id, &track.uri),
                |row| row.get(0),
            )?;
            // Whatever comes next, this is the last that is known of it.
            identity::refresh(tx, "SELECT ?1", [&recording_id])?;
            let same_audio = agree(&known_hash, &audio_hash);
            match known.change_to(&Traits::of_file(track), same_audio) {
                Change::SameTrack => Some((recording_id, size, mtime)),
                Change::Unreadable => {
                    // It stays as it was, size and date included, so that
                    // the next scan reads it again.
                    tx.execute(
                        "UPDATE location SET last_seen_scan = ?1 WHERE source_id = ?2 AND uri = ?3",
                        (scan.scan_seq, &scan.source_id, &track.uri),
                    )?;
                    return Ok(());
                }
                Change::OtherTrack => {
                    tx.execute(
                        "DELETE FROM location WHERE source_id = ?1 AND uri = ?2",
                        (&scan.source_id, &track.uri),
                    )?;
                    counters.removed += tx.execute(
                        "DELETE FROM recording WHERE id = ?1
                         AND id NOT IN (SELECT recording_id FROM location)",
                        [&recording_id],
                    )? as u32;
                    None
                }
            }
        }
        unchanged => unchanged,
    };

    match existing_location {
        Some((_, size, mtime)) if size == track.size && mtime == track.mtime => {
            // Unchanged: just mark it as seen in this scan. The path is new to
            // what was indexed before it was kept.
            tx.execute(
                "UPDATE location SET last_seen_scan = ?1, path = COALESCE(?2, path)
                 WHERE source_id = ?3 AND uri = ?4",
                (scan.scan_seq, &track.path, &scan.source_id, &track.uri),
            )?;
        }
        Some((recording_id, _, _)) => {
            update_recording_metadata(
                tx,
                &recording_id,
                track,
                &title_sort,
                &artist_sort,
                &album_sort,
                &album_artist_sort,
                &artist,
                &artist_key_sort,
                now,
            )?;
            if let Some(genres) = &track.genres {
                set_genres(tx, &recording_id, genres)?;
            }
            tx.execute(
                "UPDATE location SET size = ?1, mtime = ?2, last_seen_scan = ?3,
                    path = COALESCE(?6, path), audio_hash = ?7, details_at = ?8
                 WHERE source_id = ?4 AND uri = ?5",
                (
                    track.size,
                    track.mtime,
                    scan.scan_seq,
                    &scan.source_id,
                    &track.uri,
                    &track.path,
                    &audio_hash,
                    details_at,
                ),
            )?;
            counters.updated += 1;
        }
        None => {
            let album_sort_nonempty = album_sort.as_deref().filter(|value| !value.is_empty());
            let has_artist_or_album_artist = artist_sort
                .as_deref()
                .is_some_and(|value| !value.is_empty())
                || album_artist_sort
                    .as_deref()
                    .is_some_and(|value| !value.is_empty());

            let dedup_match = match (
                !title_sort.is_empty(),
                has_artist_or_album_artist,
                album_sort_nonempty,
                track.duration_ms,
            ) {
                (true, true, Some(album_sort_nonempty), Some(duration_ms)) => find_dedup_match(
                    tx,
                    &scan.source_id,
                    &title_sort,
                    &artist_key_sort,
                    album_sort_nonempty,
                    track.track_no,
                    track.disc_no,
                    duration_ms,
                    &mbid,
                )?,
                _ => None,
            };

            let recording_id = if let Some(recording_id) = dedup_match {
                // Same normalized metadata as a recording from a different
                // source: attach this location to it rather than inserting a
                // duplicate. Metadata is left as-is — it already matches by
                // construction of the dedup query. What may be
                // new is an MBID, or genres.
                tx.execute(
                    "UPDATE recording SET mbid = COALESCE(mbid, ?1) WHERE id = ?2",
                    (&mbid, &recording_id),
                )?;
                let has_genres = tx.query_row(
                    "SELECT EXISTS (SELECT 1 FROM recording_genre WHERE recording_id = ?1)",
                    [&recording_id],
                    |row| row.get::<_, bool>(0),
                )?;
                if let (false, Some(genres)) = (has_genres, &track.genres) {
                    set_genres(tx, &recording_id, genres)?;
                }
                recording_id
            } else {
                let recording_id = ulid::new_ulid();
                tx.execute(
                    "INSERT INTO recording (
                        id, title, title_sort, artist, artist_sort, album, album_sort,
                        album_artist, album_artist_sort, effective_artist, effective_artist_sort,
                        track_no, disc_no, year, duration_ms, codec, bitrate, sample_rate, mbid,
                        added_at, updated_at
                     ) VALUES (
                        ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17,
                        ?18, ?19, ?20, ?20
                     )",
                    rusqlite::params![
                        recording_id,
                        track.title,
                        title_sort,
                        track.artist,
                        artist_sort,
                        track.album,
                        album_sort,
                        track.album_artist,
                        album_artist_sort,
                        artist,
                        artist_key_sort,
                        track.track_no,
                        track.disc_no,
                        track.year,
                        track.duration_ms,
                        track.codec,
                        track.bitrate,
                        track.sample_rate,
                        mbid,
                        now,
                    ],
                )?;
                counters.added += 1;
                if let Some(genres) = &track.genres {
                    set_genres(tx, &recording_id, genres)?;
                }
                recording_id
            };

            tx.execute(
                "INSERT INTO location (recording_id, source_id, uri, size, mtime, last_seen_scan,
                    path, audio_hash, details_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                (
                    recording_id,
                    &scan.source_id,
                    &track.uri,
                    track.size,
                    track.mtime,
                    scan.scan_seq,
                    &track.path,
                    &audio_hash,
                    details_at,
                ),
            )?;
        }
    }

    Ok(())
}

/// Not every scanner reads the MBID, so a missing one doesn't erase it.
#[allow(clippy::too_many_arguments)]
fn update_recording_metadata(
    tx: &rusqlite::Transaction<'_>,
    recording_id: &str,
    track: &ScannedTrack,
    title_sort: &str,
    artist_sort: &Option<String>,
    album_sort: &Option<String>,
    album_artist_sort: &Option<String>,
    effective_artist: &str,
    effective_artist_sort: &str,
    now: i64,
) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE recording SET
            title = ?1, title_sort = ?2, artist = ?3, artist_sort = ?4, album = ?5, album_sort = ?6,
            album_artist = ?7, album_artist_sort = ?8, effective_artist = ?9, effective_artist_sort = ?10,
            track_no = ?11, disc_no = ?12, year = ?13, duration_ms = ?14, codec = ?15, bitrate = ?16,
            sample_rate = ?17, mbid = COALESCE(?18, mbid), updated_at = ?19
         WHERE id = ?20",
        rusqlite::params![
            track.title,
            title_sort,
            track.artist,
            artist_sort,
            track.album,
            album_sort,
            track.album_artist,
            album_artist_sort,
            effective_artist,
            effective_artist_sort,
            track.track_no,
            track.disc_no,
            track.year,
            track.duration_ms,
            track.codec,
            track.bitrate,
            track.sample_rate,
            clean_id(track.mbid.as_deref()),
            now,
            recording_id,
        ],
    )?;
    Ok(())
}

/// An older schema, for tests of what happens to its data.
#[cfg(test)]
pub(crate) fn migrate_up_to(conn: &Connection, version: usize) {
    migrations::apply_up_to(conn, version).unwrap();
}

#[cfg(test)]
mod tests;
