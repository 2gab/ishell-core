// SPDX-License-Identifier: GPL-3.0-or-later

//! What is known about each track that playlists, the queue or the listening
//! history refer to, kept in `track_identity` for when its file is renamed,
//! moved, edited or gone. The reasons are in `docs/adr/0002-track-identity.md`.
//!
//! Every playlist item and play points to an identity ([`identity_for`]) as
//! well as to its recording. The identity describes the track as it was when
//! it was first used, and again right before its recording leaves the library
//! ([`refresh`]), so it includes whatever was learned in between.
//!
//! When the library changes, [`relink_missing`] looks for the tracks that are
//! gone; what it goes by is in the `relink` module.
//!
//! The rows that point to an identity always have the same `recording_id` as
//! the identity itself, or none, like it.

mod relink;
mod traits;

#[cfg(test)]
mod tests;

use rusqlite::{Connection, OptionalExtension, Params};

use crate::library::PREFERRED_LOCATION_ORDER_BY;
use crate::ulid;
pub use relink::RelinkReason;
pub(crate) use relink::{candidate_counts, candidates, relink, relink_missing};
pub(crate) use traits::{Change, Traits, agree, clean_id};

/// Everything an identity keeps, in the order of [`COLUMNS`], for the
/// recordings `r` that a `WHERE` appended to it selects.
fn portrait_select() -> String {
    format!(
        "SELECT r.id AS recording_id, r.title, r.artist, r.album, r.album_artist, r.track_no,
                r.disc_no, r.duration_ms, r.mbid,
                COALESCE(l.audio_hash, (
                    SELECT audio_hash FROM location
                    WHERE recording_id = r.id AND audio_hash IS NOT NULL
                )) AS audio_hash,
                s.kind AS source_kind, s.root AS source_root, l.uri, l.path, l.size
         FROM recording r
         LEFT JOIN location l ON l.rowid = (
             SELECT l.rowid FROM location l JOIN source s ON s.id = l.source_id
             WHERE l.recording_id = r.id {PREFERRED_LOCATION_ORDER_BY} LIMIT 1
         )
         LEFT JOIN source s ON s.id = l.source_id"
    )
}

const COLUMNS: &str = "recording_id, title, artist, album, album_artist, track_no, disc_no, \
     duration_ms, mbid, audio_hash, source_kind, source_root, uri, path, size";

/// The identity for something new that refers to `recording_id`; `None` if
/// there is no such recording.
///
/// One that was already attached to another recording is not shared with
/// anything new: if that turns out to be wrong, putting it right must not
/// take along what was right from the start.
pub(crate) fn identity_for(
    conn: &Connection,
    recording_id: &str,
) -> rusqlite::Result<Option<String>> {
    let known: Option<String> = conn
        .query_row(
            "SELECT id FROM track_identity WHERE recording_id = ?1 AND relinked = 0 LIMIT 1",
            [recording_id],
            |row| row.get(0),
        )
        .optional()?;
    if known.is_some() {
        return Ok(known);
    }
    let id = ulid::new_ulid();
    let created = conn.execute(
        &format!(
            "INSERT INTO track_identity (id, {COLUMNS}) SELECT ?1, p.* FROM ({} WHERE r.id = ?2) p",
            portrait_select()
        ),
        (&id, recording_id),
    )?;
    Ok((created > 0).then_some(id))
}

/// Brings the identities of some recordings up to date: `recordings` is a
/// query for their ids. To be called before they change or go away.
///
/// An MBID or a hash that is no longer known is kept: not having calculated
/// it yet is no reason to forget the last one.
pub(crate) fn refresh(
    conn: &Connection,
    recordings: &str,
    params: impl Params,
) -> rusqlite::Result<()> {
    conn.execute(
        &format!(
            "UPDATE track_identity SET
                title = p.title, artist = p.artist, album = p.album,
                album_artist = p.album_artist, track_no = p.track_no, disc_no = p.disc_no,
                duration_ms = p.duration_ms, mbid = COALESCE(p.mbid, track_identity.mbid),
                audio_hash = COALESCE(p.audio_hash, track_identity.audio_hash),
                source_kind = p.source_kind, source_root = p.source_root, uri = p.uri,
                path = p.path, size = p.size
             FROM ({} WHERE r.id IN ({recordings})) p
             WHERE track_identity.recording_id = p.recording_id",
            portrait_select()
        ),
        params,
    )?;
    Ok(())
}

/// Deletes the identities nothing refers to: after listening history is
/// deleted, no trace of what was played may stay behind.
pub(crate) fn delete_unused(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute(
        "DELETE FROM track_identity WHERE id NOT IN (
            SELECT identity_id FROM play WHERE identity_id IS NOT NULL
            UNION SELECT identity_id FROM worktree_item WHERE identity_id IS NOT NULL
            UNION SELECT identity_id FROM worktree_pending_op WHERE identity_id IS NOT NULL
            UNION SELECT identity_id FROM playlist_commit_item WHERE identity_id IS NOT NULL
            UNION SELECT identity_id FROM playlist_operation WHERE identity_id IS NOT NULL
         )",
        [],
    )?;
    Ok(())
}
