// SPDX-License-Identifier: GPL-3.0-or-later

use std::io::{Read, Seek};

use crate::input::{Input, Sink};
use crate::{HashError, Result};

/// In RF64, a 32-bit size with this value is in the `ds64` chunk instead.
const IN_DS64: u32 = u32::MAX;

/// The content of the `data` chunk.
pub fn hash<R: Read + Seek>(input: &mut Input<R>, sink: &mut Sink) -> Result<()> {
    if input.array(8)? != *b"WAVE" {
        return Err(HashError::Unsupported);
    }
    let mut riff_size = u64::from(u32::from_le_bytes(input.array(4)?));
    let mut long_data = None;
    if input.array(0)? == *b"RF64" {
        if input.array(12)? != *b"ds64" {
            return Err(HashError::Corrupt("RF64 without ds64"));
        }
        riff_size = u64::from_le_bytes(input.array(20)?);
        long_data = Some(u64::from_le_bytes(input.array(28)?));
    }

    let end = input.end_of(8, riff_size)?;
    if end < 12 {
        return Err(HashError::Corrupt("RIFF size"));
    }
    let mut at = 12;
    let mut found = false;
    while at + 8 <= end {
        let id: [u8; 4] = input.array(at)?;
        let short = u32::from_le_bytes(input.array(at + 4)?);
        let is_data = &id == b"data";
        let size = match long_data {
            Some(long) if is_data => {
                if short != IN_DS64 && u64::from(short) != long {
                    return Err(HashError::Corrupt("two sizes for the data chunk"));
                }
                long
            }
            _ => u64::from(short),
        };
        let chunk_end = input.end_of(at + 8, size)?;
        if chunk_end > end {
            return Err(HashError::Corrupt("a chunk goes past the end of the RIFF"));
        }
        if is_data {
            if found {
                return Err(HashError::Corrupt("more than one data chunk"));
            }
            found = true;
            sink.copy(input, at + 8, chunk_end)?;
        }
        at = chunk_end + size % 2;
    }
    Ok(())
}
