-- SPDX-License-Identifier: GPL-3.0-or-later

-- A recording is the identity of a piece of music on this device (see
-- docs/adr/0002-identity-vs-sources.md): its id is a local ULID that never
-- travels off the device, and it can have zero or more locations across zero
-- or more sources. `effective_artist`/`effective_artist_sort` are the
-- denormalized album_artist-or-artist-or-"unknown artist" fallback used for
-- grouping (so compilations don't explode into one row per track artist);
-- the `_sort` columns are case/accent-folded with a leading article removed,
-- for ranger-style ordering.
CREATE TABLE recording (
    id TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    title_sort TEXT NOT NULL,
    artist TEXT,
    artist_sort TEXT,
    album TEXT,
    album_sort TEXT,
    album_artist TEXT,
    album_artist_sort TEXT,
    effective_artist TEXT NOT NULL,
    effective_artist_sort TEXT NOT NULL,
    track_no INTEGER,
    disc_no INTEGER,
    year INTEGER,
    duration_ms INTEGER,
    codec TEXT,
    bitrate INTEGER,
    sample_rate INTEGER,
    mbid TEXT,
    added_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
) STRICT;

-- A source is a place the Android side scans from; `kind` is one of
-- mediastore/saf_tree/file (enforced by Rust, not a CHECK constraint, so a
-- future kind doesn't require a migration to add).
CREATE TABLE source (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    root TEXT NOT NULL,
    added_at INTEGER NOT NULL,
    -- Bumped by every begin_scan() on this source; a location's
    -- last_seen_scan is compared against this to find what finish_scan()
    -- should remove.
    scan_seq INTEGER NOT NULL DEFAULT 0
) STRICT;

CREATE UNIQUE INDEX idx_source_kind_root ON source (kind, root);

-- A recording can have several locations (one per source it was found in);
-- the recording's identity never depends on where it was found.
CREATE TABLE location (
    recording_id TEXT NOT NULL REFERENCES recording (id) ON DELETE CASCADE,
    source_id TEXT NOT NULL REFERENCES source (id) ON DELETE CASCADE,
    uri TEXT NOT NULL,
    size INTEGER,
    mtime INTEGER,
    last_seen_scan INTEGER NOT NULL,
    PRIMARY KEY (source_id, uri)
) STRICT;

CREATE INDEX idx_location_recording ON location (recording_id);

-- Ranger-style browsing: artists -> albums -> tracks, always ordered by the
-- normalized sort columns, never the raw display strings.
CREATE INDEX idx_recording_browse
    ON recording (effective_artist_sort, album_sort, disc_no, track_no, title_sort);

-- The dedup match used by upsert_batch() when a URI is new within its source
-- (see mod.rs find_dedup_match): only consulted when the scanned track has a
-- non-empty title, album, and artist-or-album_artist, and a duration_ms (an
-- untagged or sparsely tagged track always gets its own recording, never
-- matched by NULL = NULL). Among candidates with the same title_sort/
-- effective_artist_sort/album_sort/track_no/disc_no, a match additionally
-- requires: no location already in the *same* source (dedup is cross-source
-- only), both durations within 2 seconds of each other, and, if both sides
-- have an MBID, that they're equal (a differing MBID vetoes the match).
CREATE INDEX idx_recording_dedup
    ON recording (title_sort, effective_artist_sort, album_sort, track_no, disc_no);
