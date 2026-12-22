// SPDX-License-Identifier: GPL-3.0-or-later

use std::io::{Read, Seek, SeekFrom};

use sha2::{Digest, Sha256};

use crate::{AudioHash, HashError, Result};

const BUFFER: usize = 128 * 1024;

/// Random access to a file whose length is known.
pub struct Input<R> {
    reader: R,
    len: u64,
}

impl<R: Read + Seek> Input<R> {
    pub fn new(mut reader: R) -> Result<Self> {
        let len = reader.seek(SeekFrom::End(0))?;
        Ok(Input { reader, len })
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    /// Fills `buffer` from `at`, or fails with `Truncated`.
    pub fn read(&mut self, at: u64, buffer: &mut [u8]) -> Result<()> {
        self.reader.seek(SeekFrom::Start(at))?;
        self.reader.read_exact(buffer)?;
        Ok(())
    }

    pub fn array<const N: usize>(&mut self, at: u64) -> Result<[u8; N]> {
        let mut bytes = [0; N];
        self.read(at, &mut bytes)?;
        Ok(bytes)
    }

    /// The end of `size` bytes at `at`, if the file reaches that far.
    pub fn end_of(&self, at: u64, size: u64) -> Result<u64> {
        at.checked_add(size)
            .filter(|end| *end <= self.len)
            .ok_or(HashError::Truncated)
    }
}

/// Where the audio bytes go.
pub struct Sink {
    hasher: Sha256,
    empty: bool,
}

impl Sink {
    pub fn new() -> Self {
        Sink {
            hasher: Sha256::new(),
            empty: true,
        }
    }

    pub fn update(&mut self, bytes: &[u8]) {
        self.empty &= bytes.is_empty();
        self.hasher.update(bytes);
    }

    /// Hashes the bytes of `input` from `start` up to `end`.
    pub fn copy<R: Read + Seek>(
        &mut self,
        input: &mut Input<R>,
        start: u64,
        end: u64,
    ) -> Result<()> {
        let mut left = end - start;
        let mut buffer = vec![0; left.min(BUFFER as u64) as usize];
        input.reader.seek(SeekFrom::Start(start))?;
        while left > 0 {
            let part = &mut buffer[..left.min(BUFFER as u64) as usize];
            input.reader.read_exact(part)?;
            self.update(part);
            left -= part.len() as u64;
        }
        Ok(())
    }

    pub fn finish(self) -> Result<AudioHash> {
        if self.empty {
            return Err(HashError::NoAudio);
        }
        Ok(AudioHash(self.hasher.finalize().into()))
    }
}
