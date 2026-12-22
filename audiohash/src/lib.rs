// SPDX-License-Identifier: GPL-3.0-or-later

//! The `a1` audio hash: SHA-256 of a file's audio bytes, without its tags.
//!
//! The definition is `docs/adr/0002-track-identity.md`, as changed by
//! `docs/adr/0003-audio-hash-clarifications.md`. Only the structure of the
//! file is read; nothing is decoded. When the definition does not settle
//! a case, the answer is an error and never a guessed value: a missing hash
//! can be filled in later, a wrong one is stored for good.

mod flac;
mod input;
mod mp4;
mod mpeg;
mod ogg;
mod tags;
mod wav;

use std::fmt;
use std::fs::File;
use std::io::{self, Read, Seek};
use std::path::Path;

use input::{Input, Sink};

/// Displays as `a1:` and 64 lowercase hex digits, the form the core stores.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AudioHash([u8; 32]);

impl fmt::Display for AudioHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a1:")?;
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

/// Why a file has no hash.
#[derive(Debug)]
pub enum HashError {
    /// Not a format, or a variant of one, that the definition covers.
    Unsupported,
    /// The structure is fine, but there are no audio bytes in it.
    NoAudio,
    /// The file ends before its structure says it does.
    Truncated,
    /// The structure contradicts itself.
    Corrupt(&'static str),
    Io(io::Error),
}

impl fmt::Display for HashError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HashError::Unsupported => f.write_str("unsupported format"),
            HashError::NoAudio => f.write_str("no audio in the file"),
            HashError::Truncated => f.write_str("the file is truncated"),
            HashError::Corrupt(what) => write!(f, "corrupt file: {what}"),
            HashError::Io(error) => write!(f, "could not read the file: {error}"),
        }
    }
}

impl std::error::Error for HashError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            HashError::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for HashError {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::UnexpectedEof => HashError::Truncated,
            _ => HashError::Io(error),
        }
    }
}

type Result<T> = std::result::Result<T, HashError>;

/// Hashes the file at `path`.
pub fn audio_hash_path(path: impl AsRef<Path>) -> Result<AudioHash> {
    audio_hash(File::open(path)?)
}

/// Hashes the whole of `reader`, wherever its position is, using a small
/// fixed amount of memory. The position is left unspecified.
pub fn audio_hash<R: Read + Seek>(reader: R) -> Result<AudioHash> {
    let mut input = Input::new(reader)?;
    let mut sink = Sink::new();
    let start = tags::skip_leading(&mut input)?;

    let mut head = [0; 12];
    let available = (input.len() - start).min(12) as usize;
    input.read(start, &mut head[..available])?;

    if let Some(hash) = container(&head) {
        // The definition strips leading tags only from MP3, AAC and FLAC.
        if start != 0 {
            return Err(HashError::Unsupported);
        }
        hash(&mut input, &mut sink)?;
    } else {
        let end = tags::skip_trailing(&mut input, start)?;
        if start == end {
            return Err(HashError::NoAudio);
        }
        let skipped = if head.starts_with(b"fLaC") {
            start..flac::first_frame(&mut input, start, end)?
        } else {
            mpeg::index_frame(&mut input, start, end)?.ok_or(HashError::Unsupported)?
        };
        sink.copy(&mut input, start, skipped.start)?;
        sink.copy(&mut input, skipped.end, end)?;
    }
    sink.finish()
}

type Hasher<R> = fn(&mut Input<R>, &mut Sink) -> Result<()>;

fn container<R: Read + Seek>(head: &[u8; 12]) -> Option<Hasher<R>> {
    if head.starts_with(b"OggS") {
        Some(ogg::hash)
    } else if head.starts_with(b"RIFF") || head.starts_with(b"RF64") {
        Some(wav::hash)
    } else if &head[4..8] == b"ftyp" {
        Some(mp4::hash)
    } else {
        None
    }
}
