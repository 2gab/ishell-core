// SPDX-License-Identifier: GPL-3.0-or-later

//! Recognising MP3 and AAC (ADTS), which have no signature of their own.

use std::io::{Read, Seek};

use crate::Result;
use crate::input::Input;

/// How far into the file the first MP3 frame may be. Padding after the tag,
/// or a stream cut mid-frame, puts bytes before it; they count as audio.
const SEARCH: u64 = 64 * 1024;
const MAX_FRAME: u64 = 1441;
const FRAMES_IN_A_ROW: usize = 3;

pub fn is_mp3_or_adts<R: Read + Seek>(input: &mut Input<R>, start: u64, end: u64) -> Result<bool> {
    let window = (end - start).min(SEARCH + MAX_FRAME * FRAMES_IN_A_ROW as u64);
    let mut bytes = vec![0; window as usize];
    input.read(start, &mut bytes)?;
    // One header is enough at the very start. Further in, chance matches are
    // common, so it takes several frames, each ending where the next begins.
    Ok(is_adts(&bytes)
        || is_mp3(&bytes)
        || (1..bytes.len().min(SEARCH as usize)).any(|at| is_run(&bytes[at..])))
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
