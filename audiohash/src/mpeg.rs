// SPDX-License-Identifier: GPL-3.0-or-later

//! MP3 and AAC (ADTS), which have no signature of their own.

use std::io::{Read, Seek};
use std::ops::Range;

use crate::input::Input;
use crate::{HashError, Result};

/// How far into the file the first MP3 frame may be. Padding after the tag,
/// or a stream cut mid-frame, puts bytes before it; they count as audio.
const SEARCH: u64 = 64 * 1024;
const MAX_FRAME: u64 = 1441;
const FRAMES_IN_A_ROW: usize = 3;

/// The frame that is not audio: the Xing/Info one, which describes the file
/// and which ffmpeg writes anew whenever it copies the stream. The range is
/// empty if there is none, and `None` means that this is neither format.
pub fn index_frame<R: Read + Seek>(
    input: &mut Input<R>,
    start: u64,
    end: u64,
) -> Result<Option<Range<u64>>> {
    let window = (end - start).min(SEARCH + MAX_FRAME * FRAMES_IN_A_ROW as u64);
    let mut bytes = vec![0; window as usize];
    input.read(start, &mut bytes)?;
    if is_adts(&bytes) {
        return Ok(Some(start..start));
    }
    // One header is enough at the very start. Further in, chance matches are
    // common, so it takes several frames, each ending where the next begins.
    let first = if is_mp3(&bytes) {
        Some(0)
    } else {
        (1..bytes.len().min(SEARCH as usize)).find(|at| is_run(&bytes[*at..]))
    };
    let Some(first) = first else {
        return Ok(None);
    };
    let frame = &bytes[first..];
    let at = start + first as u64;
    // Fraunhofer's index, always at the same place. The definition does not
    // say what to do with it.
    if frame.get(36..40) == Some(b"VBRI") {
        return Err(HashError::Unsupported);
    }
    if !has_xing(frame) {
        return Ok(Some(at..at));
    }
    let size = frame_size(frame).ok_or(HashError::Corrupt("Xing frame without a size"))?;
    let frame_end = at + size as u64;
    if frame_end > end {
        return Err(HashError::Truncated);
    }
    Ok(Some(at..frame_end))
}

/// Whether an MP3 frame has the Xing/Info mark, right after its side info.
fn has_xing(frame: &[u8]) -> bool {
    let is_v1 = frame[1] & 0x08 != 0;
    let is_mono = frame[3] >> 6 == 3;
    let at = match (is_v1, is_mono) {
        (true, false) => 36,
        (true, true) | (false, false) => 21,
        (false, true) => 13,
    };
    let mark = |at| matches!(frame.get(at..at + 4), Some(b"Xing" | b"Info"));
    // Encoders disagree on whether a CRC moves it by two bytes.
    let has_crc = frame[1] & 1 == 0;
    mark(at) || has_crc && mark(at + 2)
}

fn is_adts(bytes: &[u8]) -> bool {
    matches!(bytes, [0xff, b1, b2, _, ..] if b1 & 0xf6 == 0xf0 && b2 >> 2 & 0xf < 13)
}

fn is_mp3(bytes: &[u8]) -> bool {
    matches!(bytes, [0xff, b1, b2, _, ..]
        if b1 & 0xe6 == 0xe2 && b1 & 0x18 != 0x08 && b2 >> 4 != 15 && b2 & 0x0c != 0x0c)
}

fn is_run(bytes: &[u8]) -> bool {
    let mut at = 0;
    for _ in 0..FRAMES_IN_A_ROW {
        let Some(frame) = bytes.get(at..).filter(|frame| is_mp3(frame)) else {
            return false;
        };
        // Same version and sample rate throughout.
        if frame[1] & 0xfe != bytes[1] & 0xfe || frame[2] & 0x0c != bytes[2] & 0x0c {
            return false;
        }
        let Some(size) = frame_size(frame) else {
            return false;
        };
        at += size;
    }
    true
}

/// `None` for the free format, whose frames do not declare a size.
fn frame_size(header: &[u8]) -> Option<usize> {
    const V1: [usize; 15] = [
        0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
    ];
    const V2: [usize; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
    const RATES: [usize; 3] = [44_100, 48_000, 32_000];

    let (kbps, slots, divisor) = match header[1] >> 3 & 3 {
        3 => (V1, 144_000, 1),
        2 => (V2, 72_000, 2),
        _ => (V2, 72_000, 4),
    };
    let kbps = kbps[usize::from(header[2] >> 4)];
    let rate = RATES[usize::from(header[2] >> 2 & 3)] / divisor;
    let padding = usize::from(header[2] >> 1 & 1);
    (kbps != 0).then(|| slots * kbps / rate + padding)
}
