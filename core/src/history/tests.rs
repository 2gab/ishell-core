// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use crate::library::{Library, ScanId, ScannedTrack, SourceDescriptor, SourceKind};
use crate::playlist::{PlaylistStore as _, SqlitePlaylistStore};

const MIN: i64 = 60_000;
/// 2026-03-11T00:00:00Z.
const MAR_11: i64 = 1_773_187_200_000;
const HOUR: i64 = 3_600_000;
const DAY: i64 = 86_400_000;

fn scanned(uri: &str, title: &str, artist: &str, album: &str, duration_ms: i64) -> ScannedTrack {
    ScannedTrack {
        uri: uri.to_string(),
        title: title.to_string(),
        artist: Some(artist.to_string()),
        album: Some(album.to_string()),
        album_artist: None,
        track_no: Some(1),
        disc_no: Some(1),
        year: Some(2001),
        duration_ms: Some(duration_ms),
        codec: Some("flac".to_string()),
        bitrate: None,
        sample_rate: None,
        size: Some(1_000),
        mtime: Some(1_000),
        mbid: None,
    }
}

fn source(root: &str) -> SourceDescriptor {
    SourceDescriptor {
        kind: SourceKind::MediaStore,
        root: root.to_string(),
    }
}

fn scan(lib: &Library, root: &str, tracks: Vec<ScannedTrack>) {
    let id: ScanId = lib.begin_scan(source(root)).unwrap();
    lib.upsert_batch(&id, tracks).unwrap();
    lib.finish_scan(id).unwrap();
}

fn id_of(lib: &Library, artist: &str, album: &str, title: &str) -> String {
    lib.tracks(artist, Some(album))
        .unwrap()
        .into_iter()
        .find(|track| track.title == title)
        .unwrap_or_else(|| panic!("no track {title}"))
        .id
}

/// A library with three 4-minute tracks: two by Artist A on "Alpha", one
/// by Artist B on "Beta".
fn setup() -> (Library, ListeningHistory, String, String, String) {
    let lib = Library::open(":memory:").unwrap();
    scan(
        &lib,
        "primary",
        vec![
            scanned("content://a1", "One", "Artist A", "Alpha", 4 * MIN),
            scanned("content://a2", "Two", "Artist A", "Alpha", 4 * MIN),
            scanned("content://b1", "Three", "Artist B", "Beta", 4 * MIN),
        ],
    );
    let one = id_of(&lib, "Artist A", "Alpha", "One");
    let two = id_of(&lib, "Artist A", "Alpha", "Two");
    let three = id_of(&lib, "Artist B", "Beta", "Three");
    let history = ListeningHistory::new(lib.shared_connection());
    (lib, history, one, two, three)
}

/// A play of `recording_id` starting at `started_at`, heard for
/// `played_ms` of a `track_ms` track, with no pauses.
fn play(recording_id: &str, started_at: i64, played_ms: i64, track_ms: i64) -> PlayRecord {
    PlayRecord {
        recording_id: recording_id.to_string(),
        started_at,
        ended_at: started_at + played_ms,
        played_ms,
        track_ms,
        end_reason: if played_ms >= track_ms {
            EndReason::Completed
        } else {
            EndReason::Skipped
        },
        context_playlist_id: None,
    }
}

/// A full (counted) play of a 4-minute track.
fn full(recording_id: &str, started_at: i64) -> PlayRecord {
    play(recording_id, started_at, 4 * MIN, 4 * MIN)
}

fn raw_play_count(lib: &Library) -> i64 {
    lib.shared_connection()
        .lock()
        .unwrap()
        .query_row("SELECT COUNT(*) FROM play", [], |row| row.get(0))
        .unwrap()
}

fn range(from_ms: i64, to_ms: i64) -> TimeRange {
    TimeRange { from_ms, to_ms }
}

// --- record_play validation -------------------------------------------------

#[test]
fn record_play_rejects_impossible_events() {
    let (lib, history, one, _, _) = setup();
    let base = full(&one, MAR_11);

    let cases = [
        PlayRecord {
            started_at: -1,
            ended_at: 1,
            played_ms: 1,
            ..base.clone()
        },
        PlayRecord {
            ended_at: MAR_11 - 1,
            played_ms: 0,
            ..base.clone()
        },
        PlayRecord {
            played_ms: -1,
            ..base.clone()
        },
        PlayRecord {
            track_ms: -1,
            ..base.clone()
        },
        // One millisecond more listening than wall-clock time.
        PlayRecord {
            played_ms: base.ended_at - base.started_at + 1,
            ..base.clone()
        },
    ];
    for case in cases {
        assert!(
            matches!(
                history.record_play(case.clone()),
                Err(HistoryError::InvalidPlay(_))
            ),
            "{case:?} should be rejected"
        );
    }

    assert_eq!(
        history.record_play(PlayRecord {
            recording_id: "no-such-recording".to_string(),
            ..base.clone()
        }),
        Err(HistoryError::UnknownRecording)
    );
    assert_eq!(raw_play_count(&lib), 0);
}

#[test]
fn record_play_accepts_paused_plays_and_stores_uncounted_ones() {
    let (lib, history, one, _, _) = setup();
    // Paused for an hour in the middle: wall-clock span far exceeds
    // played_ms, which is fine.
    let paused = PlayRecord {
        ended_at: MAR_11 + HOUR + 4 * MIN,
        ..full(&one, MAR_11)
    };
    let id = history.record_play(paused).unwrap();
    assert_eq!(id.len(), 26);
    // played_ms == ended_at - started_at exactly is valid too.
    history.record_play(full(&one, MAR_11 + 2 * HOUR)).unwrap();
    // A 5-second skip is stored (raw event), just never counted.
    history
        .record_play(play(&one, MAR_11 + 3 * HOUR, 5_000, 4 * MIN))
        .unwrap();

    assert_eq!(raw_play_count(&lib), 3);
    assert_eq!(history.play_count(TimeRange::ALL).unwrap(), 2);
}

#[test]
fn play_ids_sort_by_started_at() {
    let (_, history, one, _, _) = setup();
    let late = history.record_play(full(&one, MAR_11 + DAY)).unwrap();
    let early = history.record_play(full(&one, MAR_11)).unwrap();
    assert!(early < late);
}

// --- the counting rule --------------------------------------------------------

#[test]
fn counting_rule_thresholds() {
    // Half of the track.
    assert!(counts_as_play(60_000, 120_000));
    assert!(!counts_as_play(59_999, 120_000));
    // Four minutes, even when that's under half of a long track.
    assert!(counts_as_play(4 * MIN, 20 * MIN));
    assert!(!counts_as_play(4 * MIN - 1, 20 * MIN));
    // Under 30 seconds never counts, even played in full.
    assert!(!counts_as_play(29_999, 29_999));
    assert!(counts_as_play(15_000, 30_000));
    assert!(!counts_as_play(0, 0));
}

#[test]
fn counting_rule_sql_agrees_with_rust() {
    let conn = Connection::open_in_memory().unwrap();
    let samples = [
        0,
        1,
        14_999,
        15_000,
        29_999,
        30_000,
        59_999,
        60_000,
        120_000,
        4 * MIN - 1,
        4 * MIN,
        8 * MIN - 2,
        8 * MIN,
        20 * MIN,
    ];
    let sql = format!(
        "SELECT {} FROM (SELECT ?1 AS played_ms, ?2 AS track_ms) p",
        counts_as_play_sql("p")
    );
    for &track_ms in &samples {
        for &played_ms in &samples {
            let in_sql: bool = conn
                .query_row(&sql, (played_ms, track_ms), |row| row.get(0))
                .unwrap();
            assert_eq!(
                in_sql,
                counts_as_play(played_ms, track_ms),
                "played_ms={played_ms} track_ms={track_ms}"
            );
        }
    }
}

#[test]
fn every_count_applies_the_rule_and_every_time_is_raw() {
    let (_, history, one, _, _) = setup();
    // One counted play and three that aren't: under half, under 30 s
    // track, and a full play of a 29.999 s track.
    history.record_play(full(&one, MAR_11)).unwrap();
    history
        .record_play(play(&one, MAR_11 + HOUR, MIN, 4 * MIN))
        .unwrap();
    history
        .record_play(play(&one, MAR_11 + 2 * HOUR, 10_000, 20_000))
        .unwrap();
    history
        .record_play(play(&one, MAR_11 + 3 * HOUR, 29_999, 29_999))
        .unwrap();
    // Time is raw everywhere: all four events' played_ms.
    let raw = 4 * MIN + MIN + 10_000 + 29_999;

    let all = TimeRange::ALL;
    assert_eq!(history.play_count(all).unwrap(), 1);
    assert_eq!(history.listening_time_ms(all).unwrap(), raw);

    let top = &history.top_recordings(all, 10).unwrap()[0];
    assert_eq!((top.play_count, top.listening_ms), (1, raw));
    let artist = &history.top_artists(all, 10).unwrap()[0];
    assert_eq!((artist.play_count, artist.listening_ms), (1, raw));
    let album = &history.top_albums(all, 10).unwrap()[0];
    assert_eq!((album.play_count, album.listening_ms), (1, raw));
    let day = &history.plays_by_day(all, 0).unwrap()[0];
    assert_eq!((day.play_count, day.listening_ms), (1, raw));
    let hours = history.plays_by_hour(all, 0).unwrap();
    assert_eq!(hours.iter().map(|h| h.play_count).sum::<u32>(), 1);
    assert_eq!(hours.iter().map(|h| h.listening_ms).sum::<i64>(), raw);
    // Per hour: the counted play at 00:00, a skip at 01:00.
    assert_eq!((hours[0].play_count, hours[0].listening_ms), (1, 4 * MIN));
    assert_eq!((hours[1].play_count, hours[1].listening_ms), (0, MIN));

    // recent_plays lists every raw event, flagging which one counted.
    let counted: Vec<bool> = history
        .recent_plays(10)
        .unwrap()
        .iter()
        .map(|row| row.counted)
        .collect();
    assert_eq!(counted, vec![false, false, false, true]);
    assert_eq!(
        history.recording_stats(&one).unwrap(),
        RecordingStats {
            play_count: 1,
            last_played_at: Some(MAR_11),
        }
    );
}

// --- queries ------------------------------------------------------------------

/// Day 0 (Mar 11): One x3, Two x1, Three x2 (all full, 4 min).
/// Day 1 (Mar 12): Three x1 of 3 min (counted: over half).
fn seed_known(history: &ListeningHistory, one: &str, two: &str, three: &str) {
    for i in 0..3 {
        history.record_play(full(one, MAR_11 + i * HOUR)).unwrap();
    }
    history.record_play(full(two, MAR_11 + 4 * HOUR)).unwrap();
    for i in 0..2 {
        history
            .record_play(full(three, MAR_11 + (5 + i) * HOUR))
            .unwrap();
    }
    history
        .record_play(play(three, MAR_11 + DAY + HOUR, 3 * MIN, 4 * MIN))
        .unwrap();
}

#[test]
fn play_count_and_listening_time_use_half_open_ranges() {
    let (_, history, one, two, three) = setup();
    seed_known(&history, &one, &two, &three);

    assert_eq!(history.play_count(TimeRange::ALL).unwrap(), 7);
    assert_eq!(
        history.listening_time_ms(TimeRange::ALL).unwrap(),
        6 * 4 * MIN + 3 * MIN
    );
    // [Mar 11, Mar 12): day 0 only.
    let day0 = range(MAR_11, MAR_11 + DAY);
    assert_eq!(history.play_count(day0).unwrap(), 6);
    assert_eq!(history.listening_time_ms(day0).unwrap(), 6 * 4 * MIN);
    // `from` is inclusive, `to` exclusive: a range ending exactly at the
    // first play's start excludes it, one starting there includes it.
    assert_eq!(history.play_count(range(0, MAR_11)).unwrap(), 0);
    assert_eq!(history.play_count(range(MAR_11, MAR_11 + 1)).unwrap(), 1);
    assert_eq!(history.play_count(range(MAR_11, MAR_11)).unwrap(), 0);
    assert_eq!(
        history.play_count(range(MAR_11 + 1, MAR_11)),
        Err(HistoryError::InvalidRange)
    );
    assert_eq!(
        history.listening_time_ms(range(MAR_11 + 1, MAR_11)),
        Err(HistoryError::InvalidRange)
    );
}

#[test]
fn time_is_raw_everywhere_while_counts_and_rankings_follow_the_rule() {
    let (_, history, one, two, three) = setup();
    seed_known(&history, &one, &two, &three);
    // Day 0: two skips that don't count -- 20 s of One, 1 min of Two.
    history
        .record_play(play(&one, MAR_11 + 10 * HOUR, 20_000, 4 * MIN))
        .unwrap();
    history
        .record_play(play(&two, MAR_11 + 11 * HOUR, MIN, 4 * MIN))
        .unwrap();
    // Day 2: a counted One, and a skip of Three (Artist B, album Beta).
    history.record_play(full(&one, MAR_11 + 2 * DAY)).unwrap();
    history
        .record_play(play(&three, MAR_11 + 2 * DAY + HOUR, 30_000, 4 * MIN))
        .unwrap();
    // Day 3: nothing but a skip.
    history
        .record_play(play(&two, MAR_11 + 3 * DAY, 15_000, 4 * MIN))
        .unwrap();

    // Day 0: counts ignore the skips, times include them, and the ranking
    // still goes by counted plays (Two has 5 min heard but 1 play, so it
    // stays below Three's 2 plays / 8 min).
    let day0 = range(MAR_11, MAR_11 + DAY);
    assert_eq!(history.play_count(day0).unwrap(), 6);
    assert_eq!(
        history.listening_time_ms(day0).unwrap(),
        24 * MIN + 20_000 + MIN
    );
    let top0 = history.top_recordings(day0, 10).unwrap();
    let top: Vec<(&str, u32, i64)> = top0
        .iter()
        .map(|row| (row.title.as_str(), row.play_count, row.listening_ms))
        .collect();
    assert_eq!(
        top,
        vec![
            ("One", 3, 12 * MIN + 20_000),
            ("Three", 2, 8 * MIN),
            ("Two", 1, 5 * MIN),
        ]
    );
    assert_eq!(
        history.top_artists(day0, 10).unwrap(),
        vec![
            ArtistPlays {
                artist: "Artist A".to_string(),
                play_count: 4,
                listening_ms: 17 * MIN + 20_000,
            },
            ArtistPlays {
                artist: "Artist B".to_string(),
                play_count: 2,
                listening_ms: 8 * MIN,
            },
        ]
    );
    assert_eq!(
        history.top_albums(day0, 1).unwrap()[0],
        AlbumPlays {
            album: "Alpha".to_string(),
            artist: "Artist A".to_string(),
            play_count: 4,
            listening_ms: 17 * MIN + 20_000,
        }
    );

    // Day 2: groups with no counted play (Three / Artist B / Beta) are left
    // out of every ranking, skipped time and all.
    let day2 = range(MAR_11 + 2 * DAY, MAR_11 + 3 * DAY);
    let top2 = history.top_recordings(day2, 10).unwrap();
    assert_eq!(top2.len(), 1);
    assert_eq!((top2[0].title.as_str(), top2[0].play_count), ("One", 1));
    assert_eq!(top2[0].listening_ms, 4 * MIN);
    assert_eq!(history.top_artists(day2, 10).unwrap().len(), 1);
    assert_eq!(history.top_albums(day2, 10).unwrap().len(), 1);
    // Day 3 has no counted play at all: no ranking rows.
    let day3 = range(MAR_11 + 3 * DAY, MAR_11 + 4 * DAY);
    assert!(history.top_recordings(day3, 10).unwrap().is_empty());
    assert!(history.top_artists(day3, 10).unwrap().is_empty());
    assert!(history.top_albums(day3, 10).unwrap().is_empty());

    // plays_by_day keeps a skip-only day (count 0, time > 0), and its
    // times add up to listening_time_ms; so do plays_by_hour's.
    let by_day = history.plays_by_day(TimeRange::ALL, 0).unwrap();
    assert_eq!(
        by_day
            .iter()
            .map(|d| (d.day.as_str(), d.play_count, d.listening_ms))
            .collect::<Vec<_>>(),
        vec![
            ("2026-03-11", 6, 24 * MIN + 20_000 + MIN),
            ("2026-03-12", 1, 3 * MIN),
            ("2026-03-13", 1, 4 * MIN + 30_000),
            ("2026-03-14", 0, 15_000),
        ]
    );
    let total = history.listening_time_ms(TimeRange::ALL).unwrap();
    assert_eq!(by_day.iter().map(|d| d.listening_ms).sum::<i64>(), total);
    let by_hour = history.plays_by_hour(TimeRange::ALL, 0).unwrap();
    assert_eq!(by_hour.iter().map(|h| h.listening_ms).sum::<i64>(), total);
    assert_eq!(
        by_hour.iter().map(|h| h.play_count).sum::<u32>(),
        history.play_count(TimeRange::ALL).unwrap()
    );

    assert_eq!(history.recording_stats(&two).unwrap().play_count, 1);

    let recent = history.recent_plays(3).unwrap();
    assert_eq!(
        recent
            .iter()
            .map(|row| (row.started_at, row.counted))
            .collect::<Vec<_>>(),
        vec![
            (MAR_11 + 3 * DAY, false),
            (MAR_11 + 2 * DAY + HOUR, false),
            (MAR_11 + 2 * DAY, true),
        ]
    );
}

#[test]
fn top_recordings_ranks_by_count_then_time() {
    let (_, history, one, two, three) = setup();
    seed_known(&history, &one, &two, &three);

    let top = history.top_recordings(TimeRange::ALL, 10).unwrap();
    let summary: Vec<(&str, u32, i64)> = top
        .iter()
        .map(|row| (row.title.as_str(), row.play_count, row.listening_ms))
        .collect();
    // One and Three tie at 3 plays; One has more listening time.
    assert_eq!(
        summary,
        vec![
            ("One", 3, 12 * MIN),
            ("Three", 3, 11 * MIN),
            ("Two", 1, 4 * MIN),
        ]
    );
    assert_eq!(top[0].recording_id.as_deref(), Some(one.as_str()));
    assert_eq!(top[0].artist, "Artist A");
    assert_eq!(top[0].album.as_deref(), Some("Alpha"));
    assert!(top.iter().all(|row| row.available));

    assert_eq!(history.top_recordings(TimeRange::ALL, 1).unwrap().len(), 1);
    let day1 = history
        .top_recordings(range(MAR_11 + DAY, MAR_11 + 2 * DAY), 10)
        .unwrap();
    assert_eq!(day1.len(), 1);
    assert_eq!(day1[0].title, "Three");
}

#[test]
fn top_artists_and_albums_aggregate_with_count_and_time() {
    let (_, history, one, two, three) = setup();
    seed_known(&history, &one, &two, &three);

    assert_eq!(
        history.top_artists(TimeRange::ALL, 10).unwrap(),
        vec![
            ArtistPlays {
                artist: "Artist A".to_string(),
                play_count: 4,
                listening_ms: 16 * MIN,
            },
            ArtistPlays {
                artist: "Artist B".to_string(),
                play_count: 3,
                listening_ms: 11 * MIN,
            },
        ]
    );
    assert_eq!(
        history.top_albums(TimeRange::ALL, 1).unwrap(),
        vec![AlbumPlays {
            album: "Alpha".to_string(),
            artist: "Artist A".to_string(),
            play_count: 4,
            listening_ms: 16 * MIN,
        }]
    );
    assert_eq!(history.top_albums(TimeRange::ALL, 10).unwrap().len(), 2);
}

#[test]
fn top_albums_skips_untagged_albums() {
    let lib = Library::open(":memory:").unwrap();
    let mut untagged = scanned("content://x", "Loose", "Artist", "", 4 * MIN);
    untagged.album = None;
    scan(&lib, "primary", vec![untagged]);
    let id = lib.tracks("Artist", None).unwrap()[0].id.clone();
    let history = ListeningHistory::new(lib.shared_connection());
    history.record_play(full(&id, MAR_11)).unwrap();

    assert!(history.top_albums(TimeRange::ALL, 10).unwrap().is_empty());
    assert_eq!(history.top_artists(TimeRange::ALL, 10).unwrap().len(), 1);
}

#[test]
fn plays_by_day_buckets_in_the_users_timezone() {
    let (_, history, one, two, three) = setup();
    seed_known(&history, &one, &two, &three);

    assert_eq!(
        history.plays_by_day(TimeRange::ALL, 0).unwrap(),
        vec![
            DayPlays {
                day: "2026-03-11".to_string(),
                play_count: 6,
                listening_ms: 24 * MIN,
            },
            DayPlays {
                day: "2026-03-12".to_string(),
                play_count: 1,
                listening_ms: 3 * MIN,
            },
        ]
    );
}

#[test]
fn a_2330_play_in_utc_minus_3_lands_on_its_local_day() {
    let (_, history, one, _, _) = setup();
    // 2026-03-10 23:30 in UTC-3 is 2026-03-11 02:30 UTC.
    history
        .record_play(full(&one, MAR_11 + 2 * HOUR + 30 * MIN))
        .unwrap();

    let local = history.plays_by_day(TimeRange::ALL, -180).unwrap();
    assert_eq!(local.len(), 1);
    assert_eq!(local[0].day, "2026-03-10");
    assert_eq!(
        history.plays_by_day(TimeRange::ALL, 0).unwrap()[0].day,
        "2026-03-11"
    );

    let hours = history.plays_by_hour(TimeRange::ALL, -180).unwrap();
    assert_eq!(hours[23].play_count, 1);
    assert_eq!(
        history.plays_by_hour(TimeRange::ALL, 0).unwrap()[2].play_count,
        1
    );
    // East of UTC too: +05:30 -> 08:00 local on Mar 11.
    assert_eq!(
        history.plays_by_hour(TimeRange::ALL, 330).unwrap()[8].play_count,
        1
    );
}

#[test]
fn plays_by_hour_returns_all_24_hours() {
    let (_, history, one, two, three) = setup();
    seed_known(&history, &one, &two, &three);

    let hours = history.plays_by_hour(TimeRange::ALL, 0).unwrap();
    assert_eq!(hours.len(), 24);
    assert!(hours.iter().enumerate().all(|(i, h)| h.hour == i as u32));
    let counts: Vec<u32> = hours.iter().map(|h| h.play_count).collect();
    // Hours 0, 1, 2, 4, 5, 6 on day 0, plus hour 1 again on day 1.
    let mut expected = vec![0; 24];
    for (hour, count) in [(0, 1), (1, 2), (2, 1), (4, 1), (5, 1), (6, 1)] {
        expected[hour] = count;
    }
    assert_eq!(counts, expected);
    assert_eq!(hours[1].listening_ms, 4 * MIN + 3 * MIN);
}

#[test]
fn offsets_outside_utc_range_are_rejected() {
    let (_, history, ..) = setup();
    assert_eq!(
        history.plays_by_day(TimeRange::ALL, -721),
        Err(HistoryError::InvalidUtcOffset)
    );
    assert_eq!(
        history.plays_by_hour(TimeRange::ALL, 841),
        Err(HistoryError::InvalidUtcOffset)
    );
    assert!(history.plays_by_day(TimeRange::ALL, 840).is_ok());
}

#[test]
fn recent_plays_newest_first_with_all_fields() {
    let (_, history, one, two, three) = setup();
    seed_known(&history, &one, &two, &three);
    let with_context = PlayRecord {
        context_playlist_id: Some("playlist-1".to_string()),
        end_reason: EndReason::Stopped,
        ..full(&two, MAR_11 + 2 * DAY)
    };
    let id = history.record_play(with_context).unwrap();

    let recent = history.recent_plays(3).unwrap();
    assert_eq!(recent.len(), 3);
    assert_eq!(
        recent[0],
        PlayRow {
            id,
            recording_id: Some(two.clone()),
            title: "Two".to_string(),
            artist: "Artist A".to_string(),
            album: Some("Alpha".to_string()),
            started_at: MAR_11 + 2 * DAY,
            ended_at: MAR_11 + 2 * DAY + 4 * MIN,
            played_ms: 4 * MIN,
            track_ms: 4 * MIN,
            end_reason: EndReason::Stopped,
            context_playlist_id: Some("playlist-1".to_string()),
            available: true,
            counted: true,
        }
    );
    assert_eq!(recent[1].started_at, MAR_11 + DAY + HOUR);
    assert_eq!(recent[2].started_at, MAR_11 + 6 * HOUR);
}

#[test]
fn recording_stats_counts_and_last_played() {
    let (_, history, one, two, three) = setup();
    seed_known(&history, &one, &two, &three);

    assert_eq!(
        history.recording_stats(&three).unwrap(),
        RecordingStats {
            play_count: 3,
            last_played_at: Some(MAR_11 + DAY + HOUR),
        }
    );
    assert_eq!(
        history.recording_stats("never-played").unwrap(),
        RecordingStats {
            play_count: 0,
            last_played_at: None,
        }
    );
}

// --- history vs. the library changing ------------------------------------------

#[test]
fn history_survives_an_unchanged_rescan_and_follows_tag_edits() {
    let (lib, history, one, two, three) = setup();
    seed_known(&history, &one, &two, &three);

    // Same files, but "One" got its artist tag fixed (size/mtime changed).
    let mut retagged = scanned("content://a1", "One", "Artist B", "Beta", 4 * MIN);
    retagged.size = Some(2_000);
    scan(
        &lib,
        "primary",
        vec![
            retagged,
            scanned("content://a2", "Two", "Artist A", "Alpha", 4 * MIN),
            scanned("content://b1", "Three", "Artist B", "Beta", 4 * MIN),
        ],
    );

    assert_eq!(history.play_count(TimeRange::ALL).unwrap(), 7);
    assert_eq!(history.recording_stats(&one).unwrap().play_count, 3);
    // Live metadata wins: One's plays now count for Artist B.
    let artists = history.top_artists(TimeRange::ALL, 10).unwrap();
    assert_eq!(artists[0].artist, "Artist B");
    assert_eq!(artists[0].play_count, 6);
}

#[test]
fn plays_of_a_removed_recording_stay_counted_and_relink_when_it_returns() {
    let (lib, history, one, two, three) = setup();
    seed_known(&history, &one, &two, &three);

    // "One" disappears from the library.
    scan(
        &lib,
        "primary",
        vec![
            scanned("content://a2", "Two", "Artist A", "Alpha", 4 * MIN),
            scanned("content://b1", "Three", "Artist B", "Beta", 4 * MIN),
        ],
    );
    assert!(lib.track(&one).unwrap().is_none());

    assert_eq!(history.play_count(TimeRange::ALL).unwrap(), 7);
    let top = history.top_recordings(TimeRange::ALL, 10).unwrap();
    assert_eq!(top[0].title, "One");
    assert_eq!(top[0].play_count, 3);
    assert_eq!(top[0].recording_id, None);
    assert!(!top[0].available);
    assert_eq!(top[0].artist, "Artist A");
    assert_eq!(
        history.top_artists(TimeRange::ALL, 1).unwrap()[0].play_count,
        4
    );
    assert!(
        history
            .recent_plays(10)
            .unwrap()
            .iter()
            .any(|row| !row.available)
    );

    // It comes back at a new URI (moved file) -> a new recording id, and
    // the orphaned plays follow it.
    scan(
        &lib,
        "primary",
        vec![
            scanned(
                "content://moved/a1",
                "One",
                "Artist A",
                "Alpha",
                4 * MIN + 500,
            ),
            scanned("content://a2", "Two", "Artist A", "Alpha", 4 * MIN),
            scanned("content://b1", "Three", "Artist B", "Beta", 4 * MIN),
        ],
    );
    let new_one = id_of(&lib, "Artist A", "Alpha", "One");
    assert_ne!(new_one, one);
    assert_eq!(
        history.recording_stats(&new_one).unwrap(),
        RecordingStats {
            play_count: 3,
            last_played_at: Some(MAR_11 + 2 * HOUR),
        }
    );
    let top = history.top_recordings(TimeRange::ALL, 10).unwrap();
    assert_eq!(top[0].recording_id.as_deref(), Some(new_one.as_str()));
    assert!(top.iter().all(|row| row.available));
}

#[test]
fn removing_a_source_keeps_its_plays() {
    let (lib, history, one, two, three) = setup();
    seed_known(&history, &one, &two, &three);
    let source_id = lib.sources().unwrap()[0].id.clone();
    lib.remove_source(&source_id).unwrap();

    assert_eq!(raw_play_count(&lib), 7);
    assert_eq!(history.play_count(TimeRange::ALL).unwrap(), 7);
    assert_eq!(history.top_albums(TimeRange::ALL, 10).unwrap().len(), 2);

    // Re-adding the source relinks everything.
    scan(
        &lib,
        "primary",
        vec![
            scanned("content://a1", "One", "Artist A", "Alpha", 4 * MIN),
            scanned("content://a2", "Two", "Artist A", "Alpha", 4 * MIN),
            scanned("content://b1", "Three", "Artist B", "Beta", 4 * MIN),
        ],
    );
    assert!(
        history
            .top_recordings(TimeRange::ALL, 10)
            .unwrap()
            .iter()
            .all(|row| row.available && row.recording_id.is_some())
    );
}

#[test]
fn orphaned_plays_of_untagged_tracks_never_relink() {
    let lib = Library::open(":memory:").unwrap();
    let mut untagged = scanned("content://x", "Song", "", "Album", 4 * MIN);
    untagged.artist = None;
    scan(&lib, "primary", vec![untagged.clone()]);
    let id = lib.tracks("unknown artist", Some("Album")).unwrap()[0]
        .id
        .clone();
    let history = ListeningHistory::new(lib.shared_connection());
    history.record_play(full(&id, MAR_11)).unwrap();

    scan(&lib, "primary", vec![]);
    untagged.uri = "content://y".to_string();
    scan(&lib, "primary", vec![untagged]);

    let top = history.top_recordings(TimeRange::ALL, 10).unwrap();
    assert_eq!(top.len(), 1);
    assert!(!top[0].available);
}

// --- deletion ---------------------------------------------------------------------

#[test]
fn delete_history_removes_only_the_range() {
    let (lib, history, one, two, three) = setup();
    seed_known(&history, &one, &two, &three);
    // An uncounted play inside the range is deleted too.
    history
        .record_play(play(&one, MAR_11 + 10 * HOUR, 1_000, 4 * MIN))
        .unwrap();

    let deleted = history
        .delete_history(range(MAR_11 + HOUR, MAR_11 + DAY))
        .unwrap();
    // Day 0 at hours 1, 2, 4, 5, 6 (5 plays) plus the uncounted one.
    assert_eq!(deleted, 6);
    assert_eq!(raw_play_count(&lib), 2);
    let left: Vec<i64> = history
        .recent_plays(10)
        .unwrap()
        .iter()
        .map(|row| row.started_at)
        .collect();
    assert_eq!(left, vec![MAR_11 + DAY + HOUR, MAR_11]);
    assert_eq!(
        history.delete_history(range(1, 0)),
        Err(HistoryError::InvalidRange)
    );
}

#[test]
fn delete_all_history_empties_it_and_leaves_the_library_alone() {
    let (lib, history, one, two, three) = setup();
    seed_known(&history, &one, &two, &three);

    assert_eq!(history.delete_all_history().unwrap(), 7);
    assert_eq!(raw_play_count(&lib), 0);
    assert_eq!(history.play_count(TimeRange::ALL).unwrap(), 0);
    assert!(history.recent_plays(10).unwrap().is_empty());
    assert_eq!(lib.artists().unwrap().len(), 2);
}

// --- migration ------------------------------------------------------------------

#[test]
fn migration_0003_applies_cleanly_over_an_0002_database_with_existing_data() {
    let db_path = std::env::temp_dir().join(format!(
        "ishell-history-migration-{}.sqlite3",
        ulid::new_ulid()
    ));
    let path = db_path.to_str().unwrap().to_string();

    {
        // A device that already ran 0001 + 0002 before 0003 existed, with
        // a recording in it.
        let conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        conn.execute_batch(include_str!("../library/migrations/0001_init.sql"))
            .unwrap();
        conn.execute_batch(include_str!("../library/migrations/0002_playlists.sql"))
            .unwrap();
        conn.pragma_update(None, "user_version", 2i64).unwrap();
        conn.execute_batch(
            "INSERT INTO recording
                (id, title, title_sort, effective_artist, effective_artist_sort, album,
                 album_sort, duration_ms, added_at, updated_at)
             VALUES ('rec-1', 'Legacy Track', 'legacy track', 'Legacy Artist', 'legacy artist',
                     'Legacy Album', 'legacy album', 240000, 0, 0);
             INSERT INTO source (id, kind, root, added_at, scan_seq)
             VALUES ('src-1', 'file', 'legacy-root', 0, 1);
             INSERT INTO location (recording_id, source_id, uri, size, mtime, last_seen_scan)
             VALUES ('rec-1', 'src-1', 'file:///legacy.mp3', 123, 0, 1);",
        )
        .unwrap();
    }

    let lib = Library::open(&path).unwrap();
    assert_eq!(
        lib.tracks("Legacy Artist", Some("Legacy Album"))
            .unwrap()
            .len(),
        1
    );
    let history = ListeningHistory::new(lib.shared_connection());
    history.record_play(full("rec-1", MAR_11)).unwrap();
    assert_eq!(
        history.top_albums(TimeRange::ALL, 1).unwrap()[0].album,
        "Legacy Album"
    );

    drop(history);
    drop(lib);
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", db_path.display()));
    }
}

// --- load -----------------------------------------------------------------------

// --- stats mode: plays_by_hour, summary, new_recordings, streaks -----------

#[test]
fn plays_by_hour_on_an_empty_history_is_24_zero_hours() {
    let (_, history, ..) = setup();
    let hours = history.plays_by_hour(TimeRange::ALL, -180).unwrap();
    assert_eq!(
        hours,
        (0..24)
            .map(|hour| HourPlays {
                hour,
                play_count: 0,
                listening_ms: 0,
            })
            .collect::<Vec<_>>()
    );
}

#[test]
fn a_play_crossing_local_midnight_belongs_to_the_hour_and_day_it_started() {
    let (_, history, one, ..) = setup();
    // 2026-03-10 23:50 in UTC-3 (= 2026-03-11 02:50 UTC): 4 min heard, but
    // paused long enough that it ends at 00:20 the next local day.
    let started_at = MAR_11 + 2 * HOUR + 50 * MIN;
    history
        .record_play(PlayRecord {
            ended_at: started_at + 30 * MIN,
            ..full(&one, started_at)
        })
        .unwrap();

    let hours = history.plays_by_hour(TimeRange::ALL, -180).unwrap();
    assert_eq!(hours[23].play_count, 1);
    assert_eq!(hours[23].listening_ms, 4 * MIN);
    assert_eq!(hours[0].play_count, 0);
    assert_eq!(hours[0].listening_ms, 0);
    let days = history.plays_by_day(TimeRange::ALL, -180).unwrap();
    assert_eq!(days.len(), 1);
    assert_eq!(days[0].day, "2026-03-10");
    // The streak sees the same local day: "today" Mar 10 local has a play.
    let mar_10_noon_local = MAR_11 - 12 * HOUR + 3 * HOUR;
    assert_eq!(
        history
            .listening_streak(mar_10_noon_local, -180)
            .unwrap()
            .current,
        1
    );
}

#[test]
fn plays_by_hour_times_are_raw_and_counts_follow_the_rule() {
    let (_, history, one, two, _) = setup();
    history.record_play(full(&one, MAR_11 + 9 * HOUR)).unwrap();
    // Same hour: a 20 s skip (raw time only) and a 30 s jingle heard whole
    // (too short to ever count).
    history
        .record_play(play(&two, MAR_11 + 9 * HOUR + 10 * MIN, 20_000, 4 * MIN))
        .unwrap();
    history
        .record_play(play(&two, MAR_11 + 9 * HOUR + 20 * MIN, 29_000, 29_000))
        .unwrap();

    let hour = &history.plays_by_hour(TimeRange::ALL, 0).unwrap()[9];
    assert_eq!(hour.play_count, 1);
    assert_eq!(hour.listening_ms, 4 * MIN + 20_000 + 29_000);
}

#[test]
fn summary_matches_play_count_and_listening_time() {
    let (_, history, one, two, three) = setup();
    assert_eq!(
        history.summary(TimeRange::ALL).unwrap(),
        ListeningSummary {
            play_count: 0,
            listening_ms: 0,
        }
    );
    seed_known(&history, &one, &two, &three);
    history
        .record_play(play(&one, MAR_11 + 8 * HOUR, 10_000, 4 * MIN))
        .unwrap();
    for r in [
        TimeRange::ALL,
        range(MAR_11, MAR_11 + DAY),
        range(MAR_11 + 3 * HOUR, MAR_11 + 3 * HOUR),
    ] {
        assert_eq!(
            history.summary(r).unwrap(),
            ListeningSummary {
                play_count: history.play_count(r).unwrap(),
                listening_ms: history.listening_time_ms(r).unwrap(),
            }
        );
    }
    assert_eq!(
        history.summary(range(MAR_11, MAR_11 + DAY)).unwrap(),
        ListeningSummary {
            play_count: 6,
            listening_ms: 24 * MIN + 10_000,
        }
    );
    assert_eq!(
        history.summary(range(2, 1)),
        Err(HistoryError::InvalidRange)
    );
}

#[test]
fn hours_days_and_summary_agree_for_the_same_range() {
    let (_, history, one, two, three) = setup();
    let ids = [&one, &two, &three];
    // 9 days of mixed plays at every hour, around midnight in both UTC and
    // UTC-3; every 4th is a skip and every 7th a short jingle.
    for i in 0..9 * 24i64 {
        let id = ids[(i % 3) as usize];
        let started_at = MAR_11 + i * HOUR + (i % 60) * MIN;
        let record = match i {
            _ if i % 4 == 0 => play(id, started_at, 15_000, 4 * MIN),
            _ if i % 7 == 0 => play(id, started_at, 20_000, 20_000),
            _ => full(id, started_at),
        };
        history.record_play(record).unwrap();
    }
    for offset in [-180, 0, 330] {
        for r in [
            TimeRange::ALL,
            range(MAR_11 + 2 * DAY + 3 * HOUR, MAR_11 + 6 * DAY),
        ] {
            let hours = history.plays_by_hour(r, offset).unwrap();
            let days = history.plays_by_day(r, offset).unwrap();
            let summary = history.summary(r).unwrap();
            assert_eq!(
                hours.iter().map(|h| h.play_count).sum::<u32>(),
                summary.play_count
            );
            assert_eq!(
                days.iter().map(|d| d.play_count).sum::<u32>(),
                summary.play_count
            );
            assert_eq!(
                hours.iter().map(|h| h.listening_ms).sum::<i64>(),
                summary.listening_ms
            );
            assert_eq!(
                days.iter().map(|d| d.listening_ms).sum::<i64>(),
                summary.listening_ms
            );
            assert!(summary.play_count > 0 && summary.listening_ms > 0);
        }
    }
}

#[test]
fn new_recordings_counts_first_counted_plays_of_all_time() {
    let (_, history, one, two, three) = setup();
    let week = range(MAR_11 + 7 * DAY, MAR_11 + 14 * DAY);
    assert_eq!(history.new_recordings(TimeRange::ALL).unwrap(), 0);

    // One: first heard before the week, played again in it -> not new.
    history.record_play(full(&one, MAR_11)).unwrap();
    history.record_play(full(&one, MAR_11 + 8 * DAY)).unwrap();
    // Two: only skipped before the week, first really played in it -> new.
    history
        .record_play(play(&two, MAR_11 + DAY, 10_000, 4 * MIN))
        .unwrap();
    history.record_play(full(&two, MAR_11 + 9 * DAY)).unwrap();
    // Three: only skipped, even in the week -> never heard, not new.
    history
        .record_play(play(&three, MAR_11 + 9 * DAY, 10_000, 4 * MIN))
        .unwrap();

    assert_eq!(history.new_recordings(week).unwrap(), 1);
    assert_eq!(history.new_recordings(TimeRange::ALL).unwrap(), 2);
    assert_eq!(
        history
            .new_recordings(range(MAR_11, MAR_11 + 7 * DAY))
            .unwrap(),
        1
    );
    // Half-open: a range ending exactly at One's first play excludes it.
    assert_eq!(history.new_recordings(range(0, MAR_11)).unwrap(), 0);
    assert_eq!(
        history.new_recordings(range(2, 1)),
        Err(HistoryError::InvalidRange)
    );
}

#[test]
fn new_recordings_ignores_orphaned_plays_and_follows_the_relink() {
    let (lib, history, one, two, three) = setup();
    let week = range(MAR_11 + 7 * DAY, MAR_11 + 14 * DAY);
    history.record_play(full(&one, MAR_11 + 8 * DAY)).unwrap();
    history.record_play(full(&two, MAR_11)).unwrap();
    assert_eq!(history.new_recordings(week).unwrap(), 1);

    // Both leave the library: their plays stay, but with no recording.
    scan(
        &lib,
        "primary",
        vec![scanned(
            "content://b1",
            "Three",
            "Artist B",
            "Beta",
            4 * MIN,
        )],
    );
    assert_eq!(history.play_count(TimeRange::ALL).unwrap(), 2);
    assert_eq!(history.new_recordings(TimeRange::ALL).unwrap(), 0);

    // Both come back (moved files, new ids); finish_scan relinks their
    // plays, so Two's old first play is found again and a new play of it
    // in the week does not make it "new".
    scan(
        &lib,
        "primary",
        vec![
            scanned("content://moved/a1", "One", "Artist A", "Alpha", 4 * MIN),
            scanned("content://moved/a2", "Two", "Artist A", "Alpha", 4 * MIN),
            scanned("content://b1", "Three", "Artist B", "Beta", 4 * MIN),
        ],
    );
    let new_two = id_of(&lib, "Artist A", "Alpha", "Two");
    assert_ne!(new_two, two);
    history
        .record_play(full(&new_two, MAR_11 + 10 * DAY))
        .unwrap();
    history
        .record_play(full(&three, MAR_11 + 10 * DAY))
        .unwrap();
    // One (relinked, first in the week) and Three (first ever) are new.
    assert_eq!(history.new_recordings(week).unwrap(), 2);
    assert_eq!(
        history.new_recordings(range(MAR_11, MAR_11 + DAY)).unwrap(),
        1
    );
}

/// Records one full play at noon UTC of each of `days` (day numbers
/// relative to Mar 11).
fn play_on_days(history: &ListeningHistory, id: &str, days: &[i64]) {
    for day in days {
        history
            .record_play(full(id, MAR_11 + day * DAY + 12 * HOUR))
            .unwrap();
    }
}

#[test]
fn listening_streak_of_an_empty_history_is_zero() {
    let (_, history, ..) = setup();
    assert_eq!(
        history.listening_streak(MAR_11, -180).unwrap(),
        ListeningStreak {
            current: 0,
            best: 0
        }
    );
    assert_eq!(
        history.listening_streak(MAR_11, 841),
        Err(HistoryError::InvalidUtcOffset)
    );
}

#[test]
fn listening_streak_holds_until_a_whole_day_passes_without_a_play() {
    let (_, history, one, ..) = setup();
    play_on_days(&history, &one, &[0, 1, 2]);
    let streak_on = |day: i64| {
        history
            .listening_streak(MAR_11 + day * DAY + 8 * HOUR, 0)
            .unwrap()
    };
    // Today (day 2) played.
    assert_eq!(streak_on(2).current, 3);
    // Day 3, nothing yet today: yesterday's streak still stands.
    assert_eq!(streak_on(3).current, 3);
    // Day 4: all of day 3 passed without a play -> broken.
    assert_eq!(
        streak_on(4),
        ListeningStreak {
            current: 0,
            best: 3
        }
    );
    // Mid-streak "now" (day 1): plays after today don't extend current.
    assert_eq!(
        streak_on(1),
        ListeningStreak {
            current: 2,
            best: 3
        }
    );
}

#[test]
fn a_one_day_gap_breaks_the_streak_and_best_outlives_it() {
    let (_, history, one, ..) = setup();
    // An old 5-day run, then a gap, then 2 days, a 1-day gap, and today.
    play_on_days(&history, &one, &[0, 1, 2, 3, 4, 10, 11, 13]);
    assert_eq!(
        history
            .listening_streak(MAR_11 + 13 * DAY + 20 * HOUR, 0)
            .unwrap(),
        ListeningStreak {
            current: 1,
            best: 5
        }
    );
}

#[test]
fn days_with_only_skips_break_the_streak() {
    let (_, history, one, ..) = setup();
    play_on_days(&history, &one, &[0, 2]);
    // Day 1: lots of listening, but only skips and too-short tracks.
    for i in 0..10 {
        history
            .record_play(play(&one, MAR_11 + DAY + i * HOUR, 30_000, 4 * MIN))
            .unwrap();
        history
            .record_play(play(&one, MAR_11 + DAY + i * HOUR + MIN, 20_000, 20_000))
            .unwrap();
    }
    assert_eq!(
        history.listening_streak(MAR_11 + 2 * DAY, 0).unwrap(),
        ListeningStreak {
            current: 1,
            best: 1
        }
    );
}

#[test]
fn listening_streak_uses_the_local_day() {
    let (_, history, one, ..) = setup();
    // Mar 10 23:30 and Mar 11 23:30 in UTC-3 (= 02:30 UTC the next day).
    for day in [0, 1] {
        history
            .record_play(full(&one, MAR_11 + day * DAY + 2 * HOUR + 30 * MIN))
            .unwrap();
    }
    // Now: Mar 12 01:00 UTC = Mar 11 22:00 in UTC-3.
    let now = MAR_11 + DAY + HOUR;
    assert_eq!(
        history.listening_streak(now, -180).unwrap(),
        ListeningStreak {
            current: 2,
            best: 2
        }
    );
    // In UTC the same plays are on Mar 11 and Mar 12, and "now" is Mar 12.
    assert_eq!(history.listening_streak(now, 0).unwrap().current, 2);
    // In UTC-3 on Mar 13 (local), Mar 12 had no play: broken.
    assert_eq!(
        history
            .listening_streak(MAR_11 + 2 * DAY + 4 * HOUR, -180)
            .unwrap()
            .current,
        0
    );
}

/// 100k plays over ~2 years across 2,000 recordings, in an on-disk WAL
/// database like the app's; each stats query must stay under 50 ms, and
/// each query added for the stats mode (`summary`, `new_recordings`,
/// `listening_streak`, `plays_by_hour` over a year) under 20 ms.
/// `plays_by_day`/`plays_by_hour` over *all* time stay on the 50 ms budget:
/// ~25 ms here, almost all of it SQLite's temp B-tree for grouping by an
/// offset-dependent expression, which no index can serve (`EXPLAIN QUERY
/// PLAN`: covering `idx_play_started_at` + `USE TEMP B-TREE FOR GROUP BY`).
/// The
/// budget is only enforced in an optimized build -- the bundled SQLite is
/// compiled at -O0 in the test profile and runs ~3x slower there -- so the
/// meaningful run is the release profile (the one that ships, opt-level
/// "z").
#[test]
#[ignore = "load test: `cargo test --release -p ishell-core -- --ignored --nocapture load_100k`"]
fn load_100k_plays_stats_queries_under_50ms() {
    use std::time::{Duration, Instant};

    let db_path = std::env::temp_dir().join(format!(
        "ishell-history-load-test-{}.sqlite3",
        ulid::new_ulid()
    ));
    let lib = Library::open(db_path.to_str().unwrap()).unwrap();
    let tracks: Vec<ScannedTrack> = (0..2_000)
        .map(|i| {
            scanned(
                &format!("content://{i}"),
                &format!("Song {i}"),
                &format!("Artist {}", i % 150),
                &format!("Album {}", i % 300),
                3 * MIN + (i % 120) * 1_000,
            )
        })
        .collect();
    scan(&lib, "primary", tracks);
    let ids: Vec<String> = lib
        .shared_connection()
        .lock()
        .unwrap()
        .prepare("SELECT id FROM recording")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    let history = ListeningHistory::new(lib.shared_connection());

    let start = MAR_11 - 730 * DAY;
    {
        let conn = lib.shared_connection();
        let conn = conn.lock().unwrap();
        conn.execute_batch("BEGIN").unwrap();
        drop(conn);
    }
    for i in 0..100_000i64 {
        // Deterministic spread: some skips, mostly full plays.
        let id = &ids[(i * 7919 % ids.len() as i64) as usize];
        let played = if i % 5 == 0 { 20_000 } else { 3 * MIN };
        history
            .record_play(play(id, start + i * 631_000, played, 3 * MIN))
            .unwrap();
    }
    lib.shared_connection()
        .lock()
        .unwrap()
        .execute_batch("COMMIT")
        .unwrap();

    // 2k playlist commits over the same two years, 100 of them merges, plus
    // 200 playlists. Only the rows playlist_activity reads: it never touches
    // the operations or item lists.
    lib.shared_connection()
        .lock()
        .unwrap()
        .execute_batch(&format!(
            "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < 1999)
             INSERT INTO playlist_commit
                (id, parent_commit_id, message, created_at, added, removed,
                 merge_parent_commit_id)
             SELECT printf('commit-%022d', i),
                    CASE WHEN i > 0 THEN printf('commit-%022d', i - 1) END,
                    'a commit message of ordinary length', {start} + i * 31550000, 3, 1,
                    CASE WHEN i % 20 = 19 THEN printf('commit-%022d', i - 2) END
             FROM n;
             INSERT INTO playlist_creation (playlist_id, created_at)
             SELECT id, created_at FROM playlist_commit WHERE rowid % 10 = 0;"
        ))
        .unwrap();
    let playlists = SqlitePlaylistStore::new(lib.shared_connection());

    let year = range(MAR_11 - 365 * DAY, MAR_11);
    let budget = Duration::from_millis(50);
    let timed = |name: &str, run: &mut dyn FnMut()| {
        run(); // warm the page cache / statement parse
        let started = Instant::now();
        run();
        let elapsed = started.elapsed();
        println!("{name}: {elapsed:?}");
        if !cfg!(debug_assertions) {
            assert!(elapsed < budget, "{name} took {elapsed:?}");
        }
    };
    timed("top_recordings(all)", &mut || {
        history.top_recordings(TimeRange::ALL, 50).unwrap();
    });
    timed("top_artists(all)", &mut || {
        history.top_artists(TimeRange::ALL, 50).unwrap();
    });
    timed("top_albums(all)", &mut || {
        history.top_albums(TimeRange::ALL, 50).unwrap();
    });
    timed("top_recordings(year)", &mut || {
        history.top_recordings(year, 50).unwrap();
    });
    // A short window: top_* scan the whole per-recording index regardless
    // of range (see per_recording_cte), so this must stay cheap too.
    let week = range(MAR_11 - 7 * DAY, MAR_11);
    timed("top_artists(week)", &mut || {
        history.top_artists(week, 50).unwrap();
    });
    timed("plays_by_day(all)", &mut || {
        history.plays_by_day(TimeRange::ALL, -180).unwrap();
    });
    timed("plays_by_day(year)", &mut || {
        history.plays_by_day(year, -180).unwrap();
    });
    timed("plays_by_hour(all)", &mut || {
        history.plays_by_hour(TimeRange::ALL, -180).unwrap();
    });
    timed("play_count+listening_time(all)", &mut || {
        history.play_count(TimeRange::ALL).unwrap();
        history.listening_time_ms(TimeRange::ALL).unwrap();
    });
    // Stats-mode queries: 20 ms each.
    let budget = Duration::from_millis(20);
    let timed = |name: &str, run: &mut dyn FnMut()| {
        run();
        let started = Instant::now();
        run();
        let elapsed = started.elapsed();
        println!("{name}: {elapsed:?}");
        if !cfg!(debug_assertions) {
            assert!(elapsed < budget, "{name} took {elapsed:?}");
        }
    };
    timed("plays_by_hour(year)", &mut || {
        history.plays_by_hour(year, -180).unwrap();
    });
    timed("summary(all)", &mut || {
        history.summary(TimeRange::ALL).unwrap();
    });
    timed("summary(week)", &mut || {
        history.summary(week).unwrap();
    });
    timed("new_recordings(all)", &mut || {
        history.new_recordings(TimeRange::ALL).unwrap();
    });
    timed("new_recordings(week)", &mut || {
        history.new_recordings(week).unwrap();
    });
    timed("listening_streak", &mut || {
        history.listening_streak(MAR_11, -180).unwrap();
    });
    timed("most_skipped(all)", &mut || {
        assert_eq!(history.most_skipped(TimeRange::ALL, 50).unwrap().len(), 50);
    });
    timed("most_skipped(year)", &mut || {
        history.most_skipped(year, 50).unwrap();
    });
    timed("most_skipped(week)", &mut || {
        history.most_skipped(week, 50).unwrap();
    });
    timed("playlist_activity(all)", &mut || {
        let all = playlists.playlist_activity(TimeRange::ALL).unwrap();
        assert_eq!((all.commits, all.merges, all.branches), (2_000, 100, 200));
        assert_eq!((all.added, all.removed), (6_000, 2_000));
    });
    timed("playlist_activity(week)", &mut || {
        playlists.playlist_activity(week).unwrap();
    });
    timed("recent_plays", &mut || {
        history.recent_plays(50).unwrap();
    });
    timed("recording_stats", &mut || {
        history.recording_stats(&ids[0]).unwrap();
    });
    assert_eq!(history.play_count(TimeRange::ALL).unwrap(), 80_000);

    // Worst case, not a normal library: every recording has left it, so all
    // the skips are grouped by their snapshot's text, which has to be sorted.
    // Held to the 50 ms of the top_* queries rather than to 20.
    let budget = Duration::from_millis(50);
    lib.shared_connection()
        .lock()
        .unwrap()
        .execute("UPDATE play SET recording_id = NULL", [])
        .unwrap();
    history.most_skipped(TimeRange::ALL, 50).unwrap();
    let started = Instant::now();
    let orphaned = history.most_skipped(TimeRange::ALL, 50).unwrap();
    let elapsed = started.elapsed();
    println!("most_skipped(all, every play orphaned): {elapsed:?}");
    assert_eq!(orphaned.len(), 50);
    if !cfg!(debug_assertions) {
        assert!(elapsed < budget, "orphaned most_skipped took {elapsed:?}");
    }

    drop(playlists);
    drop(history);
    drop(lib);
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", db_path.display()));
    }
}

// --- most_skipped -----------------------------------------------------------

/// A 10-second skip of a 4-minute track.
fn skip(recording_id: &str, started_at: i64) -> PlayRecord {
    play(recording_id, started_at, 10_000, 4 * MIN)
}

fn skips(history: &ListeningHistory, range: TimeRange, limit: u32) -> Vec<(String, u32)> {
    history
        .most_skipped(range, limit)
        .unwrap()
        .into_iter()
        .map(|row| (row.title, row.skips))
        .collect()
}

fn record_all(history: &ListeningHistory, plays: impl IntoIterator<Item = PlayRecord>) {
    for play in plays {
        history.record_play(play).unwrap();
    }
}

#[test]
fn counted_plays_are_not_skips_and_two_skips_are_the_minimum() {
    let (_lib, history, one, two, three) = setup();
    assert_eq!(history.most_skipped(TimeRange::ALL, 10).unwrap(), vec![]);

    record_all(
        &history,
        [
            // Two real skips among counted plays.
            skip(&one, MAR_11),
            full(&one, MAR_11 + HOUR),
            skip(&one, MAR_11 + 2 * HOUR),
            // Moved on early, but after half the track: both count.
            play(&two, MAR_11, 2 * MIN, 4 * MIN),
            play(&two, MAR_11 + HOUR, 2 * MIN, 4 * MIN),
            // A single skip.
            skip(&three, MAR_11),
        ],
    );
    assert_eq!(
        history.most_skipped(TimeRange::ALL, 10).unwrap(),
        vec![RecordingSkips {
            recording_id: Some(one),
            title: "One".to_string(),
            artist: "Artist A".to_string(),
            skips: 2,
        }]
    );

    // The minimum applies to the skips inside the range.
    assert_eq!(skips(&history, range(MAR_11, MAR_11 + 2 * HOUR), 10), []);
    assert_eq!(
        history.most_skipped(range(1, 0), 10),
        Err(HistoryError::InvalidRange)
    );
}

#[test]
fn tracks_under_30_seconds_are_never_skips() {
    let (_lib, history, one, two, _) = setup();
    for i in 0..3 {
        record_all(
            &history,
            [
                play(&one, MAR_11 + i * HOUR, 1_000, MIN_TRACK_MS - 1),
                play(&two, MAR_11 + i * HOUR, 1_000, MIN_TRACK_MS),
            ],
        );
    }
    assert_eq!(
        skips(&history, TimeRange::ALL, 10),
        [("Two".to_string(), 3)]
    );
}

#[test]
fn stopping_or_failing_early_in_a_track_is_not_a_skip() {
    let (_lib, history, one, two, three) = setup();
    for i in 0..3 {
        let at = MAR_11 + i * HOUR;
        record_all(
            &history,
            [
                // The user stopped the player, or the queue ended.
                PlayRecord {
                    end_reason: EndReason::Stopped,
                    ..skip(&one, at)
                },
                PlayRecord {
                    end_reason: EndReason::Error,
                    ..skip(&two, at)
                },
            ],
        );
    }
    assert_eq!(history.most_skipped(TimeRange::ALL, 10).unwrap(), vec![]);

    // They don't top up a single real skip to the minimum, nor add to the
    // count of a recording that is listed.
    record_all(
        &history,
        [
            skip(&one, MAR_11 + 4 * HOUR),
            skip(&three, MAR_11),
            skip(&three, MAR_11 + HOUR),
            PlayRecord {
                end_reason: EndReason::Stopped,
                ..skip(&three, MAR_11 + 2 * HOUR)
            },
            PlayRecord {
                end_reason: EndReason::Error,
                ..skip(&three, MAR_11 + 3 * HOUR)
            },
        ],
    );
    assert_eq!(
        skips(&history, TimeRange::ALL, 10),
        [("Three".to_string(), 2)]
    );
}

#[test]
fn most_skipped_orders_by_skips_then_most_recent_and_honours_the_limit() {
    let (_lib, history, one, two, three) = setup();
    record_all(
        &history,
        [
            // Two and One tie on 2 skips; One's last skip is later, even
            // though Two has a later counted play.
            skip(&one, MAR_11),
            skip(&one, MAR_11 + 5 * HOUR),
            skip(&two, MAR_11 + HOUR),
            skip(&two, MAR_11 + 4 * HOUR),
            full(&two, MAR_11 + 6 * HOUR),
            skip(&three, MAR_11),
            skip(&three, MAR_11 + HOUR),
            skip(&three, MAR_11 + 2 * HOUR),
        ],
    );
    let expected = [
        ("Three".to_string(), 3),
        ("One".to_string(), 2),
        ("Two".to_string(), 2),
    ];
    assert_eq!(skips(&history, TimeRange::ALL, 10), expected);
    assert_eq!(skips(&history, TimeRange::ALL, 2), expected[..2]);
    assert_eq!(skips(&history, TimeRange::ALL, 0), []);
}

#[test]
fn skips_of_a_removed_recording_are_listed_by_their_snapshot() {
    let (lib, history, one, two, three) = setup();
    record_all(
        &history,
        [
            skip(&one, MAR_11),
            skip(&one, MAR_11 + HOUR),
            skip(&one, MAR_11 + 2 * HOUR),
            // A different orphaned track: never lumped together with One.
            skip(&two, MAR_11),
            skip(&three, MAR_11),
            skip(&three, MAR_11 + HOUR),
        ],
    );
    // Only Three's file is left.
    scan(
        &lib,
        "primary",
        vec![scanned(
            "content://b1",
            "Three",
            "Artist B",
            "Beta",
            4 * MIN,
        )],
    );
    assert_eq!(
        history.most_skipped(TimeRange::ALL, 10).unwrap(),
        vec![
            RecordingSkips {
                recording_id: None,
                title: "One".to_string(),
                artist: "Artist A".to_string(),
                skips: 3,
            },
            RecordingSkips {
                recording_id: Some(three),
                title: "Three".to_string(),
                artist: "Artist B".to_string(),
                skips: 2,
            },
        ]
    );
}
