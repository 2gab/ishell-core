// SPDX-License-Identifier: GPL-3.0-or-later

//! Listening history: the raw record of what was played on this device,
//! and the stats queries built on top of it (the base of the app's "stats"
//! mode). Pure Rust, no `uniffi` -- the wrapper lives in `core-ffi`, same
//! split as [`crate::library`] and [`crate::playlist`].
//!
//! **Local and private.** History never leaves the device: nothing in this
//! module syncs, exports, or reports anything anywhere (an explicit export
//! is a later task). [`ListeningHistory::delete_history`] and
//! [`ListeningHistory::delete_all_history`] let the user erase it.
//!
//! **Store the raw event, decide in the query.** [`ListeningHistory::record_play`]
//! stores exactly what the player reported -- how long the track really
//! played, how long it is, why it ended -- even for a two-second skip.
//! Whether that event *counts as a play* is decided only when reading, by
//! the single rule in [`counts_as_play`] / [`counts_as_play_sql`]. Changing
//! the rule is therefore a code change, never a data migration, and it
//! applies retroactively to the whole history.
//!
//! **Time is always raw; counts follow the rule.** One rule for every
//! number this module returns:
//! - every *time* -- [`ListeningHistory::listening_time_ms`] and the
//!   `listening_ms` of every `top_*`/`plays_by_*` row -- is the sum of
//!   **all** `played_ms` in it, skips included: time heard is time heard.
//!   So the `listening_ms` of [`ListeningHistory::plays_by_day`]/
//!   [`ListeningHistory::plays_by_hour`] always add up to
//!   `listening_time_ms` for the same range.
//! - every *count* -- [`ListeningHistory::play_count`], each row's
//!   `play_count`, [`ListeningHistory::recording_stats`] -- counts only the
//!   events that pass [`counts_as_play`]. The `top_*` rankings order by that
//!   count, and leave out groups (recordings/artists/albums) with no counted
//!   play at all, however much skipped time they have.
//! - [`ListeningHistory::recent_plays`] lists every raw event, each marked
//!   with whether it [`PlayRow::counted`].
//! - [`ListeningHistory::new_recordings`] and
//!   [`ListeningHistory::listening_streak`] only ever look at counted plays:
//!   a skip neither makes a recording "heard" nor keeps a streak alive.
//! - [`ListeningHistory::most_skipped`] is the one query about plays that
//!   *don't* count: a **skip** is a play the user moved on from
//!   ([`EndReason::Skipped`]) that fails [`counts_as_play`], of a track of at
//!   least [`MIN_TRACK_MS`]. Stopping the player, the queue ending and a
//!   playback error say nothing about the track, so they are never skips.
//!   Nor are shorter tracks, which can never count in the first place.
//!
//! What happened to *playlists* in a range (commits, created playlists,
//! tracks added/removed) is
//! [`crate::playlist::PlaylistStore::playlist_activity`], over the same
//! [`TimeRange`].
//!
//! **One "local day" everywhere.** Every query that buckets by local time
//! ([`ListeningHistory::plays_by_day`], [`ListeningHistory::plays_by_hour`],
//! [`ListeningHistory::listening_streak`]) takes the caller's *fixed* UTC
//! offset in minutes (e.g. -180 for UTC-3), shifts `started_at` by it and
//! buckets the result -- the same expression (`local_day_sql`) for the
//! day, so the heatmap, the by-hour chart and the streak always agree on
//! which day a play belongs to. A play belongs wholly to the day and hour
//! it **started** in, never split across a boundary. No time-zone database:
//! the caller passes today's offset, and a range spanning a DST change puts
//! the plays on the other side of it up to an hour off.
//!
//! **History survives the library changing under it.** A play references
//! its recording with `ON DELETE SET NULL` (see
//! `library/migrations/0003_listening_history.sql`) and carries a snapshot of
//! the recording's metadata taken when the play was recorded. When a
//! rescan or `remove_source` drops a recording, its plays stay, still
//! counted, still grouped (by snapshot) and still displayable -- just
//! `available: false`. When a later scan brings a matching recording back
//! (e.g. a file moved to a new URI, or a removed source re-added),
//! [`relink_orphaned_plays`] -- called by
//! [`crate::library::Library::finish_scan`] -- points them at it again.
//!
//! **Live metadata wins over the snapshot.** While a play is still linked,
//! queries group and display it by the recording's *current* metadata (so
//! fixing a typo in a tag merges its plays with the right artist/album);
//! the snapshot is only the fallback for orphaned plays.

#[cfg(test)]
mod tests;

use std::fmt;
use std::sync::{Arc, Mutex};

use rusqlite::{Connection, OptionalExtension, Row, Transaction};

use crate::identity;
use crate::library::UNKNOWN_ARTIST;
use crate::normalize;
use crate::ulid;

/// Errors from any [`ListeningHistory`] operation.
#[derive(Debug, PartialEq, Eq)]
pub enum HistoryError {
    Database(String),
    /// `record_play` referenced a recording that is not in the library.
    UnknownRecording,
    /// `record_play` got an event that cannot have happened (see
    /// [`ListeningHistory::record_play`] for the rules); the string says
    /// which rule it broke.
    InvalidPlay(String),
    /// A [`TimeRange`] whose `from_ms` is after its `to_ms`.
    InvalidRange,
    /// A UTC offset outside -12:00..=+14:00 (in minutes: -720..=840).
    InvalidUtcOffset,
}

impl fmt::Display for HistoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HistoryError::Database(message) => write!(f, "history database error: {message}"),
            HistoryError::UnknownRecording => write!(f, "unknown recording"),
            HistoryError::InvalidPlay(reason) => write!(f, "invalid play: {reason}"),
            HistoryError::InvalidRange => write!(f, "time range starts after it ends"),
            HistoryError::InvalidUtcOffset => {
                write!(f, "utc offset must be between -720 and 840 minutes")
            }
        }
    }
}

impl std::error::Error for HistoryError {}

impl From<rusqlite::Error> for HistoryError {
    fn from(error: rusqlite::Error) -> Self {
        HistoryError::Database(error.to_string())
    }
}

type Result<T> = std::result::Result<T, HistoryError>;

/// Why playback of a track ended. Stored as text (`completed`/`skipped`/
/// `stopped`/`error`), enforced here rather than by a SQL `CHECK`, same
/// convention as `source.kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndReason {
    /// Played through to the end of the track.
    Completed,
    /// The user (or the queue) moved on to another track before the end.
    Skipped,
    /// Playback stopped (user stop, app closed, queue ended) mid-track.
    Stopped,
    /// Playback failed (decoder/IO error).
    Error,
}

impl EndReason {
    fn as_db_str(self) -> &'static str {
        match self {
            EndReason::Completed => "completed",
            EndReason::Skipped => "skipped",
            EndReason::Stopped => "stopped",
            EndReason::Error => "error",
        }
    }

    fn from_db_str(value: &str) -> Self {
        match value {
            "completed" => EndReason::Completed,
            "skipped" => EndReason::Skipped,
            "stopped" => EndReason::Stopped,
            _ => EndReason::Error,
        }
    }
}

/// One playback event, as the player reports it to
/// [`ListeningHistory::record_play`]. All times are Unix milliseconds, UTC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayRecord {
    pub recording_id: String,
    /// When playback of this track started.
    pub started_at: i64,
    /// When playback of this track ended (for any [`EndReason`]).
    pub ended_at: i64,
    /// Time actually heard: excludes paused time and any stretch skipped
    /// over by seeking. Never more than `ended_at - started_at`.
    pub played_ms: i64,
    /// The track's duration as the player knew it.
    pub track_ms: i64,
    pub end_reason: EndReason,
    /// The playlist this was playing from, if any. Stored as-is, not
    /// validated or linked (see the migration).
    pub context_playlist_id: Option<String>,
}

/// A half-open interval `[from_ms, to_ms)` of `started_at`, Unix ms UTC.
/// `from_ms == to_ms` is a valid, empty range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeRange {
    pub from_ms: i64,
    pub to_ms: i64,
}

impl TimeRange {
    /// Every instant -- for "all time" stats.
    pub const ALL: TimeRange = TimeRange {
        from_ms: i64::MIN,
        to_ms: i64::MAX,
    };

    pub(crate) fn validate(self) -> Result<Self> {
        if self.from_ms > self.to_ms {
            return Err(HistoryError::InvalidRange);
        }
        Ok(self)
    }
}

/// One recording's plays in a range, for [`ListeningHistory::top_recordings`].
/// `recording_id` is `None` (and `available` false) for a group of plays
/// whose recording has left the library -- they are grouped by their
/// snapshot instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordingPlays {
    pub recording_id: Option<String>,
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub play_count: u32,
    /// Time heard in this group: every play's `played_ms`, counted or not
    /// (see the module doc). `play_count` only counts the plays that pass
    /// [`counts_as_play`].
    pub listening_ms: i64,
    pub available: bool,
}

/// One recording's skips in a range, for [`ListeningHistory::most_skipped`].
/// `recording_id` is `None` for plays whose recording has left the library,
/// grouped by their snapshot like in [`RecordingPlays`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordingSkips {
    pub recording_id: Option<String>,
    pub title: String,
    /// The effective artist, as in [`ArtistPlays::artist`].
    pub artist: String,
    /// Always at least [`MIN_SKIPS`].
    pub skips: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtistPlays {
    /// The effective artist (album artist, else artist, else "unknown
    /// artist") -- the same grouping as [`crate::library::Library::artists`].
    pub artist: String,
    pub play_count: u32,
    /// Time heard in this group: every play's `played_ms`, counted or not
    /// (see the module doc). `play_count` only counts the plays that pass
    /// [`counts_as_play`].
    pub listening_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumPlays {
    pub album: String,
    pub artist: String,
    pub play_count: u32,
    /// Time heard in this group: every play's `played_ms`, counted or not
    /// (see the module doc). `play_count` only counts the plays that pass
    /// [`counts_as_play`].
    pub listening_ms: i64,
}

/// One local calendar day's plays, for a heatmap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DayPlays {
    /// `YYYY-MM-DD` in the caller's UTC offset.
    pub day: String,
    pub play_count: u32,
    /// Time heard in this group: every play's `played_ms`, counted or not
    /// (see the module doc). `play_count` only counts the plays that pass
    /// [`counts_as_play`].
    pub listening_ms: i64,
}

/// One local hour-of-day's plays (0..=23).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HourPlays {
    pub hour: u32,
    pub play_count: u32,
    /// Time heard in this group: every play's `played_ms`, counted or not
    /// (see the module doc). `play_count` only counts the plays that pass
    /// [`counts_as_play`].
    pub listening_ms: i64,
}

/// One raw playback event as listed by [`ListeningHistory::recent_plays`]
/// (counted or not -- see `counted`). Display fields come from the live
/// recording while it is in the library, from the snapshot otherwise
/// (`available: false`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayRow {
    pub id: String,
    pub recording_id: Option<String>,
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub started_at: i64,
    pub ended_at: i64,
    pub played_ms: i64,
    pub track_ms: i64,
    pub end_reason: EndReason,
    pub context_playlist_id: Option<String>,
    pub available: bool,
    /// Whether this event counts as a play ([`counts_as_play`] of its
    /// `played_ms`/`track_ms`), i.e. whether it contributes to
    /// `play_count`, the `top_*` rankings, `plays_by_*` and
    /// `recording_stats`.
    pub counted: bool,
}

/// All-time stats for one recording, for the library's track preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordingStats {
    pub play_count: u32,
    /// `started_at` of the most recent counted play.
    pub last_played_at: Option<i64>,
}

/// Totals for one range, for the stats header: [`ListeningHistory::summary`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListeningSummary {
    /// Plays in range that pass [`counts_as_play`] -- equal to
    /// [`ListeningHistory::play_count`].
    pub play_count: u32,
    /// Every play's `played_ms` in range, skips included -- equal to
    /// [`ListeningHistory::listening_time_ms`].
    pub listening_ms: i64,
}

/// Consecutive local days with at least one counted play, for
/// [`ListeningHistory::listening_streak`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListeningStreak {
    /// The run ending today -- or ending yesterday, if today has no counted
    /// play yet. 0 when neither today nor yesterday has one.
    pub current: u32,
    /// The longest run in the whole history (always `>= current`).
    pub best: u32,
}

/// Tracks shorter than this never count as a play (jingles, interludes,
/// silence tracks).
pub const MIN_TRACK_MS: i64 = 30_000;
/// Hearing at least this much always counts, however long the track is.
pub const ALWAYS_COUNTS_AFTER_MS: i64 = 4 * 60 * 1000;
/// Fewer skips than this in a range and a recording is not listed by
/// [`ListeningHistory::most_skipped`]: one skip is not a habit.
pub const MIN_SKIPS: u32 = 2;

/// **The** "counts as a play" rule (scrobble-style): the track is at least
/// [`MIN_TRACK_MS`] long, and at least half of it, or at least
/// [`ALWAYS_COUNTS_AFTER_MS`], was actually heard. [`counts_as_play_sql`]
/// is the same rule for SQL; every query that counts plays uses it (see the
/// module doc for which ones do and don't), and a test keeps the two in
/// agreement.
pub fn counts_as_play(played_ms: i64, track_ms: i64) -> bool {
    track_ms >= MIN_TRACK_MS && (played_ms * 2 >= track_ms || played_ms >= ALWAYS_COUNTS_AFTER_MS)
}

/// [`counts_as_play`] as a SQL boolean expression over a `play` row aliased
/// `alias`.
pub(crate) fn counts_as_play_sql(alias: &str) -> String {
    format!(
        "({alias}.track_ms >= {MIN_TRACK_MS} AND ({alias}.played_ms * 2 >= {alias}.track_ms \
         OR {alias}.played_ms >= {ALWAYS_COUNTS_AFTER_MS}))"
    )
}

/// Whether a `play` row aliased `alias` is a skip, as a SQL boolean
/// expression: the user moved on ([`EndReason::Skipped`]) from a track long
/// enough to count, before [`counts_as_play_sql`] says it did.
fn is_skip_sql(alias: &str) -> String {
    let counts = counts_as_play_sql(alias);
    let skipped = EndReason::Skipped.as_db_str();
    format!(
        "({alias}.track_ms >= {MIN_TRACK_MS} AND NOT {counts} AND {alias}.end_reason = '{skipped}')"
    )
}

/// An `in_range` CTE: every `play` row started in `[?1, ?2)`, with a
/// `counts` column (1/0) from [`counts_as_play_sql`]. Every range query
/// selects from it (directly or through [`per_recording_cte`]), so the range
/// semantics and the counting rule live in exactly one place: counts are
/// `SUM(counts)`, times are `SUM(played_ms)` over every row (see the module
/// doc).
fn in_range_cte() -> String {
    format!("WITH in_range AS ({})", in_range_select(""))
}

/// The body of [`in_range_cte`], optionally pinned to an index (`hint` is
/// either empty or an `INDEXED BY ...` clause) -- see [`per_recording_cte`].
fn in_range_select(hint: &str) -> String {
    let rule = counts_as_play_sql("p");
    format!(
        "SELECT p.*, {rule} AS counts FROM play p {hint}
         WHERE p.started_at >= ?1 AND p.started_at < ?2"
    )
}

/// [`in_range_cte`] plus a `per_recording` CTE: one row per recording with
/// at least one event in range (orphaned plays -- `recording_id` NULL --
/// grouped by their snapshot's normalized artist/album/title instead), with
/// its counted `play_count` and raw `listening_ms`, and display/grouping
/// fields resolved to the live recording when it still exists and to the
/// snapshot otherwise. Rows with `play_count = 0` are kept here -- their
/// time still belongs to their artist/album -- and filtered out by the
/// `top_*` queries at their own grouping level.
///
/// Performance (see the load test): aggregating on `play` alone first and
/// only then joining the (at most a few thousand) groups to `recording` is
/// several times faster than joining every play row. The linked branch is
/// pinned to `idx_play_recording_started_at`: walking that covering index in
/// `recording_id` order needs no sort for the `GROUP BY`, where the
/// planner's own pick (the `started_at` index) sorts every row in range --
/// about 15 ms vs. 40 ms at 100k plays. The price is that a short range
/// still walks the whole index (filtering on `started_at`), which stays
/// cheap (O(n), no sort) and is measured too.
fn per_recording_cte() -> String {
    format!(
        "{},
        by_recording AS ({}),
        grouped AS (
            SELECT recording_id, SUM(counts) AS play_count, SUM(played_ms) AS listening_ms,
                   NULL AS title, NULL AS title_sort, NULL AS artist, NULL AS artist_sort,
                   NULL AS album, NULL AS album_sort
            FROM by_recording
            WHERE recording_id IS NOT NULL
            GROUP BY recording_id
            UNION ALL
            SELECT NULL, SUM(counts), SUM(played_ms), MIN(title), title_sort, MIN(artist),
                   artist_sort, MIN(album), album_sort
            FROM in_range
            WHERE recording_id IS NULL
            GROUP BY artist_sort, album_sort, title_sort
        ),
        per_recording AS (
            SELECT g.recording_id, g.play_count, g.listening_ms,
                   r.id IS NOT NULL AS available,
                   CASE WHEN r.id IS NULL THEN g.title ELSE r.title END AS title,
                   CASE WHEN r.id IS NULL THEN g.title_sort ELSE r.title_sort END AS title_sort,
                   CASE WHEN r.id IS NULL THEN g.artist ELSE r.effective_artist END AS artist,
                   CASE WHEN r.id IS NULL THEN g.artist_sort ELSE r.effective_artist_sort END
                       AS artist_sort,
                   CASE WHEN r.id IS NULL THEN g.album ELSE r.album END AS album,
                   CASE WHEN r.id IS NULL THEN g.album_sort ELSE r.album_sort END AS album_sort
            FROM grouped g LEFT JOIN recording r ON r.id = g.recording_id
        )",
        in_range_cte(),
        in_range_select("INDEXED BY idx_play_recording_started_at")
    )
}

const MS_PER_DAY: i64 = 86_400_000;
const MS_PER_HOUR: i64 = 3_600_000;
const MS_PER_MINUTE: i64 = 60_000;

fn offset_ms(utc_offset_minutes: i32) -> Result<i64> {
    if !(-720..=840).contains(&utc_offset_minutes) {
        return Err(HistoryError::InvalidUtcOffset);
    }
    Ok(utc_offset_minutes as i64 * MS_PER_MINUTE)
}

/// The local day number (days since 1970-01-01 in the caller's offset) of
/// a `play` row's `started_at`, with the offset in ms bound as
/// `offset_param` (e.g. `?3`). **The** definition of "which day a play is
/// on": [`ListeningHistory::plays_by_day`] and
/// [`ListeningHistory::listening_streak`] both use it, so they can never
/// disagree. (`started_at` is never negative and the offset is at most
/// -12 h, so this only truncates toward zero instead of flooring for plays
/// in the first 12 hours of 1970.)
fn local_day_sql(offset_param: &str) -> String {
    format!("((started_at + {offset_param}) / {MS_PER_DAY})")
}

/// The listening history, stored in the [`crate::library::Library`]'s
/// database and sharing its connection (construct with
/// [`crate::library::Library::shared_connection`]), since plays reference
/// and snapshot that library's `recording` table -- same arrangement as
/// [`crate::playlist::SqlitePlaylistStore`].
pub struct ListeningHistory {
    conn: Arc<Mutex<Connection>>,
}

impl ListeningHistory {
    pub fn new(connection: Arc<Mutex<Connection>>) -> Self {
        Self { conn: connection }
    }

    /// Records one playback event and returns its id (a ULID whose time
    /// component is `started_at`, so ids sort by when the play happened).
    ///
    /// Rejected with [`HistoryError::InvalidPlay`] when: `started_at` is
    /// negative; `ended_at < started_at`; `played_ms` or `track_ms` is
    /// negative; or `played_ms > ended_at - started_at` (more listening
    /// than wall-clock time). Rejected with
    /// [`HistoryError::UnknownRecording`] when `recording_id` is not in the
    /// library. A valid event is stored even if it won't count as a play.
    pub fn record_play(&self, play: PlayRecord) -> Result<String> {
        validate_play(&play)?;
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;
        let identity_id = identity::identity_for(&tx, &play.recording_id)?
            .ok_or(HistoryError::UnknownRecording)?;
        let id = ulid::new_ulid_at(play.started_at as u64);
        tx.execute(
            "INSERT INTO play (
                id, recording_id, started_at, ended_at, played_ms, track_ms, end_reason,
                context_playlist_id, title, title_sort, artist, artist_sort, album, album_sort,
                duration_ms, identity_id
             )
             SELECT ?1, r.id, ?2, ?3, ?4, ?5, ?6, ?7, r.title, r.title_sort, r.effective_artist,
                    r.effective_artist_sort, r.album, r.album_sort, r.duration_ms, ?9
             FROM recording r WHERE r.id = ?8",
            rusqlite::params![
                id,
                play.started_at,
                play.ended_at,
                play.played_ms,
                play.track_ms,
                play.end_reason.as_db_str(),
                play.context_playlist_id,
                play.recording_id,
                identity_id,
            ],
        )?;
        tx.commit()?;
        Ok(id)
    }

    /// How many plays in `range` count (see [`counts_as_play`]).
    pub fn play_count(&self, range: TimeRange) -> Result<u32> {
        let range = range.validate()?;
        let conn = self.conn.lock().unwrap();
        let count = conn.query_row(
            &format!(
                "{} SELECT COALESCE(SUM(counts), 0) FROM in_range",
                in_range_cte()
            ),
            (range.from_ms, range.to_ms),
            |row| row.get(0),
        )?;
        Ok(count)
    }

    /// Total time heard in `range`: the sum of **every** play's `played_ms`,
    /// counted or not (a 20-second skip still adds 20 seconds), like every
    /// time this module returns; see the module doc.
    pub fn listening_time_ms(&self, range: TimeRange) -> Result<i64> {
        let range = range.validate()?;
        let conn = self.conn.lock().unwrap();
        let total = conn.query_row(
            "SELECT COALESCE(SUM(played_ms), 0) FROM play
             WHERE started_at >= ?1 AND started_at < ?2",
            (range.from_ms, range.to_ms),
            |row| row.get(0),
        )?;
        Ok(total)
    }

    /// The most-played recordings in `range`, most counted plays first
    /// (ties: more listening time first, then title); recordings with no
    /// counted play in range are left out. `listening_ms` is raw (see the
    /// module doc). Plays of a recording that left the library are grouped
    /// together by their snapshot.
    pub fn top_recordings(&self, range: TimeRange, limit: u32) -> Result<Vec<RecordingPlays>> {
        let range = range.validate()?;
        let conn = self.conn.lock().unwrap();
        let mut statement = conn.prepare(&format!(
            "{}
             SELECT recording_id, title, artist, album, play_count, listening_ms, available
             FROM per_recording
             WHERE play_count > 0
             ORDER BY play_count DESC, listening_ms DESC, title_sort, title
             LIMIT ?3",
            per_recording_cte()
        ))?;
        let rows = statement
            .query_map((range.from_ms, range.to_ms, limit), |row| {
                Ok(RecordingPlays {
                    recording_id: row.get("recording_id")?,
                    title: row.get("title")?,
                    artist: row.get("artist")?,
                    album: row.get("album")?,
                    play_count: row.get("play_count")?,
                    listening_ms: row.get("listening_ms")?,
                    available: row.get("available")?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// The most-skipped recordings in `range` (see the module doc for what a
    /// skip is), most skips first, ties broken by the most recent skip;
    /// only those with at least [`MIN_SKIPS`]. Counted plays of the same
    /// recording neither cancel its skips nor affect the order. Skips of a
    /// recording that left the library are grouped together by their
    /// snapshot, as in [`Self::top_recordings`].
    pub fn most_skipped(&self, range: TimeRange, limit: u32) -> Result<Vec<RecordingSkips>> {
        let range = range.validate()?;
        let conn = self.conn.lock().unwrap();
        // Aggregate on `play` alone, then join the few groups left, with
        // the linked branch pinned to idx_play_skipped, which covers it and
        // is already in GROUP BY order: same reasoning as
        // per_recording_cte(), over an index of skipped plays only.
        let is_skip = is_skip_sql("p");
        let mut statement = conn.prepare(&format!(
            "WITH skipped AS (
                SELECT p.recording_id, COUNT(*) AS skips, MAX(p.started_at) AS last_skipped,
                       NULL AS title, NULL AS title_sort, NULL AS artist
                FROM play p INDEXED BY idx_play_skipped
                WHERE p.recording_id IS NOT NULL
                  AND p.started_at >= ?1 AND p.started_at < ?2 AND {is_skip}
                GROUP BY p.recording_id
                HAVING COUNT(*) >= {MIN_SKIPS}
                UNION ALL
                SELECT NULL, COUNT(*), MAX(p.started_at), MIN(p.title), p.title_sort,
                       MIN(p.artist)
                FROM play p
                WHERE p.recording_id IS NULL
                  AND p.started_at >= ?1 AND p.started_at < ?2 AND {is_skip}
                GROUP BY p.artist_sort, p.album_sort, p.title_sort
                HAVING COUNT(*) >= {MIN_SKIPS}
             )
             SELECT s.recording_id, s.skips,
                    COALESCE(r.title, s.title) AS title,
                    COALESCE(r.effective_artist, s.artist) AS artist
             FROM skipped s LEFT JOIN recording r ON r.id = s.recording_id
             ORDER BY s.skips DESC, s.last_skipped DESC,
                      COALESCE(r.title_sort, s.title_sort), s.recording_id
             LIMIT ?3"
        ))?;
        let rows = statement
            .query_map((range.from_ms, range.to_ms, limit), |row| {
                Ok(RecordingSkips {
                    recording_id: row.get("recording_id")?,
                    title: row.get("title")?,
                    artist: row.get("artist")?,
                    skips: row.get("skips")?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// The most-played (effective) artists in `range`, by counted plays;
    /// artists with none are left out. `listening_ms` is raw.
    pub fn top_artists(&self, range: TimeRange, limit: u32) -> Result<Vec<ArtistPlays>> {
        let range = range.validate()?;
        let conn = self.conn.lock().unwrap();
        let mut statement = conn.prepare(&format!(
            "{}
             SELECT MIN(artist) AS artist, SUM(play_count) AS play_count,
                    SUM(listening_ms) AS listening_ms
             FROM per_recording
             GROUP BY artist_sort
             HAVING SUM(play_count) > 0
             ORDER BY play_count DESC, listening_ms DESC, artist_sort
             LIMIT ?3",
            per_recording_cte()
        ))?;
        let rows = statement
            .query_map((range.from_ms, range.to_ms, limit), |row| {
                Ok(ArtistPlays {
                    artist: row.get("artist")?,
                    play_count: row.get("play_count")?,
                    listening_ms: row.get("listening_ms")?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// The most-played albums in `range`, an album being (effective artist,
    /// album) as in the library's browse tree, by counted plays; albums
    /// with none are left out, and so are plays of tracks with no album
    /// tag. `listening_ms` is raw.
    pub fn top_albums(&self, range: TimeRange, limit: u32) -> Result<Vec<AlbumPlays>> {
        let range = range.validate()?;
        let conn = self.conn.lock().unwrap();
        let mut statement = conn.prepare(&format!(
            "{}
             SELECT MIN(album) AS album, MIN(artist) AS artist, SUM(play_count) AS play_count,
                    SUM(listening_ms) AS listening_ms
             FROM per_recording
             WHERE album_sort IS NOT NULL AND album_sort != ''
             GROUP BY artist_sort, album_sort
             HAVING SUM(play_count) > 0
             ORDER BY play_count DESC, listening_ms DESC, album_sort, artist_sort
             LIMIT ?3",
            per_recording_cte()
        ))?;
        let rows = statement
            .query_map((range.from_ms, range.to_ms, limit), |row| {
                Ok(AlbumPlays {
                    album: row.get("album")?,
                    artist: row.get("artist")?,
                    play_count: row.get("play_count")?,
                    listening_ms: row.get("listening_ms")?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Plays per local calendar day, for a heatmap: `started_at` shifted by
    /// `utc_offset_minutes` (e.g. -180 for UTC-3) before taking the date; a
    /// play is on the day it started, even if it ran past midnight.
    /// `play_count` follows [`counts_as_play`], `listening_ms` is raw, so
    /// the days add up to [`Self::listening_time_ms`]. Every day with at
    /// least one event is returned -- including a day of only skips
    /// (`play_count` 0, `listening_ms` > 0) -- oldest first; the caller
    /// fills the gaps. The offset is fixed for the whole
    /// range -- a range spanning a DST change puts the plays on the other
    /// side of it up to an hour off.
    pub fn plays_by_day(&self, range: TimeRange, utc_offset_minutes: i32) -> Result<Vec<DayPlays>> {
        let range = range.validate()?;
        let offset = offset_ms(utc_offset_minutes)?;
        let conn = self.conn.lock().unwrap();
        // Group by the integer local day number (cheap) and only format the
        // handful of resulting groups as dates.
        let mut statement = conn.prepare(&format!(
            "{}
             SELECT date(local_day * 86400, 'unixepoch') AS day, play_count, listening_ms
             FROM (
                SELECT {local_day} AS local_day,
                       SUM(counts) AS play_count, SUM(played_ms) AS listening_ms
                FROM in_range
                GROUP BY local_day
             )
             ORDER BY local_day",
            in_range_cte(),
            local_day = local_day_sql("?3"),
        ))?;
        let rows = statement
            .query_map((range.from_ms, range.to_ms, offset), |row| {
                Ok(DayPlays {
                    day: row.get("day")?,
                    play_count: row.get("play_count")?,
                    listening_ms: row.get("listening_ms")?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Plays per local hour of day, always all 24 hours (0..=23, in order,
    /// zeros included), local per `utc_offset_minutes` and with the same
    /// counted `play_count` / raw `listening_ms` split as
    /// [`Self::plays_by_day`]. A play belongs wholly to the hour it
    /// **started** in: a 40-minute play started at 21:50 adds all its
    /// `played_ms` to hour 21, none to 22 -- so the hours add up exactly to
    /// [`Self::summary`] and to the days of [`Self::plays_by_day`].
    pub fn plays_by_hour(
        &self,
        range: TimeRange,
        utc_offset_minutes: i32,
    ) -> Result<Vec<HourPlays>> {
        let range = range.validate()?;
        let offset = offset_ms(utc_offset_minutes)?;
        let conn = self.conn.lock().unwrap();
        let mut statement = conn.prepare(&format!(
            "{}
             SELECT ((started_at + ?3) / {MS_PER_HOUR}) % 24 AS hour,
                    SUM(counts) AS play_count, SUM(played_ms) AS listening_ms
             FROM in_range
             GROUP BY hour",
            in_range_cte()
        ))?;
        let mut hours: Vec<HourPlays> = (0..24)
            .map(|hour| HourPlays {
                hour,
                play_count: 0,
                listening_ms: 0,
            })
            .collect();
        let rows = statement.query_map((range.from_ms, range.to_ms, offset), |row| {
            Ok((
                row.get::<_, i64>("hour")?,
                row.get::<_, u32>("play_count")?,
                row.get::<_, i64>("listening_ms")?,
            ))
        })?;
        for row in rows {
            let (hour, play_count, listening_ms) = row?;
            // rem_euclid: a local time before 1970 would give a negative
            // remainder in SQL.
            let bucket = &mut hours[hour.rem_euclid(24) as usize];
            bucket.play_count += play_count;
            bucket.listening_ms += listening_ms;
        }
        Ok(hours)
    }

    /// Counted plays and raw listening time in `range`, in one query --
    /// [`Self::play_count`] and [`Self::listening_time_ms`] together.
    pub fn summary(&self, range: TimeRange) -> Result<ListeningSummary> {
        let range = range.validate()?;
        let conn = self.conn.lock().unwrap();
        let summary = conn.query_row(
            &format!(
                "{} SELECT COALESCE(SUM(counts), 0), COALESCE(SUM(played_ms), 0) FROM in_range",
                in_range_cte()
            ),
            (range.from_ms, range.to_ms),
            |row| {
                Ok(ListeningSummary {
                    play_count: row.get(0)?,
                    listening_ms: row.get(1)?,
                })
            },
        )?;
        Ok(summary)
    }

    /// How many recordings had their **first counted play of all time** in
    /// `range` -- "new" in the stats header. Skips don't make a recording
    /// heard: one first skipped before `range` and first really played in
    /// it is new. Plays whose recording left the library (`recording_id`
    /// NULL) are ignored; when the recording comes back and
    /// [`relink_orphaned_plays`] re-attaches them, their old plays count
    /// again as its history, so a rescanned recording is not "new".
    pub fn new_recordings(&self, range: TimeRange) -> Result<u32> {
        let range = range.validate()?;
        let conn = self.conn.lock().unwrap();
        let rule = counts_as_play_sql("p");
        // Walks idx_play_recording_started_at (covering) in recording order:
        // one MIN per recording, no sort, no table lookups.
        let count = conn.query_row(
            &format!(
                "SELECT COUNT(*) FROM (
                    SELECT MIN(p.started_at) AS first_played FROM play p
                    WHERE p.recording_id IS NOT NULL AND {rule}
                    GROUP BY p.recording_id
                 )
                 WHERE first_played >= ?1 AND first_played < ?2"
            ),
            (range.from_ms, range.to_ms),
            |row| row.get(0),
        )?;
        Ok(count)
    }

    /// The current and best listening streaks as of `now_ms` (Unix ms UTC):
    /// runs of consecutive local days (same day boundary as
    /// [`Self::plays_by_day`], per `utc_offset_minutes`) with at least one
    /// counted play. A day of only skips is a day without a play: it breaks
    /// the streak.
    ///
    /// `current` is the run ending **today**, or, if today has no counted
    /// play yet, the run ending **yesterday**: the streak only breaks once a
    /// whole local day has passed without a play, not at midnight. Plays
    /// after today (a clock that went backwards) count toward `best` but
    /// not `current`.
    pub fn listening_streak(
        &self,
        now_ms: i64,
        utc_offset_minutes: i32,
    ) -> Result<ListeningStreak> {
        let offset = offset_ms(utc_offset_minutes)?;
        let conn = self.conn.lock().unwrap();
        let rule = counts_as_play_sql("p");
        // Distinct days only (a few hundred rows), oldest first; the runs
        // are counted here rather than in SQL.
        let mut statement = conn.prepare(&format!(
            "SELECT DISTINCT {local_day} AS local_day FROM play p
             WHERE {rule}
             ORDER BY local_day",
            local_day = local_day_sql("?1"),
        ))?;
        let days = statement
            .query_map([offset], |row| row.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let today = (now_ms + offset).div_euclid(MS_PER_DAY);
        Ok(streaks(&days, today))
    }

    /// The `limit` most recent playback events, newest first -- **all** of
    /// them, skips included, each with [`PlayRow::counted`] saying whether
    /// it counts as a play.
    pub fn recent_plays(&self, limit: u32) -> Result<Vec<PlayRow>> {
        let conn = self.conn.lock().unwrap();
        let rule = counts_as_play_sql("p");
        let mut statement = conn.prepare(&format!(
            "SELECT p.id, p.recording_id, p.started_at, p.ended_at, p.played_ms, p.track_ms,
                    p.end_reason, p.context_playlist_id,
                    r.id IS NOT NULL AS available, {rule} AS counted,
                    CASE WHEN r.id IS NULL THEN p.title ELSE r.title END AS title,
                    CASE WHEN r.id IS NULL THEN p.artist ELSE r.effective_artist END AS artist,
                    CASE WHEN r.id IS NULL THEN p.album ELSE r.album END AS album
             FROM play p LEFT JOIN recording r ON r.id = p.recording_id
             ORDER BY p.started_at DESC, p.id DESC
             LIMIT ?1"
        ))?;
        let rows = statement
            .query_map([limit], play_row_from_sql)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// All-time counted plays of one recording, and when it was last
    /// played. An unknown `recording_id` simply has no plays.
    pub fn recording_stats(&self, recording_id: &str) -> Result<RecordingStats> {
        let conn = self.conn.lock().unwrap();
        let rule = counts_as_play_sql("p");
        let stats = conn.query_row(
            &format!(
                "SELECT COUNT(*), MAX(p.started_at) FROM play p
                 WHERE p.recording_id = ?1 AND {rule}"
            ),
            [recording_id],
            |row| {
                Ok(RecordingStats {
                    play_count: row.get(0)?,
                    last_played_at: row.get(1)?,
                })
            },
        )?;
        Ok(stats)
    }

    /// Deletes every play (counted or not) that started in `range`, in one
    /// transaction. Returns how many were deleted.
    pub fn delete_history(&self, range: TimeRange) -> Result<u32> {
        let range = range.validate()?;
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;
        let deleted = tx.execute(
            "DELETE FROM play WHERE started_at >= ?1 AND started_at < ?2",
            (range.from_ms, range.to_ms),
        )? as u32;
        identity::delete_unused(&tx)?;
        tx.commit()?;
        Ok(deleted)
    }

    /// Deletes the whole listening history, in one transaction. Returns how
    /// many plays were deleted.
    pub fn delete_all_history(&self) -> Result<u32> {
        let conn = self.conn.lock().unwrap();
        let tx = conn.unchecked_transaction()?;
        let deleted = tx.execute("DELETE FROM play", [])? as u32;
        identity::delete_unused(&tx)?;
        tx.commit()?;
        Ok(deleted)
    }
}

/// Streaks over `days` (distinct local day numbers, ascending) as of the
/// local day `today`; see [`ListeningHistory::listening_streak`].
fn streaks(days: &[i64], today: i64) -> ListeningStreak {
    let mut best = 0u32;
    let mut current = 0u32;
    let mut run = 0u32;
    let mut previous: Option<i64> = None;
    for &day in days {
        run = if previous == Some(day - 1) {
            run + 1
        } else {
            1
        };
        previous = Some(day);
        best = best.max(run);
        if day == today || day == today - 1 {
            current = run;
        }
    }
    ListeningStreak { current, best }
}

fn validate_play(play: &PlayRecord) -> Result<()> {
    let invalid = |reason: &str| Err(HistoryError::InvalidPlay(reason.to_string()));
    if play.started_at < 0 {
        return invalid("started_at must not be negative");
    }
    if play.ended_at < play.started_at {
        return invalid("ended_at must not be before started_at");
    }
    if play.played_ms < 0 {
        return invalid("played_ms must not be negative");
    }
    if play.track_ms < 0 {
        return invalid("track_ms must not be negative");
    }
    if play.played_ms > play.ended_at - play.started_at {
        return invalid("played_ms must not exceed ended_at - started_at");
    }
    Ok(())
}

fn play_row_from_sql(row: &Row<'_>) -> rusqlite::Result<PlayRow> {
    Ok(PlayRow {
        id: row.get("id")?,
        recording_id: row.get("recording_id")?,
        title: row.get("title")?,
        artist: row.get("artist")?,
        album: row.get("album")?,
        started_at: row.get("started_at")?,
        ended_at: row.get("ended_at")?,
        played_ms: row.get("played_ms")?,
        track_ms: row.get("track_ms")?,
        end_reason: EndReason::from_db_str(&row.get::<_, String>("end_reason")?),
        context_playlist_id: row.get("context_playlist_id")?,
        available: row.get("available")?,
        counted: row.get("counted")?,
    })
}

/// Points plays whose recording left the library (`recording_id` cleared
/// by `ON DELETE SET NULL`) at a recording that has (re)appeared with the
/// same normalized title, effective artist and album, and a duration within
/// 2 seconds of the snapshot's -- the same conservative match as the
/// library's cross-source dedup and the playlists' relink
/// ([`crate::playlist::relink_orphaned_items`]). Plays whose snapshot has
/// no title, no album, no tagged artist (effective artist is the "unknown
/// artist" fallback) or no duration never relink. Called by
/// [`crate::library::Library::finish_scan`] inside its transaction; returns
/// how many plays were relinked.
pub(crate) fn relink_orphaned_plays(tx: &Transaction) -> rusqlite::Result<u32> {
    let unknown_artist_sort = normalize::sort_key(UNKNOWN_ARTIST);
    // Orphans first (cheap: few rows, if any), then one indexed lookup each
    // (idx_recording_dedup covers title_sort/effective_artist_sort/
    // album_sort).
    type Orphan = (String, String, String, String, i64);
    let orphans: Vec<Orphan> = {
        let mut statement = tx.prepare(
            "SELECT id, title_sort, artist_sort, album_sort, duration_ms FROM play
             WHERE recording_id IS NULL AND title_sort != '' AND artist_sort != ?1
               AND album_sort IS NOT NULL AND album_sort != '' AND duration_ms IS NOT NULL",
        )?;
        statement
            .query_map([&unknown_artist_sort], |row| {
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
    for (play_id, title_sort, artist_sort, album_sort, duration_ms) in orphans {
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
                "UPDATE play SET recording_id = ?1 WHERE id = ?2",
                (recording_id, play_id),
            )?;
            relinked += 1;
        }
    }
    Ok(relinked)
}
