// SPDX-License-Identifier: GPL-3.0-or-later

//! What tracks are compared by.

use rusqlite::Row;

use crate::library::ScannedTrack;
use crate::normalize::sort_key;

/// Two durations of the same audio may differ by this much, from how each
/// format and each reader rounds them.
const DURATION_TOLERANCE_MS: u64 = 2_000;

/// What apps write where a tag is missing. It says nothing about the track.
const PLACEHOLDERS: &[&str] = &[
    "unknown title",
    "unknown artist",
    "unknown album",
    "<unknown>",
];

/// A tag ready to be compared; `None` if it says nothing.
fn key(tag: Option<&str>) -> Option<String> {
    tag.map(sort_key)
        .filter(|key| !key.is_empty() && !PLACEHOLDERS.contains(&key.as_str()))
}

/// An identifier as it is stored: apps may send it as they found it.
pub(crate) fn clean_id(id: Option<&str>) -> Option<String> {
    id.map(|id| id.trim().to_ascii_lowercase())
        .filter(|id| !id.is_empty())
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Traits {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub track_no: Option<i64>,
    pub disc_no: Option<i64>,
    pub duration_ms: Option<i64>,
    pub mbid: Option<String>,
}

/// `None` when one of them is missing.
pub(crate) fn agree<T: PartialEq>(a: &Option<T>, b: &Option<T>) -> Option<bool> {
    Some(a.as_ref()? == b.as_ref()?)
}

/// What became of a file whose size or date changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Change {
    SameTrack,
    OtherTrack,
    /// Nothing could be read from it, so there is no telling.
    Unreadable,
}

impl Traits {
    /// From a row with the columns of `recording`, or those of
    /// `track_identity`.
    pub fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        let tag = |name| -> rusqlite::Result<_> {
            Ok(key(row.get::<_, Option<String>>(name)?.as_deref()))
        };
        Ok(Self {
            title: tag("title")?,
            artist: tag("artist")?,
            album: tag("album")?,
            album_artist: tag("album_artist")?,
            track_no: row.get("track_no")?,
            disc_no: row.get("disc_no")?,
            duration_ms: row.get("duration_ms")?,
            mbid: clean_id(row.get::<_, Option<String>>("mbid")?.as_deref()),
        })
    }

    pub fn of_file(file: &ScannedTrack) -> Self {
        Self {
            title: key(Some(&file.title)),
            artist: key(file.artist.as_deref()),
            album: key(file.album.as_deref()),
            album_artist: key(file.album_artist.as_deref()),
            track_no: file.track_no,
            disc_no: file.disc_no,
            duration_ms: file.duration_ms,
            mbid: clean_id(file.mbid.as_deref()),
        }
    }

    /// How far apart the durations are; `None` if one is not known.
    pub(super) fn duration_gap(&self, other: &Self) -> Option<u64> {
        Some(self.duration_ms?.abs_diff(other.duration_ms?))
    }

    /// Whether the durations are the same, give or take; `None` if one is
    /// not known.
    pub(super) fn close_to(&self, other: &Self) -> Option<bool> {
        Some(self.duration_gap(other)? <= DURATION_TOLERANCE_MS)
    }

    /// Whether the tags alone are enough to say it is the same track. Being
    /// on no album is the same as being on no album, but a title, an artist
    /// and a duration are always needed. The number in the album only
    /// counts if both have it: copies made before it was kept don't.
    pub(super) fn same_tags(&self, other: &Self) -> bool {
        agree(&self.title, &other.title) == Some(true)
            && self.same_artist(other)
            && self.album == other.album
            && self.close_to(other) == Some(true)
            && agree(&self.disc_no, &other.disc_no) != Some(false)
            && agree(&self.track_no, &other.track_no) != Some(false)
            && agree(&self.mbid, &other.mbid) != Some(false)
    }

    /// The artist of the track is compared with that of the track, and the
    /// album's with the album's: in a compilation they are not the same.
    /// Only when neither pair is complete does the one stand for the other.
    fn same_artist(&self, other: &Self) -> bool {
        let of_track = agree(&self.artist, &other.artist);
        let of_album = agree(&self.album_artist, &other.album_artist);
        match (of_track, of_album) {
            (Some(false), _) | (_, Some(false)) => false,
            (None, None) => {
                let any = |t: &Self| t.album_artist.clone().or(t.artist.clone());
                agree(&any(self), &any(other)) == Some(true)
            }
            _ => true,
        }
    }

    /// Whether a file that is now like `new` still has the track it had.
    ///
    /// The place alone proves nothing: a MediaStore uri is only a number,
    /// and on another phone, or after its index is made again, the number is
    /// of other music. If in doubt it is another track: an item that is
    /// unavailable can be put right, one that plays the wrong music may
    /// never be noticed.
    ///
    /// `same_audio` is whether the hashes are the same, if both are known.
    /// Different ones prove nothing: the file may have been converted.
    pub fn change_to(&self, new: &Self, same_audio: Option<bool>) -> Change {
        if same_audio == Some(true) || agree(&self.mbid, &new.mbid) == Some(true) {
            return Change::SameTrack;
        }
        let no_tags = |t: &Self| t.artist.is_none() && t.album_artist.is_none();
        if self.duration_ms.is_some()
            && new.duration_ms.is_none()
            && no_tags(new)
            && new.album.is_none()
        {
            return Change::Unreadable;
        }
        let same_title = agree(&self.title, &new.title) == Some(true);
        let untagged = self.title.is_none() || no_tags(self);
        let same = match self.close_to(new) {
            Some(false) => false,
            // Neighbours in an album have the same artist, and sometimes
            // the same length, but not the same number.
            Some(true) => {
                untagged
                    || same_title
                    || (self.same_artist(new)
                        && agree(&self.track_no, &new.track_no) != Some(false))
            }
            None => untagged || (same_title && self.same_artist(new)),
        };
        if same {
            Change::SameTrack
        } else {
            Change::OtherTrack
        }
    }
}
