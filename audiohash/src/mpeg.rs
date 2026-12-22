// SPDX-License-Identifier: GPL-3.0-or-later

//! MP3 and AAC (ADTS), which have no signature of their own.

use std::io::{Read, Seek};

use crate::input::Input;
use crate::{HashError, Result};

/// How far into the file the first MP3 frame may be, as in ffmpeg.
const SEARCH: usize = 64 * 1024;
const MAX_FRAME: usize = 1441;
/// How many frames, each ending where the next begins, prove that the first
/// is real. ffmpeg settles for two and puts an index before them, so three
/// may still be stray bytes that it copied. See ADR 0004.
const FRAMES_IN_A_ROW: usize = 4;

/// Where the audio starts: after any stray bytes and index frames, if it is
/// MP3. `None` means that this is neither format.
pub fn first_frame<R: Read + Seek>(
    input: &mut Input<R>,
    start: u64,
    end: u64,
) -> Result<Option<u64>> {
    let window = (end - start).min((SEARCH + MAX_FRAME * FRAMES_IN_A_ROW) as u64);
    let mut bytes = vec![0; window as usize];
    input.read(start, &mut bytes)?;

    let search = 0..bytes.len().min(SEARCH);
    let first = match search
        .into_iter()
        .find(|at| run(&bytes[*at..]) == Run::Proven)
    {
        Some(first) => first,
        None if is_adts(&bytes) => return Ok(Some(start)),
        // Too short to prove, but with nothing in it that says otherwise.
        None if run(&bytes) == Run::CutShort => 0,
        None => return Ok(None),
    };

    // There may be several: ffmpeg does not notice one that comes after stray
    // bytes, and writes its own before it.
    let mut at = start + first as u64;
    while let Some(size) = index_frame(input, at, end)? {
        at += size;
        if at > end {
            return Err(HashError::Truncated);
        }
    }
    Ok(Some(at))
}

/// The size of the frame at `at`, if it describes the file instead of having
/// audio.
fn index_frame<R: Read + Seek>(input: &mut Input<R>, at: u64, end: u64) -> Result<Option<u64>> {
    let mut frame = [0; 42];
    let available = (end - at).min(frame.len() as u64) as usize;
    input.read(at, &mut frame[..available])?;
    if !is_mp3(&frame) || !has_index(&frame) {
        return Ok(None);
    }
    Ok(frame_size(&frame).map(|size| size as u64))
}

/// Whether an MP3 frame has the mark of an index: Xing/Info, right after the
/// side info, or Fraunhofer's VBRI, always at the same place.
fn has_index(frame: &[u8; 42]) -> bool {
    let is_v1 = frame[1] & 0x08 != 0;
    let is_mono = frame[3] >> 6 == 3;
    let at = match (is_v1, is_mono) {
        (true, false) => 36,
        (true, true) | (false, false) => 21,
        (false, true) => 13,
    };
    let is_xing = |at| matches!(&frame[at..at + 4], b"Xing" | b"Info");
    // Encoders disagree on whether a CRC moves it by two bytes.
    let has_crc = frame[1] & 1 == 0;
    is_xing(at) || has_crc && is_xing(at + 2) || &frame[36..40] == b"VBRI"
}

fn is_adts(bytes: &[u8]) -> bool {
    matches!(bytes, [0xff, b1, b2, _, ..] if b1 & 0xf6 == 0xf0 && b2 >> 2 & 0xf < 13)
}

fn is_mp3(bytes: &[u8]) -> bool {
    matches!(bytes, [0xff, b1, b2, _, ..]
        if b1 & 0xe6 == 0xe2 && b1 & 0x18 != 0x08 && b2 >> 4 != 15 && b2 & 0x0c != 0x0c)
}

#[derive(PartialEq)]
enum Run {
    Proven,
    /// Only valid frames, but the file ends before there are enough.
    CutShort,
    Broken,
}

fn run(bytes: &[u8]) -> Run {
    let mut at = 0;
    for frames in 0..FRAMES_IN_A_ROW {
        let rest = bytes.get(at..).unwrap_or_default();
        if frames > 0 && rest.len() < 4 {
            return Run::CutShort;
        }
        // Same version and sample rate throughout.
        let is_like_first =
            is_mp3(rest) && rest[1] & 0xfe == bytes[1] & 0xfe && rest[2] & 0x0c == bytes[2] & 0x0c;
        if !is_like_first {
            return Run::Broken;
        }
        let Some(size) = frame_size(rest) else {
            return Run::Broken;
        };
        at += size;
    }
    Run::Proven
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
