// SPDX-License-Identifier: GPL-3.0-or-later

//! The audio hash that `ScannedTrack::audio_hash` takes, for Kotlin.
//!
//! Both functions read the whole file before they return, so they belong on a
//! background thread.

use std::fs::File;
use std::io;
use std::os::fd::BorrowedFd;

use ishell_audiohash::HashError;

#[derive(uniffi::Error, Debug, PartialEq, Eq)]
pub enum AudioHashError {
    Unsupported,
    NoAudio,
    Truncated,
    // `detail`, not `message`: see `LibraryError`.
    Corrupt { detail: String },
    Io { detail: String },
}

impl std::fmt::Display for AudioHashError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AudioHashError::Unsupported => write!(f, "unsupported audio format"),
            AudioHashError::NoAudio => write!(f, "no audio in the file"),
            AudioHashError::Truncated => write!(f, "the audio file is truncated"),
            AudioHashError::Corrupt { detail } => write!(f, "corrupt audio file: {detail}"),
            AudioHashError::Io { detail } => write!(f, "could not read the audio file: {detail}"),
        }
    }
}

impl From<HashError> for AudioHashError {
    fn from(error: HashError) -> Self {
        match error {
            HashError::Unsupported => AudioHashError::Unsupported,
            HashError::NoAudio => AudioHashError::NoAudio,
            HashError::Truncated => AudioHashError::Truncated,
            HashError::Corrupt(what) => AudioHashError::Corrupt {
                detail: what.to_string(),
            },
            HashError::Io(error) => error.into(),
        }
    }
}

impl From<io::Error> for AudioHashError {
    fn from(error: io::Error) -> Self {
        AudioHashError::Io {
            detail: error.to_string(),
        }
    }
}

/// Hashes an open file. This is the one for `content://`, which has no path:
///
/// ```kotlin
/// contentResolver.openFileDescriptor(uri, "r")?.use { audioHash(it.fd) }
/// ```
///
/// `fd` stays open and is still the caller's to close. It has to be a real
/// file: a pipe, which some cloud providers return, gives `Io`. Its position
/// moves, so the same `fd` must not be in use elsewhere meanwhile.
#[uniffi::export]
pub fn audio_hash(fd: i32) -> Result<String, AudioHashError> {
    if fd < 0 {
        return Err(AudioHashError::Io {
            detail: "invalid file descriptor".to_string(),
        });
    }
    // SAFETY: `fd` is not -1, and the caller keeps it open during this call.
    // It is only used to make a duplicate, which fails if it is not open.
    let file = File::from(unsafe { BorrowedFd::borrow_raw(fd) }.try_clone_to_owned()?);
    Ok(ishell_audiohash::audio_hash(file)?.to_string())
}

/// Hashes the file at `path`, for files the app can open by itself.
#[uniffi::export]
pub fn audio_hash_path(path: String) -> Result<String, AudioHashError> {
    Ok(ishell_audiohash::audio_hash_path(path)?.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Seek, Write};
    use std::os::fd::AsRawFd;

    const HASH: &str = "a1:02b2c1465ac4b3b6244a974152019b2c238a0e2bf4ce560c52862a688e104fad";

    /// `mp3-bare`, from the vectors of ADR 0002.
    fn mp3() -> Vec<u8> {
        [0xff, 0xfb, 0x90, 0x00]
            .into_iter()
            .chain(0x10..0x30)
            .collect()
    }

    #[test]
    fn by_path_and_by_descriptor() {
        let path = std::env::temp_dir().join(format!("ishell-ffi-hash-{}", std::process::id()));
        std::fs::write(&path, mp3()).unwrap();
        let by_path = audio_hash_path(path.to_str().unwrap().to_string());
        let mut file = File::open(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(by_path.unwrap(), HASH);

        // From any position, and more than once: the descriptor stays open.
        for _ in 0..2 {
            assert_eq!(audio_hash(file.as_raw_fd()).unwrap(), HASH);
        }
        file.rewind().unwrap();
        let mut content = Vec::new();
        file.read_to_end(&mut content).unwrap();
        assert_eq!(content, mp3());
    }

    #[test]
    fn what_cannot_be_read_is_an_error() {
        let missing = audio_hash_path("/nonexistent/ishell".to_string());
        assert!(matches!(missing, Err(AudioHashError::Io { .. })));
        for fd in [-1, i32::MAX] {
            assert!(matches!(audio_hash(fd), Err(AudioHashError::Io { .. })));
        }

        let (reader, mut writer) = io::pipe().unwrap();
        writer.write_all(&mp3()).unwrap();
        drop(writer);
        let piped = audio_hash(reader.as_raw_fd());
        assert!(matches!(piped, Err(AudioHashError::Io { .. })));
    }
}
