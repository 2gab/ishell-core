// SPDX-License-Identifier: GPL-3.0-or-later

use std::io::{Read, Seek};

use crate::input::Input;
use crate::{HashError, Result};

/// Where the metadata blocks end, in a native FLAC stream.
pub fn first_frame<R: Read + Seek>(input: &mut Input<R>, start: u64, end: u64) -> Result<u64> {
    let mut at = start + 4;
    let mut first = true;
    loop {
        if end.saturating_sub(at) < 4 {
            return Err(HashError::Truncated);
        }
        let [kind, size @ ..] = input.array::<4>(at)?;
        let size = u64::from(u32::from_be_bytes([0, size[0], size[1], size[2]]));
        // Every stream starts with a STREAMINFO, and 127 is never a block.
        if first != (kind & 0x7f == 0) || kind & 0x7f == 0x7f {
            return Err(HashError::Corrupt("FLAC metadata"));
        }
        first = false;
        at += 4 + size;
        if at > end {
            return Err(HashError::Truncated);
        }
        if kind & 0x80 != 0 {
            return Ok(at);
        }
    }
}
