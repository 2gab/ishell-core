// SPDX-License-Identifier: GPL-3.0-or-later

//! Finding the recording of a track that is gone, among those the library
//! has now. From the strongest evidence to the weakest:
//!
//! 1. the same MBID;
//! 2. the same audio hash, whatever became of the name, place and tags;
//! 3. the same tags and length, which is what a file converted to another
//!    format still has;
//! 4. the same place and size.
//!
//! The first two settle it, unless the lengths are too far apart. The others
//! only if a single recording fits. When one of them leaves a doubt, the
//! weaker ones don't get to decide: the track stays unavailable, and what
//! was found is offered for the user to choose from.

use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, Params, Row, Transaction};

use super::traits::{Traits, agree, clean_id};
use crate::library::SourceKind;
use crate::normalize::sort_key;

/// More than this between two durations, and not even the same MBID or hash
/// is trusted: the tag is wrong, or the file was cut short.
const SUSPICIOUS_GAP_MS: u64 = 10_000;

/// The tables of playlists and the queue that refer to tracks.
const ITEM_TABLES: &[&str] = &[
    "worktree_item",
    "worktree_pending_op",
    "playlist_commit_item",
    "playlist_operation",
];

/// Why a recording may be the track that is gone, the strongest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelinkReason {
    Mbid,
    AudioHash,
    /// Title, artist, album and length, all of them.
    Tags,
    /// Where it was, with the size it had.
    Place,
    /// Only the title, with nothing against it in the length.
    Title,
    /// Only the name of the file and the length.
    FileName,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Outcome {
    /// Rows of [`ITEM_TABLES`] that got their recording back.
    pub relinked: u32,
    /// Tracks missing from the queue or from a playlist as it is now, that
    /// have candidates but none that is certain.
    pub doubtful: u32,
}

/// A track whose recording left the library.
struct Missing {
    id: String,
    traits: Traits,
    audio_hash: Option<String>,
    file: Option<File>,
}

struct File {
    source_kind: String,
    source_root: String,
    uri: String,
    path: Option<String>,
    size: Option<i64>,
}

/// A file of the library, for the evidence that is about files.
struct Present {
    recording_id: String,
    audio_hash: Option<String>,
    file: File,
}

const GONE: &str = "recording_id IS NULL";

/// The files of the library by [`File::name`].
type Files = HashMap<String, Vec<Present>>;

struct Found {
    /// What fits, the best first.
    candidates: Vec<(String, RelinkReason)>,
    /// The one there is no doubt about.
    certain: Option<String>,
}

impl File {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Option<Self>> {
        let (Some(source_kind), Some(source_root), Some(uri)) = (
            row.get("source_kind")?,
            row.get("source_root")?,
            row.get("uri")?,
        ) else {
            return Ok(None);
        };
        Ok(Some(Self {
            source_kind,
            source_root,
            uri,
            path: row.get("path")?,
            size: row.get("size")?,
        }))
    }

    /// The uri, if it says where the file is: those of MediaStore are only
    /// numbers.
    fn place(&self) -> Option<&str> {
        (self.source_kind != SourceKind::MediaStore.as_db_str()).then_some(self.uri.as_str())
    }

    /// Without folder and extension, ready to be compared.
    fn name(&self) -> Option<String> {
        let full = match &self.path {
            Some(path) => path.clone(),
            None => percent_decoded(self.place()?),
        };
        let name = full.rsplit(['/', ':']).next()?;
        let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
        Some(sort_key(stem)).filter(|name| !name.is_empty())
    }

    fn same_place(&self, other: &Self) -> bool {
        let same_uri = self.place().is_some() && self.place() == other.place();
        (&self.source_kind, &self.source_root) == (&other.source_kind, &other.source_root)
            && (same_uri || agree(&self.path, &other.path) == Some(true))
            && agree(&self.size, &other.size) == Some(true)
    }
}

fn percent_decoded(uri: &str) -> String {
    let bytes = uri.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let digit = |offset: usize| (*bytes.get(at + offset)? as char).to_digit(16);
        match (bytes[at], digit(1), digit(2)) {
            (b'%', Some(high), Some(low)) => {
                out.push((high * 16 + low) as u8);
                at += 3;
            }
            (byte, ..) => {
                out.push(byte);
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The tracks that `condition` selects.
fn identities(
    conn: &Connection,
    condition: &str,
    params: impl Params,
) -> rusqlite::Result<Vec<Missing>> {
    conn.prepare(&format!("SELECT * FROM track_identity WHERE {condition}"))?
        .query_map(params, |row| {
            Ok(Missing {
                id: row.get("id")?,
                traits: Traits::from_row(row)?,
                audio_hash: clean_id(row.get::<_, Option<String>>("audio_hash")?.as_deref()),
                file: File::from_row(row)?,
            })
        })?
        .collect()
}

fn files(conn: &Connection) -> rusqlite::Result<Files> {
    let mut files = Files::new();
    let mut statement = conn.prepare(
        "SELECT l.recording_id, l.audio_hash, l.uri, l.path, l.size,
                s.kind AS source_kind, s.root AS source_root
         FROM location l JOIN source s ON s.id = l.source_id",
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let Some(file) = File::from_row(row)? else {
            continue;
        };
        if let Some(name) = file.name() {
            files.entry(name).or_default().push(Present {
                recording_id: row.get("recording_id")?,
                audio_hash: row.get("audio_hash")?,
                file,
            });
        }
    }
    Ok(files)
}

/// The recordings, `r`, that `condition` selects.
fn recordings(
    conn: &Connection,
    condition: &str,
    params: impl Params,
) -> rusqlite::Result<Vec<(String, Traits)>> {
    conn.prepare_cached(&format!(
        "SELECT r.* FROM recording r WHERE {condition} ORDER BY r.id"
    ))?
    .query_map(params, |row| Ok((row.get("id")?, Traits::from_row(row)?)))?
    .collect()
}

fn find(conn: &Connection, gone: &Missing, files: &Files) -> rusqlite::Result<Found> {
    let mut candidates: Vec<(String, RelinkReason)> = Vec::new();
    let mut add = |id: &String, reason| {
        if !candidates.iter().any(|(known, _)| known == id) {
            candidates.push((id.clone(), reason));
        }
    };
    let mut certain: Option<String> = None;
    let mut doubt = false;

    let same_mbid = match &gone.traits.mbid {
        Some(mbid) => recordings(conn, "r.mbid = ?1", [mbid])?,
        None => Vec::new(),
    };
    let same_hash = match &gone.audio_hash {
        Some(hash) => recordings(
            conn,
            "r.id IN (SELECT recording_id FROM location WHERE audio_hash = ?1)",
            [hash],
        )?,
        None => Vec::new(),
    };
    for (layer, reason) in [
        (&same_mbid, RelinkReason::Mbid),
        (&same_hash, RelinkReason::AudioHash),
    ] {
        // All of them are the same music: any will do, but rather the one
        // that is most like what was there.
        let mut layer: Vec<_> = layer
            .iter()
            .map(|(id, traits)| {
                let gap = gone.traits.duration_gap(traits);
                let other_audio = !same_hash.iter().any(|(same, _)| same == id);
                let other_album = gone.traits.album != traits.album;
                let suspicious = gap.is_some_and(|gap| gap > SUSPICIOUS_GAP_MS);
                (
                    suspicious,
                    other_audio,
                    other_album,
                    gap.unwrap_or(u64::MAX),
                    id,
                )
            })
            .collect();
        layer.sort();
        layer.iter().for_each(|(.., id)| add(id, reason));
        if let Some((suspicious, .., id)) = layer.first()
            && certain.is_none()
            && !doubt
        {
            if *suspicious {
                doubt = true;
            } else {
                certain = Some((*id).clone());
            }
        }
    }

    let mut decide = |fits: &[String]| {
        if certain.is_none() && !doubt {
            match fits {
                [] => {}
                [only] => certain = Some(only.clone()),
                _ => doubt = true,
            }
        }
    };

    let same_title = match &gone.traits.title {
        Some(title) => recordings(conn, "r.title_sort = ?1", [title])?,
        None => Vec::new(),
    };
    let (same_tags, similar): (Vec<_>, Vec<_>) = same_title
        .into_iter()
        .filter(|(_, traits)| gone.traits.close_to(traits) != Some(false))
        .partition(|(_, traits)| gone.traits.same_tags(traits));
    let same_tags: Vec<String> = same_tags.into_iter().map(|(id, _)| id).collect();
    same_tags.iter().for_each(|id| add(id, RelinkReason::Tags));
    decide(&same_tags);

    let mut same_place = Vec::new();
    let mut same_name = Vec::new();
    let name = gone.file.as_ref().and_then(File::name);
    for present in name.and_then(|name| files.get(&name)).into_iter().flatten() {
        let found = recordings(conn, "r.id = ?1", [&present.recording_id])?;
        let Some((id, traits)) = found.into_iter().next() else {
            continue;
        };
        let close = gone.traits.close_to(&traits);
        let other = agree(&gone.traits.mbid, &traits.mbid) == Some(false)
            || agree(&gone.audio_hash, &present.audio_hash) == Some(false)
            || close == Some(false);
        let there = gone
            .file
            .as_ref()
            .is_some_and(|file| file.same_place(&present.file));
        if there && !other {
            same_place.push(id);
        } else if close == Some(true) {
            same_name.push(id);
        }
    }
    same_place.sort();
    same_place.dedup();
    same_place
        .iter()
        .for_each(|id| add(id, RelinkReason::Place));
    decide(&same_place);

    similar
        .iter()
        .for_each(|(id, _)| add(id, RelinkReason::Title));
    same_name
        .iter()
        .for_each(|id| add(id, RelinkReason::FileName));
    Ok(Found {
        candidates,
        certain,
    })
}

/// Gives a track that is gone a recording. Returns how many rows of
/// playlists and the queue had it, in every commit.
fn attach(tx: &Transaction<'_>, identity_id: &str, recording_id: &str) -> rusqlite::Result<u32> {
    tx.execute(
        "UPDATE track_identity SET recording_id = ?1, relinked = 1 WHERE id = ?2",
        (recording_id, identity_id),
    )?;
    let give = |table: &str| {
        tx.prepare_cached(&format!(
            "UPDATE {table} SET recording_id = ?1
             WHERE identity_id = ?2 AND recording_id IS NULL"
        ))?
        .execute((recording_id, identity_id))
    };
    give("play")?;
    let mut rows = 0;
    for table in ITEM_TABLES {
        rows += give(table)? as u32;
    }
    Ok(rows)
}

/// The tracks missing from the queue, or from a playlist as it is now.
fn missed(conn: &Connection) -> rusqlite::Result<HashSet<String>> {
    conn.prepare(
        "SELECT identity_id FROM worktree_item
         WHERE recording_id IS NULL AND identity_id IS NOT NULL
         UNION
         SELECT i.identity_id FROM playlist p
         JOIN playlist_commit_item i ON i.commit_id = p.head_commit_id
         WHERE i.recording_id IS NULL AND i.identity_id IS NOT NULL",
    )?
    .query_map([], |row| row.get(0))?
    .collect()
}

/// Looks for every track that is gone among what the library has now. To be
/// called whenever that changes, in the same transaction.
pub(crate) fn relink_missing(tx: &Transaction<'_>) -> rusqlite::Result<Outcome> {
    let mut outcome = Outcome::default();
    let missing = identities(tx, GONE, [])?;
    if missing.is_empty() {
        return Ok(outcome);
    }
    let files = files(tx)?;
    let missed = missed(tx)?;
    for gone in &missing {
        let found = find(tx, gone, &files)?;
        if let Some(recording_id) = found.certain {
            outcome.relinked += attach(tx, &gone.id, &recording_id)?;
        } else if !found.candidates.is_empty() && missed.contains(&gone.id) {
            outcome.doubtful += 1;
        }
    }
    Ok(outcome)
}

/// What may be the track of an identity, the best first; `None` if there is
/// no such identity.
pub(crate) fn candidates(
    conn: &Connection,
    identity_id: &str,
) -> rusqlite::Result<Option<Vec<(String, RelinkReason)>>> {
    let known = identities(conn, "id = ?1", [identity_id])?;
    let Some(gone) = known.first() else {
        return Ok(None);
    };
    Ok(Some(find(conn, gone, &files(conn)?)?.candidates))
}

/// How many candidates each track that is gone has.
pub(crate) fn candidate_counts(conn: &Connection) -> rusqlite::Result<HashMap<String, u32>> {
    let files = files(conn)?;
    identities(conn, GONE, [])?
        .into_iter()
        .map(|gone| {
            let count = find(conn, &gone, &files)?.candidates.len() as u32;
            Ok((gone.id, count))
        })
        .collect()
}

/// Gives a track the recording the user chose, whether it had one or not.
/// Returns as [`attach`] does; `None` if there is no such identity.
///
/// From here on the track is what was chosen. Nothing of what it was stays,
/// or the next time it goes missing the old evidence would undo the choice.
pub(crate) fn relink(
    tx: &Transaction<'_>,
    identity_id: &str,
    recording_id: &str,
) -> rusqlite::Result<Option<u32>> {
    let known = tx
        .query_row(
            "UPDATE track_identity SET recording_id = NULL, mbid = NULL, audio_hash = NULL
             WHERE id = ?1 RETURNING id",
            [identity_id],
            |_| Ok(()),
        )
        .optional()?;
    if known.is_none() {
        return Ok(None);
    }
    for table in ITEM_TABLES.iter().chain(&["play"]) {
        tx.execute(
            &format!("UPDATE {table} SET recording_id = NULL WHERE identity_id = ?1"),
            [identity_id],
        )?;
    }
    let rows = attach(tx, identity_id, recording_id)?;
    super::refresh(tx, "SELECT ?1", [recording_id])?;
    Ok(Some(rows))
}
