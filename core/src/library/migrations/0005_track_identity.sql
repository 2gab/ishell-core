-- SPDX-License-Identifier: GPL-3.0-or-later

-- What is known about a track that playlists, the queue or the listening
-- history refer to, kept when its recording leaves the library so that it
-- can be recognized when it comes back (see core/src/identity/mod.rs and
-- docs/adr/0002-track-identity.md). Everything here only adds: no existing
-- column changes and nothing is deleted.

-- One row per track, however many items and commits refer to it. The tags
-- are as the app sent them; normalizing is done when comparing.
-- `recording_id` follows the rows that point here: they always have the
-- same one, or NULL together. `relinked` is set once this row has been
-- attached to another recording; new items then get a row of their own, so
-- that undoing a wrong relink never drags along items that were right.
CREATE TABLE track_identity (
    id TEXT PRIMARY KEY,
    recording_id TEXT REFERENCES recording (id) ON DELETE SET NULL,
    relinked INTEGER NOT NULL DEFAULT 0,
    title TEXT NOT NULL,
    artist TEXT,
    album TEXT,
    album_artist TEXT,
    track_no INTEGER,
    disc_no INTEGER,
    duration_ms INTEGER,
    mbid TEXT,
    audio_hash TEXT,
    source_kind TEXT,
    source_root TEXT,
    uri TEXT,
    path TEXT,
    size INTEGER
) STRICT;

CREATE INDEX idx_track_identity_recording ON track_identity (recording_id);

-- `path` is a readable one, when the app has it (a MediaStore uri is only a
-- number). `audio_hash` is of the audio without its tags, as defined in the
-- ADR. Both describe the file, not the recording, which may have several.
-- `details_at` is when the app last told what can only be known by reading
-- the file; NULL means it still has to.
ALTER TABLE location ADD COLUMN path TEXT;
ALTER TABLE location ADD COLUMN audio_hash TEXT;
ALTER TABLE location ADD COLUMN details_at INTEGER;

CREATE INDEX idx_location_audio_hash ON location (audio_hash) WHERE audio_hash IS NOT NULL;
CREATE INDEX idx_recording_mbid ON recording (mbid) WHERE mbid IS NOT NULL;

-- A file may have several genres, in the order of its tag.
CREATE TABLE recording_genre (
    recording_id TEXT NOT NULL REFERENCES recording (id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    name TEXT NOT NULL,
    name_sort TEXT NOT NULL,
    PRIMARY KEY (recording_id, position)
) STRICT;

CREATE INDEX idx_recording_genre_name ON recording_genre (name_sort);

-- Points to track_identity, but not as a foreign key: checking one when an
-- identity is deleted would read these tables whole, once per identity.
ALTER TABLE worktree_item ADD COLUMN identity_id TEXT;
ALTER TABLE worktree_pending_op ADD COLUMN identity_id TEXT;
ALTER TABLE playlist_commit_item ADD COLUMN identity_id TEXT;
ALTER TABLE playlist_operation ADD COLUMN identity_id TEXT;
ALTER TABLE play ADD COLUMN identity_id TEXT;

-- Tracks still in the library: everything the library knows. The id of the
-- recording serves as the id of its identity, both being ULIDs.
INSERT INTO track_identity (
    id, recording_id, title, artist, album, album_artist, track_no, disc_no, duration_ms, mbid,
    source_kind, source_root, uri, size
)
SELECT r.id, r.id, r.title, r.artist, r.album, r.album_artist, r.track_no, r.disc_no,
       r.duration_ms, r.mbid, s.kind, s.root, l.uri, l.size
FROM recording r
LEFT JOIN location l ON l.rowid = (
    SELECT rowid FROM location WHERE recording_id = r.id ORDER BY last_seen_scan DESC LIMIT 1
)
LEFT JOIN source s ON s.id = l.source_id
WHERE r.id IN (
    SELECT recording_id FROM worktree_item
    UNION SELECT recording_id FROM worktree_pending_op
    UNION SELECT recording_id FROM playlist_commit_item
    UNION SELECT recording_id FROM playlist_operation
    UNION SELECT recording_id FROM play
);

-- Tracks already gone: only the copy in the item is left. One identity per
-- item, even if two look the same, since they may not be the same music.
INSERT OR IGNORE INTO track_identity (id, title, artist, album, duration_ms)
SELECT item_id, title, artist, album, duration_ms FROM worktree_item WHERE recording_id IS NULL
UNION ALL
SELECT item_id, title, artist, album, duration_ms FROM playlist_commit_item WHERE recording_id IS NULL
UNION ALL
SELECT item_id, title, artist, album, duration_ms FROM playlist_operation
WHERE recording_id IS NULL AND title IS NOT NULL
UNION ALL
SELECT item_id, title, artist, album, duration_ms FROM worktree_pending_op
WHERE recording_id IS NULL AND title IS NOT NULL;

UPDATE worktree_item SET identity_id = COALESCE(recording_id, item_id);
UPDATE playlist_commit_item SET identity_id = COALESCE(recording_id, item_id);
-- Only inserts have a track.
UPDATE playlist_operation SET identity_id = COALESCE(recording_id, item_id) WHERE title IS NOT NULL;
UPDATE worktree_pending_op SET identity_id = COALESCE(recording_id, item_id) WHERE title IS NOT NULL;

-- Plays whose track is gone are already told apart by these columns alone
-- (see history::per_recording_cte). What they call artist is the effective
-- one, which may be the album's: it goes where comparing takes that into
-- account.
CREATE TEMP TABLE orphan_play AS
SELECT id, FIRST_VALUE(id) OVER (
    PARTITION BY title_sort, artist_sort, album_sort, duration_ms ORDER BY id
) AS identity_id
FROM play WHERE recording_id IS NULL;

INSERT INTO track_identity (id, title, album_artist, album, duration_ms)
SELECT id, title, artist, album, duration_ms FROM play
WHERE id IN (SELECT identity_id FROM orphan_play);

UPDATE play SET identity_id = recording_id WHERE recording_id IS NOT NULL;
UPDATE play SET identity_id = o.identity_id FROM orphan_play o WHERE o.id = play.id;
DROP TABLE orphan_play;

-- Attaching an identity again touches only the rows without a recording.
CREATE INDEX idx_worktree_item_missing ON worktree_item (identity_id) WHERE recording_id IS NULL;
CREATE INDEX idx_worktree_pending_op_missing
    ON worktree_pending_op (identity_id) WHERE recording_id IS NULL;
CREATE INDEX idx_playlist_commit_item_missing
    ON playlist_commit_item (identity_id) WHERE recording_id IS NULL;
CREATE INDEX idx_playlist_operation_missing
    ON playlist_operation (identity_id) WHERE recording_id IS NULL;
CREATE INDEX idx_play_missing ON play (identity_id) WHERE recording_id IS NULL;
