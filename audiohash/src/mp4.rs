// SPDX-License-Identifier: GPL-3.0-or-later

use std::io::{Read, Seek};

use crate::input::{Input, Sink};
use crate::{HashError, Result};

/// The content of every top-level `mdat` box.
pub fn hash<R: Read + Seek>(input: &mut Input<R>, sink: &mut Sink) -> Result<()> {
    let mut at = 0;
    while at < input.len() {
        let [s0, s1, s2, s3, kind @ ..] = input.array::<8>(at)?;
        let (header, size) = match u32::from_be_bytes([s0, s1, s2, s3]) {
            0 => (8, input.len() - at),
            1 => (16, u64::from_be_bytes(input.array(at + 8)?)),
            size => (8, u64::from(size)),
        };
        if size < header {
            return Err(HashError::Corrupt("MP4 box size"));
        }
        let end = input.end_of(at, size)?;
        if &kind == b"mdat" {
            sink.copy(input, at + header, end)?;
        }
        at = end;
    }
    Ok(())
}
