-- SPDX-License-Identifier: GPL-3.0-or-later

-- Listening history (see core/src/history/mod.rs module doc). Local and
-- private: nothing here ever leaves the device. Each row is one *raw*
-- playback event exactly as the player reported it -- whether it "counts
-- as a play" (scrobble-style thresholds) is decided at query time by
-- history::counts_as_play_sql(), never at insert time, so that rule can
-- change without migrating data.
--
-- `recording_id` uses ON DELETE SET NULL, never CASCADE -- same convention
-- as the playlist tables in 0002_playlists.sql: when the Library drops a
-- recording (library::finish_scan/remove_source), its plays must keep
-- existing. The snapshot columns (`title`..`duration_ms`, taken from the
-- recording when the play was recorded) keep an orphaned play displayable
-- and groupable, and let history::relink_orphaned_plays() (called by
-- finish_scan) point it back at a recording that (re)appears with matching
-- normalized metadata. The `_sort` columns are the recording's normalized
-- keys at record time (`artist`/`artist_sort` are the *effective* artist,
-- i.e. album_artist-or-artist-or-"unknown artist", as in `recording`).
--
-- `end_reason` is one of completed/skipped/stopped/error, enforced by Rust
-- rather than a CHECK constraint (same convention as source.kind).
-- `context_playlist_id` deliberately has no foreign key: it is a raw fact
-- about the event ("this was playing from that playlist"), deleting a
-- playlist must not rewrite history, and playlists are expected to move to
-- a non-SQLite CRDT store in 1.5.
CREATE TABLE play (
    id TEXT PRIMARY KEY,
    recording_id TEXT REFERENCES recording (id) ON DELETE SET NULL,
    started_at INTEGER NOT NULL,
    ended_at INTEGER NOT NULL,
    played_ms INTEGER NOT NULL,
    track_ms INTEGER NOT NULL,
    end_reason TEXT NOT NULL,
    context_playlist_id TEXT,
    title TEXT NOT NULL,
    title_sort TEXT NOT NULL,
    artist TEXT NOT NULL,
    artist_sort TEXT NOT NULL,
    album TEXT,
    album_sort TEXT,
    duration_ms INTEGER
) STRICT;

-- Every stats query filters on a [from, to) range of started_at.
-- played_ms/track_ms ride along so the counting rule and the sums
-- (play_count, listening_time_ms, plays_by_day/hour) are answered from the
-- index alone, never touching the wide table rows.
CREATE INDEX idx_play_started_at ON play (started_at, played_ms, track_ms);

-- recording_stats() (play count + last played for one recording), the
-- per-recording aggregation behind top_* (an index-ordered scan: no sort,
-- no table lookups -- same trailing columns as above), and the index
-- SQLite needs to apply ON DELETE SET NULL without a full scan.
CREATE INDEX idx_play_recording_started_at
    ON play (recording_id, started_at, played_ms, track_ms);
