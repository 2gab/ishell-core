-- SPDX-License-Identifier: GPL-3.0-or-later

-- What playlist::PlaylistStore::playlist_activity() needs and 0002 did not
-- keep. A commit's date and its added/removed counts are already on
-- playlist_commit; the two facts below were not recorded anywhere.

-- The second parent of a merge commit, NULL for every ordinary commit: a
-- commit is a merge exactly when this is set (parent_commit_id stays the
-- first parent, the branch merged *into*). Commits made before this
-- migration all get NULL, which is the truth and not a guess: there has
-- never been a merge operation. There still is none -- whichever
-- implementation adds one has to fill this column in.
ALTER TABLE playlist_commit
    ADD COLUMN merge_parent_commit_id TEXT REFERENCES playlist_commit (id);

-- One row per playlist ever created, kept when the playlist is deleted
-- (hence no foreign key), so that deleting a playlist doesn't rewrite how
-- many were created in a past period -- its commits stay too. Only the id
-- and the date: a deleted playlist's name is not retained.
CREATE TABLE playlist_creation (
    playlist_id TEXT PRIMARY KEY,
    created_at INTEGER NOT NULL
) STRICT;

-- Playlists that still exist have their real creation date. Those deleted
-- before this migration left no trace and are not counted.
INSERT INTO playlist_creation (playlist_id, created_at)
SELECT id, created_at FROM playlist;

-- history::ListeningHistory::most_skipped(): same columns and purpose as
-- idx_play_recording_started_at (0003), but holding only the plays the user
-- skipped, so the query never reads the table to check end_reason (about
-- 28 ms vs. under 10 ms at 100k plays) and other plays cost nothing here.
CREATE INDEX idx_play_skipped
    ON play (recording_id, started_at, played_ms, track_ms)
    WHERE end_reason = 'skipped';
