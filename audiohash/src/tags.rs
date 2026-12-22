// SPDX-License-Identifier: GPL-3.0-or-later

//! The tags around MP3, AAC and FLAC.

use std::io::{Read, Seek};

use crate::input::Input;
use crate::{HashError, Result};

const ID3V2_HEADER: u64 = 10;
const ID3V1: u64 = 128;
const ID3V1_EXTENDED: u64 = 227;
const APE_HEADER: u64 = 32;
const LYRICS3_END: u64 = 15;

/// Where the file starts once its leading tags are gone.
pub fn skip_leading<R: Read + Seek>(input: &mut Input<R>) -> Result<u64> {
    let mut at = 0;
    loop {
        let left = input.len() - at;
        let size = if left >= ID3V2_HEADER && input.array(at)? == *b"ID3" {
            let header: [u8; 10] = input.array(at)?;
            let footer = if header[5] & 0x10 != 0 { 10 } else { 0 };
            ID3V2_HEADER + syncsafe(&header)? + footer
        } else if left >= APE_HEADER && input.array(at)? == *b"APETAGEX" {
            APE_HEADER + ape_size(&input.array(at)?)?
        } else {
            return Ok(at);
        };
        at = input.end_of(at, size)?;
    }
}

/// Where the file ends once its trailing tags are gone.
pub fn skip_trailing<R: Read + Seek>(input: &mut Input<R>, start: u64) -> Result<u64> {
    let mut end = input.len();
    while let Some(size) = trailing(input, start, end)? {
        end = end
            .checked_sub(size)
            .filter(|end| *end >= start)
            .ok_or(HashError::Corrupt("a tag is larger than the file"))?;
    }
    Ok(end)
}

fn trailing<R: Read + Seek>(input: &mut Input<R>, start: u64, end: u64) -> Result<Option<u64>> {
    let left = end - start;
    if left >= ID3V1 && input.array(end - ID3V1)? == *b"TAG" {
        // Two old tags that only exist before an ID3v1. The definition does
        // not list them, and hashing them as audio would tie the hash to
        // the tags.
        let rest = left - ID3V1;
        if rest >= ID3V1_EXTENDED && input.array(end - ID3V1 - ID3V1_EXTENDED)? == *b"TAG+"
            || rest >= 9 && input.array(end - ID3V1 - 9)? == *b"LYRICSEND"
        {
            return Err(HashError::Unsupported);
        }
        return Ok(Some(ID3V1));
    }
    if left >= APE_HEADER && input.array(end - APE_HEADER)? == *b"APETAGEX" {
        let footer: [u8; 32] = input.array(end - APE_HEADER)?;
        let header = if footer[23] & 0x80 != 0 {
            APE_HEADER
        } else {
            0
        };
        return Ok(Some(ape_size(&footer)? + header));
    }
    if left >= LYRICS3_END && input.array(end - 9)? == *b"LYRICS200" {
        let digits: [u8; 6] = input.array(end - LYRICS3_END)?;
        let mut size = LYRICS3_END;
        let mut unit = 100_000;
        for digit in digits {
            if !digit.is_ascii_digit() {
                return Err(HashError::Corrupt("Lyrics3 size"));
            }
            size += u64::from(digit - b'0') * unit;
            unit /= 10;
        }
        return Ok(Some(size));
    }
    if left >= ID3V2_HEADER && input.array(end - ID3V2_HEADER)? == *b"3DI" {
        let footer = input.array(end - ID3V2_HEADER)?;
        return Ok(Some(syncsafe(&footer)? + 2 * ID3V2_HEADER));
    }
    Ok(None)
}

/// The size in an ID3v2 header or footer: four bytes of seven bits.
fn syncsafe(header: &[u8; 10]) -> Result<u64> {
    header[6..].iter().try_fold(0, |size, byte| {
        if byte & 0x80 != 0 {
            return Err(HashError::Corrupt("ID3v2 size"));
        }
        Ok(size << 7 | u64::from(*byte))
    })
}

/// The size in an APEv2 header or footer: the items and the footer.
fn ape_size(block: &[u8; 32]) -> Result<u64> {
    let field = |at: usize| u32::from_le_bytes([0, 1, 2, 3].map(|i| block[at + i]));
    if field(8) != 2000 {
        return Err(HashError::Unsupported);
    }
    let size = u64::from(field(12));
    if size < APE_HEADER {
        return Err(HashError::Corrupt("APEv2 size"));
    }
    Ok(size)
}
