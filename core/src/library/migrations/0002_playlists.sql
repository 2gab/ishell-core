-- SPDX-License-Identifier: GPL-3.0-or-later

-- Playlists as git history (see core/src/playlist/mod.rs module doc, and
-- ishell-android's docs/core.md section 4 / docs/design.md section 6.3 for
-- the lazygit metaphor this schema implements). This is the SQLite-backed
-- PlaylistStore for 1.0; a CRDT-backed implementation (Loro/p2panda/
-- Automerge, to be decided) lands in 1.5 alongside sync, behind the same
-- PlaylistStore trait, without touching anything outside core/src/playlist.

-- A commit is a node in a single shared, playlist-agnostic history DAG --
-- exactly like a git commit object, it does not "belong" to any one
-- playlist. `playlist.head_commit_id` (below) is just a named pointer into
-- this table, and several playlists (or none, for a commit only reachable
-- via log()'s parent walk) can point at the same commit -- this is what
-- lets create_playlist(from: Commit) share history with its origin for
-- free, the same way `git branch new-name old-commit` does, instead of
-- copying anything. `added`/`removed` are cached at commit time (counted
-- from this commit's own playlist_operation rows) rather than recomputed on
-- every log() call, since a commit's operations never change after the
-- fact.
CREATE TABLE playlist_commit (
    id TEXT PRIMARY KEY,
    parent_commit_id TEXT REFERENCES playlist_commit (id),
    message TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    added INTEGER NOT NULL,
    removed INTEGER NOT NULL
) STRICT;

-- A playlist is a branch: just a name plus a pointer into the commit DAG
-- above. Creating a playlist never copies commits.
CREATE TABLE playlist (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    head_commit_id TEXT NOT NULL REFERENCES playlist_commit (id),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
) STRICT;

CREATE UNIQUE INDEX idx_playlist_name ON playlist (name);

-- The ordered operations that make up one commit: insert(item_id,
-- after_item_id-or-start, recording_id+snapshot), remove(item_id), or
-- move(item_id, after_item_id-or-start). `kind` is enforced by Rust rather
-- than a CHECK constraint, same convention as source.kind in
-- 0001_init.sql, so a future op kind doesn't need a migration.
-- `recording_id`/`title`/`artist`/`album`/`duration_ms` are only populated
-- for `insert` (the snapshot taken at insertion time); `after_item_id` only
-- for `insert`/`move` (NULL means "at the start"). `recording_id` uses
-- ON DELETE SET NULL, never CASCADE: when the Library drops a recording
-- (see library::finish_scan/remove_source), historical operations must
-- keep existing, just losing the live link -- the snapshot columns are
-- untouched, so replaying ops still reproduces the same display text, only
-- `available` (derived from recording_id being NULL) changes.
CREATE TABLE playlist_operation (
    commit_id TEXT NOT NULL REFERENCES playlist_commit (id) ON DELETE CASCADE,
    seq INTEGER NOT NULL,
    kind TEXT NOT NULL,
    item_id TEXT NOT NULL,
    after_item_id TEXT,
    recording_id TEXT REFERENCES recording (id) ON DELETE SET NULL,
    title TEXT,
    artist TEXT,
    album TEXT,
    duration_ms INTEGER,
    PRIMARY KEY (commit_id, seq)
) STRICT;

CREATE INDEX idx_playlist_operation_recording ON playlist_operation (recording_id);

-- The materialized list a commit's operations replay to -- read fast path
-- for log()/diff(); the operations above remain the source of truth (see
-- the playlist module's replay test). One row per item still present in
-- that commit's list, in order.
CREATE TABLE playlist_commit_item (
    commit_id TEXT NOT NULL REFERENCES playlist_commit (id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    item_id TEXT NOT NULL,
    recording_id TEXT REFERENCES recording (id) ON DELETE SET NULL,
    title TEXT NOT NULL,
    artist TEXT,
    album TEXT,
    duration_ms INTEGER,
    PRIMARY KEY (commit_id, position)
) STRICT;

CREATE UNIQUE INDEX idx_playlist_commit_item_item ON playlist_commit_item (commit_id, item_id);
CREATE INDEX idx_playlist_commit_item_recording ON playlist_commit_item (recording_id);

-- The worktree is a singleton (there is only ever one queue): this row
-- (id = 1, seeded below) tracks which playlist, if any, is checked out and
-- which commit the worktree is currently based on (used to tell whether a
-- pending operation is "new" relative to that commit). checkout_commit()
-- (detached-HEAD style: load a commit's list for viewing without moving
-- any playlist's head) sets base_commit_id and clears checked_out_playlist_id.
CREATE TABLE worktree (
    id INTEGER PRIMARY KEY,
    checked_out_playlist_id TEXT REFERENCES playlist (id) ON DELETE SET NULL,
    base_commit_id TEXT REFERENCES playlist_commit (id)
) STRICT;

INSERT INTO worktree (id, checked_out_playlist_id, base_commit_id) VALUES (1, NULL, NULL);

-- The worktree's current, materialized item list -- same shape as
-- playlist_commit_item, but for the one live worktree instead of a fixed
-- commit.
CREATE TABLE worktree_item (
    position INTEGER PRIMARY KEY,
    item_id TEXT NOT NULL UNIQUE,
    recording_id TEXT REFERENCES recording (id) ON DELETE SET NULL,
    title TEXT NOT NULL,
    artist TEXT,
    album TEXT,
    duration_ms INTEGER
) STRICT;

CREATE INDEX idx_worktree_item_recording ON worktree_item (recording_id);

-- Operations applied to the worktree since it was last based on
-- base_commit_id (by checkout/checkout_commit or by a previous commit()) --
-- the worktree is "dirty" exactly when this table is non-empty. commit()
-- moves these rows into playlist_operation under a new commit_id (renumbering
-- seq to start at 0) and clears this table.
CREATE TABLE worktree_pending_op (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT NOT NULL,
    item_id TEXT NOT NULL,
    after_item_id TEXT,
    recording_id TEXT REFERENCES recording (id) ON DELETE SET NULL,
    title TEXT,
    artist TEXT,
    album TEXT,
    duration_ms INTEGER
) STRICT;

CREATE INDEX idx_worktree_pending_op_recording ON worktree_pending_op (recording_id);
