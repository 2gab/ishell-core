// SPDX-License-Identifier: GPL-3.0-or-later

use std::io::{Read, Seek};

use crate::input::{Input, Sink};
use crate::{HashError, Result};

const PAGE_HEADER: u64 = 27;
const MAX_PAGE_BODY: usize = 255 * 255;
/// Far more than any real file has; it bounds the memory a bad one can use.
const MAX_OTHER_STREAMS: usize = 64;

const CONTINUED: u8 = 1;
const FIRST: u8 = 2;
const LAST: u8 = 4;

/// The header packets still to come in a stream.
enum Headers {
    Left(u32),
    /// An Ogg FLAC that does not say how many it has.
    UntilFrame,
}

struct AudioStream {
    serial: [u8; 4],
    headers: Headers,
    /// The packet that goes on in the next page: whether it is audio.
    open: Option<bool>,
}

/// The audio packets, without the page structure around them.
pub fn hash<R: Read + Seek>(input: &mut Input<R>, sink: &mut Sink) -> Result<()> {
    let mut body = vec![0; MAX_PAGE_BODY];
    let mut audio: Option<AudioStream> = None;
    let mut others: Vec<[u8; 4]> = Vec::new();
    let mut any_audio = false;
    let mut at = 0;

    while at < input.len() {
        let header: [u8; PAGE_HEADER as usize] = input.array(at)?;
        if !header.starts_with(b"OggS\0") {
            return Err(HashError::Corrupt("Ogg page"));
        }
        let flags = header[5];
        let serial = [header[14], header[15], header[16], header[17]];
        let mut lacing = [0; 255];
        let lacing = &mut lacing[..usize::from(header[26])];
        input.read(at + PAGE_HEADER, lacing)?;
        let body_at = at + PAGE_HEADER + lacing.len() as u64;
        let body_size = lacing.iter().map(|size| usize::from(*size)).sum();
        at = input.end_of(body_at, body_size as u64)?;
        let body = &mut body[..body_size];

        let is_current = audio.as_ref().is_some_and(|audio| audio.serial == serial);
        let other = others.iter().position(|other| *other == serial);
        if flags & FIRST != 0 {
            if is_current || other.is_some() {
                return Err(HashError::Corrupt("an Ogg stream starts twice"));
            }
            input.read(body_at, body)?;
            if let Some(headers) = identify(body) {
                // Two at once: the definition does not say how to order
                // packets that overlap. One after the other is fine.
                if audio.is_some() {
                    return Err(HashError::Unsupported);
                }
                any_audio = true;
                audio = Some(AudioStream {
                    serial,
                    headers,
                    open: None,
                });
            } else {
                if others.len() == MAX_OTHER_STREAMS {
                    return Err(HashError::Unsupported);
                }
                if flags & LAST == 0 {
                    others.push(serial);
                }
                continue;
            }
        } else if let Some(index) = other {
            if flags & LAST != 0 {
                others.swap_remove(index);
            }
            continue;
        } else if is_current {
            input.read(body_at, body)?;
        } else {
            return Err(HashError::Corrupt("an Ogg stream without a start"));
        }

        if let Some(stream) = &mut audio {
            stream.page(flags, lacing, body, sink)?;
            if flags & LAST != 0 {
                if stream.open.is_some() {
                    return Err(HashError::Truncated);
                }
                audio = None;
            }
        }
    }

    if audio.is_some() {
        // The last page of a stream is marked, and it never came.
        return Err(HashError::Truncated);
    }
    if !any_audio {
        return Err(HashError::Unsupported);
    }
    Ok(())
}

impl AudioStream {
    fn page(&mut self, flags: u8, lacing: &[u8], body: &[u8], sink: &mut Sink) -> Result<()> {
        if !lacing.is_empty() && (flags & CONTINUED != 0) != self.open.is_some() {
            return Err(HashError::Corrupt("an Ogg packet lost a part"));
        }
        let mut rest = body;
        // A packet is a run of 255s and the first size below that.
        for sizes in lacing.split_inclusive(|size| *size < 255) {
            let size = sizes.iter().map(|size| usize::from(*size)).sum();
            let (part, after) = rest.split_at(size);
            rest = after;
            let is_audio = match self.open.take() {
                Some(is_audio) => is_audio,
                None => self.headers.next_is_audio(part),
            };
            if is_audio {
                sink.update(part);
            }
            if sizes.last() == Some(&255) {
                self.open = Some(is_audio);
            }
        }
        Ok(())
    }
}

impl Headers {
    fn next_is_audio(&mut self, packet: &[u8]) -> bool {
        match self {
            Headers::Left(0) => true,
            Headers::Left(left) => {
                *left -= 1;
                false
            }
            Headers::UntilFrame => {
                let is_frame = packet.first() == Some(&0xff);
                if is_frame {
                    *self = Headers::Left(0);
                }
                is_frame
            }
        }
    }
}

/// The header packets of the stream that starts with `packet`, if it is audio
/// the definition covers.
fn identify(packet: &[u8]) -> Option<Headers> {
    if packet.starts_with(b"\x01vorbis") {
        return Some(Headers::Left(3));
    }
    if packet.starts_with(b"OpusHead") {
        return Some(Headers::Left(2));
    }
    match packet.strip_prefix(b"\x7fFLAC")? {
        [_, _, 0, 0, ..] => Some(Headers::UntilFrame),
        [_, _, high, low, ..] => Some(Headers::Left(
            1 + u32::from(u16::from_be_bytes([*high, *low])),
        )),
        _ => None,
    }
}
