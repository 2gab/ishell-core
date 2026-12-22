// SPDX-License-Identifier: GPL-3.0-or-later

//! Alone in its file: the allocator below counts for the whole process.

use std::alloc::{GlobalAlloc, Layout, System};
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use ishell_audiohash::audio_hash;

struct Counting;

static IN_USE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call goes to the system allocator unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let in_use = IN_USE.fetch_add(layout.size(), Relaxed) + layout.size();
        PEAK.fetch_max(in_use, Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        IN_USE.fetch_sub(layout.size(), Relaxed);
        unsafe { System.dealloc(block, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// `head`, and then zeros up to `len`: a big file that takes no space.
struct Virtual {
    head: Vec<u8>,
    len: u64,
    at: u64,
}

impl Read for Virtual {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let size = (self.len - self.at).min(buffer.len() as u64) as usize;
        buffer[..size].fill(0);
        if let Some(head) = self.head.get(self.at as usize..) {
            let from_head = head.len().min(size);
            buffer[..from_head].copy_from_slice(&head[..from_head]);
        }
        self.at += size as u64;
        Ok(size)
    }
}

impl Seek for Virtual {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.at = match to {
            SeekFrom::Start(at) => at,
            SeekFrom::End(0) => self.len,
            _ => return Err(io::ErrorKind::Unsupported.into()),
        };
        Ok(self.at)
    }
}

#[test]
fn a_big_file_takes_little_memory() {
    const LEN: u64 = 64 << 20;
    let mut frame = b"\xff\xfb\x90\x00".to_vec();
    frame.resize(417, 0);
    let mp3 = frame.repeat(4);
    let mut wav = b"RIFF....WAVEdata....".to_vec();
    wav[4..8].copy_from_slice(&(LEN as u32 - 8).to_le_bytes());
    wav[16..20].copy_from_slice(&(LEN as u32 - 20).to_le_bytes());

    for head in [mp3, wav] {
        let file = Virtual {
            head,
            len: LEN,
            at: 0,
        };
        let before = IN_USE.load(Relaxed);
        PEAK.store(before, Relaxed);
        audio_hash(file).unwrap();
        let used = PEAK.load(Relaxed) - before;
        assert!(used < 512 * 1024, "used {used} bytes");
    }
}
