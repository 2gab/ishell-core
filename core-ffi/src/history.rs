// SPDX-License-Identifier: GPL-3.0-or-later

//! Thin uniffi wrapper over `ishell_core::history`: mirrors its types as
//! uniffi `Record`/`Enum`/`Object`/`Error`, converting at the boundary --
//! same pattern as `core-ffi::library` and `core-ffi::playlist` (see their
//! module docs). Exposed as its own object, [`ListeningHistoryHandle`],
//! opened from a [`LibraryIndex`] so it shares that library's connection,
//! like [`crate::playlist::open_playlist_store`].
//!
//! One rule across every query: **time is always raw** (every `playedMs`,
//! skips included), **counts follow `countsAsPlay`**. `top*` rankings order
//! by the counted `playCount` and leave out groups with no counted play.
//! `mostSkipped` is the opposite list: plays the user skipped before they
//! counted.
//! Playlist stats are on [`crate::playlist::PlaylistStoreHandle`].

use std::sync::Arc;

use ishell_core::history::{self, ListeningHistory};

use crate::library::LibraryIndex;

#[derive(uniffi::Error, Debug, PartialEq, Eq)]
pub enum HistoryError {
    // `detail`, not `message`: see the note on `library::LibraryError`.
    Database { detail: String },
    UnknownRecording,
    InvalidPlay { detail: String },
    InvalidRange,
    InvalidUtcOffset,
}

impl std::fmt::Display for HistoryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HistoryError::Database { detail } => write!(f, "history database error: {detail}"),
            HistoryError::UnknownRecording => write!(f, "unknown recording"),
            HistoryError::InvalidPlay { detail } => write!(f, "invalid play: {detail}"),
            HistoryError::InvalidRange => write!(f, "time range starts after it ends"),
            HistoryError::InvalidUtcOffset => {
                write!(f, "utc offset must be between -720 and 840 minutes")
            }
        }
    }
}

impl From<history::HistoryError> for HistoryError {
    fn from(error: history::HistoryError) -> Self {
        match error {
            history::HistoryError::Database(detail) => HistoryError::Database { detail },
            history::HistoryError::UnknownRecording => HistoryError::UnknownRecording,
            history::HistoryError::InvalidPlay(detail) => HistoryError::InvalidPlay { detail },
            history::HistoryError::InvalidRange => HistoryError::InvalidRange,
            history::HistoryError::InvalidUtcOffset => HistoryError::InvalidUtcOffset,
        }
    }
}

type Result<T> = std::result::Result<T, HistoryError>;

#[derive(uniffi::Enum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndReason {
    Completed,
    Skipped,
    Stopped,
    Error,
}

impl From<EndReason> for history::EndReason {
    fn from(reason: EndReason) -> Self {
        match reason {
            EndReason::Completed => history::EndReason::Completed,
            EndReason::Skipped => history::EndReason::Skipped,
            EndReason::Stopped => history::EndReason::Stopped,
            EndReason::Error => history::EndReason::Error,
        }
    }
}

impl From<history::EndReason> for EndReason {
    fn from(reason: history::EndReason) -> Self {
        match reason {
            history::EndReason::Completed => EndReason::Completed,
            history::EndReason::Skipped => EndReason::Skipped,
            history::EndReason::Stopped => EndReason::Stopped,
            history::EndReason::Error => EndReason::Error,
        }
    }
}

/// See `ishell_core::history::PlayRecord`. Times are Unix ms, UTC.
#[derive(uniffi::Record, Debug, Clone, PartialEq, Eq)]
pub struct PlayRecord {
    pub recording_id: String,
    pub started_at: i64,
    pub ended_at: i64,
    pub played_ms: i64,
    pub track_ms: i64,
    pub end_reason: EndReason,
    pub context_playlist_id: Option<String>,
}

impl From<PlayRecord> for history::PlayRecord {
    fn from(play: PlayRecord) -> Self {
        history::PlayRecord {
            recording_id: play.recording_id,
            started_at: play.started_at,
            ended_at: play.ended_at,
            played_ms: play.played_ms,
            track_ms: play.track_ms,
            end_reason: play.end_reason.into(),
            context_playlist_id: play.context_playlist_id,
        }
    }
}

/// `[from_ms, to_ms)` of `started_at`, Unix ms UTC.
#[derive(uniffi::Record, Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeRange {
    pub from_ms: i64,
    pub to_ms: i64,
}

impl From<TimeRange> for history::TimeRange {
    fn from(range: TimeRange) -> Self {
        history::TimeRange {
            from_ms: range.from_ms,
            to_ms: range.to_ms,
        }
    }
}

#[derive(uniffi::Record, Debug, Clone, PartialEq, Eq)]
pub struct RecordingPlays {
    pub recording_id: Option<String>,
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    /// Plays in this group that pass `countsAsPlay`.
    pub play_count: u32,
    /// Time heard in this group: every play's `playedMs`, skips included
    /// (time is always raw; only counts follow `countsAsPlay`).
    pub listening_ms: i64,
    pub available: bool,
}

impl From<history::RecordingPlays> for RecordingPlays {
    fn from(row: history::RecordingPlays) -> Self {
        RecordingPlays {
            recording_id: row.recording_id,
            title: row.title,
            artist: row.artist,
            album: row.album,
            play_count: row.play_count,
            listening_ms: row.listening_ms,
            available: row.available,
        }
    }
}

/// One recording's skips: see `ListeningHistoryHandle::mostSkipped`.
#[derive(uniffi::Record, Debug, Clone, PartialEq, Eq)]
pub struct RecordingSkips {
    /// `None` when the recording has left the library.
    pub recording_id: Option<String>,
    pub title: String,
    pub artist: String,
    pub skips: u32,
}

impl From<history::RecordingSkips> for RecordingSkips {
    fn from(row: history::RecordingSkips) -> Self {
        RecordingSkips {
            recording_id: row.recording_id,
            title: row.title,
            artist: row.artist,
            skips: row.skips,
        }
    }
}

#[derive(uniffi::Record, Debug, Clone, PartialEq, Eq)]
pub struct ArtistPlays {
    pub artist: String,
    /// Plays in this group that pass `countsAsPlay`.
    pub play_count: u32,
    /// Time heard in this group: every play's `playedMs`, skips included
    /// (time is always raw; only counts follow `countsAsPlay`).
    pub listening_ms: i64,
}

impl From<history::ArtistPlays> for ArtistPlays {
    fn from(row: history::ArtistPlays) -> Self {
        ArtistPlays {
            artist: row.artist,
            play_count: row.play_count,
            listening_ms: row.listening_ms,
        }
    }
}

#[derive(uniffi::Record, Debug, Clone, PartialEq, Eq)]
pub struct AlbumPlays {
    pub album: String,
    pub artist: String,
    /// Plays in this group that pass `countsAsPlay`.
    pub play_count: u32,
    /// Time heard in this group: every play's `playedMs`, skips included
    /// (time is always raw; only counts follow `countsAsPlay`).
    pub listening_ms: i64,
}

impl From<history::AlbumPlays> for AlbumPlays {
    fn from(row: history::AlbumPlays) -> Self {
        AlbumPlays {
            album: row.album,
            artist: row.artist,
            play_count: row.play_count,
            listening_ms: row.listening_ms,
        }
    }
}

#[derive(uniffi::Record, Debug, Clone, PartialEq, Eq)]
pub struct DayPlays {
    /// `YYYY-MM-DD` in the requested UTC offset.
    pub day: String,
    /// Plays in this group that pass `countsAsPlay`.
    pub play_count: u32,
    /// Time heard in this group: every play's `playedMs`, skips included
    /// (time is always raw; only counts follow `countsAsPlay`).
    pub listening_ms: i64,
}

impl From<history::DayPlays> for DayPlays {
    fn from(row: history::DayPlays) -> Self {
        DayPlays {
            day: row.day,
            play_count: row.play_count,
            listening_ms: row.listening_ms,
        }
    }
}

#[derive(uniffi::Record, Debug, Clone, PartialEq, Eq)]
pub struct HourPlays {
    pub hour: u32,
    /// Plays in this group that pass `countsAsPlay`.
    pub play_count: u32,
    /// Time heard in this group: every play's `playedMs`, skips included
    /// (time is always raw; only counts follow `countsAsPlay`).
    pub listening_ms: i64,
}

impl From<history::HourPlays> for HourPlays {
    fn from(row: history::HourPlays) -> Self {
        HourPlays {
            hour: row.hour,
            play_count: row.play_count,
            listening_ms: row.listening_ms,
        }
    }
}

#[derive(uniffi::Record, Debug, Clone, PartialEq, Eq)]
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
    /// Whether this event counts as a play (see `countsAsPlay`).
    pub counted: bool,
}

impl From<history::PlayRow> for PlayRow {
    fn from(row: history::PlayRow) -> Self {
        PlayRow {
            id: row.id,
            recording_id: row.recording_id,
            title: row.title,
            artist: row.artist,
            album: row.album,
            started_at: row.started_at,
            ended_at: row.ended_at,
            played_ms: row.played_ms,
            track_ms: row.track_ms,
            end_reason: row.end_reason.into(),
            context_playlist_id: row.context_playlist_id,
            available: row.available,
            counted: row.counted,
        }
    }
}

#[derive(uniffi::Record, Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordingStats {
    pub play_count: u32,
    pub last_played_at: Option<i64>,
}

impl From<history::RecordingStats> for RecordingStats {
    fn from(stats: history::RecordingStats) -> Self {
        RecordingStats {
            play_count: stats.play_count,
            last_played_at: stats.last_played_at,
        }
    }
}

/// Totals for a range: see `ListeningHistoryHandle::summary`.
#[derive(uniffi::Record, Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListeningSummary {
    /// Plays in range that pass `countsAsPlay`.
    pub play_count: u32,
    /// Every `playedMs` in range, skips included.
    pub listening_ms: i64,
}

impl From<history::ListeningSummary> for ListeningSummary {
    fn from(summary: history::ListeningSummary) -> Self {
        ListeningSummary {
            play_count: summary.play_count,
            listening_ms: summary.listening_ms,
        }
    }
}

/// Runs of consecutive local days with a counted play: see
/// `ListeningHistoryHandle::listeningStreak`.
#[derive(uniffi::Record, Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListeningStreak {
    /// The run ending today, or ending yesterday if today has no counted
    /// play yet; 0 once a whole local day passed without one.
    pub current: u32,
    /// The longest run in the whole history.
    pub best: u32,
}

impl From<history::ListeningStreak> for ListeningStreak {
    fn from(streak: history::ListeningStreak) -> Self {
        ListeningStreak {
            current: streak.current,
            best: streak.best,
        }
    }
}

/// Whether a play of `played_ms` out of a `track_ms` track counts -- the
/// same rule every history query applies, exposed so the UI can show it
/// live (e.g. "this one will count") without duplicating the thresholds.
#[uniffi::export]
pub fn counts_as_play(played_ms: i64, track_ms: i64) -> bool {
    history::counts_as_play(played_ms, track_ms)
}

/// Opens the listening history stored in `library`'s database.
#[uniffi::export]
pub fn open_listening_history(library: Arc<LibraryIndex>) -> Arc<ListeningHistoryHandle> {
    Arc::new(ListeningHistoryHandle {
        inner: ListeningHistory::new(library.shared_connection()),
    })
}

#[derive(uniffi::Object)]
pub struct ListeningHistoryHandle {
    inner: ListeningHistory,
}

fn collect<T, U: From<T>>(rows: Vec<T>) -> Vec<U> {
    rows.into_iter().map(Into::into).collect()
}

#[uniffi::export]
impl ListeningHistoryHandle {
    /// Records one playback event; returns the new play's id.
    pub fn record_play(&self, play: PlayRecord) -> Result<String> {
        Ok(self.inner.record_play(play.into())?)
    }

    /// Events in `range` that pass `countsAsPlay`.
    pub fn play_count(&self, range: TimeRange) -> Result<u32> {
        Ok(self.inner.play_count(range.into())?)
    }

    /// Every `playedMs` in `range`, skips included; equals the sum of
    /// `playsByDay`'s `listeningMs` for the same range.
    pub fn listening_time_ms(&self, range: TimeRange) -> Result<i64> {
        Ok(self.inner.listening_time_ms(range.into())?)
    }

    /// Ordered by counted `playCount`, then raw `listeningMs`; recordings
    /// with no counted play in `range` are left out.
    pub fn top_recordings(&self, range: TimeRange, limit: u32) -> Result<Vec<RecordingPlays>> {
        Ok(collect(self.inner.top_recordings(range.into(), limit)?))
    }

    /// Recordings skipped at least twice in `range`, most skips first, then
    /// most recently skipped. A skip is a play that ended with
    /// `EndReason.SKIPPED` and fails `countsAsPlay`, of a track of 30 s or
    /// more. Stopping, the queue ending and playback errors are never skips.
    pub fn most_skipped(&self, range: TimeRange, limit: u32) -> Result<Vec<RecordingSkips>> {
        Ok(collect(self.inner.most_skipped(range.into(), limit)?))
    }

    /// Same ordering and filtering as `topRecordings`, per effective artist.
    pub fn top_artists(&self, range: TimeRange, limit: u32) -> Result<Vec<ArtistPlays>> {
        Ok(collect(self.inner.top_artists(range.into(), limit)?))
    }

    /// Same ordering and filtering as `topRecordings`, per (artist, album);
    /// untagged albums are left out.
    pub fn top_albums(&self, range: TimeRange, limit: u32) -> Result<Vec<AlbumPlays>> {
        Ok(collect(self.inner.top_albums(range.into(), limit)?))
    }

    /// Every local day with at least one event (a day of only skips has
    /// `playCount` 0 and `listeningMs` > 0), oldest first.
    pub fn plays_by_day(&self, range: TimeRange, utc_offset_minutes: i32) -> Result<Vec<DayPlays>> {
        Ok(collect(
            self.inner.plays_by_day(range.into(), utc_offset_minutes)?,
        ))
    }

    /// All 24 local hours, zeros included. A play belongs wholly to the
    /// local hour (and day) it started in, so the hours add up to
    /// `summary` and to `playsByDay` for the same range.
    pub fn plays_by_hour(
        &self,
        range: TimeRange,
        utc_offset_minutes: i32,
    ) -> Result<Vec<HourPlays>> {
        Ok(collect(
            self.inner.plays_by_hour(range.into(), utc_offset_minutes)?,
        ))
    }

    /// Counted `playCount` and raw `listeningMs` in `range`, in one call:
    /// the same numbers as `playCount` and `listeningTimeMs`.
    pub fn summary(&self, range: TimeRange) -> Result<ListeningSummary> {
        Ok(self.inner.summary(range.into())?.into())
    }

    /// Recordings whose first counted play of all time is in `range`.
    /// Skips don't count as hearing it; plays of recordings no longer in
    /// the library are ignored until a rescan relinks them.
    pub fn new_recordings(&self, range: TimeRange) -> Result<u32> {
        Ok(self.inner.new_recordings(range.into())?)
    }

    /// Current and best streaks of local days (same day boundary as
    /// `playsByDay` for `utcOffsetMinutes`) with at least one counted play,
    /// as of `nowMs` (Unix ms UTC). A day of only skips breaks a streak;
    /// today without a play yet does not.
    pub fn listening_streak(
        &self,
        now_ms: i64,
        utc_offset_minutes: i32,
    ) -> Result<ListeningStreak> {
        Ok(self
            .inner
            .listening_streak(now_ms, utc_offset_minutes)?
            .into())
    }

    /// Every event, newest first, each flagged with `counted`.
    pub fn recent_plays(&self, limit: u32) -> Result<Vec<PlayRow>> {
        Ok(collect(self.inner.recent_plays(limit)?))
    }

    pub fn recording_stats(&self, recording_id: String) -> Result<RecordingStats> {
        Ok(self.inner.recording_stats(&recording_id)?.into())
    }

    pub fn delete_history(&self, range: TimeRange) -> Result<u32> {
        Ok(self.inner.delete_history(range.into())?)
    }

    pub fn delete_all_history(&self) -> Result<u32> {
        Ok(self.inner.delete_all_history()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::{SourceDescriptor, SourceKind, open_library};

    #[test]
    fn record_query_and_delete_cross_the_ffi() {
        let library = open_library(":memory:".to_string()).unwrap();
        let scan = library
            .begin_scan(SourceDescriptor {
                kind: SourceKind::MediaStore,
                root: "primary".to_string(),
            })
            .unwrap();
        library
            .upsert_batch(
                scan.clone(),
                vec![crate::library::ScannedTrack {
                    uri: "content://1".to_string(),
                    title: "Song".to_string(),
                    artist: Some("Artist".to_string()),
                    album: Some("Album".to_string()),
                    album_artist: None,
                    track_no: None,
                    disc_no: None,
                    year: None,
                    duration_ms: Some(200_000),
                    codec: None,
                    bitrate: None,
                    sample_rate: None,
                    size: None,
                    mtime: None,
                    mbid: None,
                    path: None,
                    audio_hash: None,
                    genres: None,
                }],
            )
            .unwrap();
        library.finish_scan(scan).unwrap();
        let recording_id = library
            .tracks("Artist".to_string(), Some("Album".to_string()))
            .unwrap()[0]
            .id
            .clone();

        let history = open_listening_history(library);
        let play = PlayRecord {
            recording_id: recording_id.clone(),
            started_at: 1_000,
            ended_at: 201_000,
            played_ms: 200_000,
            track_ms: 200_000,
            end_reason: EndReason::Completed,
            context_playlist_id: None,
        };
        history.record_play(play.clone()).unwrap();
        // A skip: stored, adds to listening time, but doesn't count.
        history
            .record_play(PlayRecord {
                started_at: 300_000,
                ended_at: 310_000,
                played_ms: 10_000,
                end_reason: EndReason::Skipped,
                ..play.clone()
            })
            .unwrap();
        assert_eq!(
            history.record_play(PlayRecord {
                ended_at: 0,
                ..play.clone()
            }),
            Err(HistoryError::InvalidPlay {
                detail: "ended_at must not be before started_at".to_string()
            })
        );
        assert_eq!(
            history.record_play(PlayRecord {
                recording_id: "missing".to_string(),
                ..play
            }),
            Err(HistoryError::UnknownRecording)
        );

        let all = TimeRange {
            from_ms: 0,
            to_ms: i64::MAX,
        };
        assert_eq!(history.play_count(all).unwrap(), 1);
        assert_eq!(history.listening_time_ms(all).unwrap(), 210_000);
        let counted: Vec<bool> = history
            .recent_plays(10)
            .unwrap()
            .iter()
            .map(|row| row.counted)
            .collect();
        assert_eq!(counted, vec![false, true]);
        assert_eq!(
            history.top_artists(all, 5).unwrap(),
            vec![ArtistPlays {
                artist: "Artist".to_string(),
                play_count: 1,
                listening_ms: 210_000,
            }]
        );
        assert_eq!(
            history.recording_stats(recording_id.clone()).unwrap(),
            RecordingStats {
                play_count: 1,
                last_played_at: Some(1_000),
            }
        );
        assert_eq!(
            history.plays_by_day(all, 900),
            Err(HistoryError::InvalidUtcOffset)
        );
        assert!(counts_as_play(15_000, 30_000));
        // One skip so far: below the minimum of two.
        assert_eq!(history.most_skipped(all, 5).unwrap(), vec![]);
        assert_eq!(
            history.summary(all).unwrap(),
            ListeningSummary {
                play_count: 1,
                listening_ms: 210_000,
            }
        );
        assert_eq!(history.new_recordings(all).unwrap(), 1);
        assert_eq!(
            history
                .new_recordings(TimeRange {
                    from_ms: 2_000,
                    to_ms: i64::MAX,
                })
                .unwrap(),
            0
        );
        assert_eq!(
            history.listening_streak(86_400_000, 0).unwrap(),
            ListeningStreak {
                current: 1,
                best: 1,
            }
        );
        assert_eq!(
            history.listening_streak(0, 900),
            Err(HistoryError::InvalidUtcOffset)
        );
        history
            .record_play(PlayRecord {
                recording_id: recording_id.clone(),
                started_at: 400_000,
                ended_at: 410_000,
                played_ms: 10_000,
                track_ms: 200_000,
                end_reason: EndReason::Skipped,
                context_playlist_id: None,
            })
            .unwrap();
        assert_eq!(
            history.most_skipped(all, 5).unwrap(),
            vec![RecordingSkips {
                recording_id: Some(recording_id),
                title: "Song".to_string(),
                artist: "Artist".to_string(),
                skips: 2,
            }]
        );
        assert_eq!(history.delete_all_history().unwrap(), 3);
    }
}
