// SPDX-License-Identifier: GPL-3.0-or-later

use std::io::Cursor;

use ishell_audiohash::{HashError, audio_hash};

const ADR_0002: &str = include_str!("../../docs/adr/0002-audio-hash-vectors.txt");
const ADR_0003: &str = include_str!("../../docs/adr/0003-audio-hash-vectors.txt");
const ADR_0004: &str = include_str!("../../docs/adr/0004-audio-hash-vectors.txt");

struct Vector {
    name: &'static str,
    hash: Option<&'static str>,
    file: Vec<u8>,
}

fn vectors() -> Vec<Vector> {
    let lines = [ADR_0002, ADR_0003, ADR_0004]
        .into_iter()
        .flat_map(str::lines)
        .filter(|line| !line.starts_with('#'));
    lines
        .map(|line| {
            let [name, hash, hex] = line.split(' ').collect::<Vec<_>>()[..] else {
                panic!("bad line: {line}");
            };
            let byte = |i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap();
            Vector {
                name,
                hash: (hash != "none").then_some(hash),
                file: (0..hex.len()).step_by(2).map(byte).collect(),
            }
        })
        .collect()
}

fn vector(name: &str) -> Vec<u8> {
    let vector = vectors().into_iter().find(|vector| vector.name == name);
    vector.unwrap().file
}

fn hash(file: &[u8]) -> Result<String, HashError> {
    audio_hash(Cursor::new(file)).map(|hash| hash.to_string())
}

macro_rules! assert_fails {
    ($file:expr, $error:pat) => {
        let result = hash(&$file);
        assert!(matches!(result, Err($error)), "got {result:?}");
    };
}

fn audio() -> Vec<u8> {
    (0..5000u32).map(|i| (i * 7 % 251) as u8).collect()
}

/// A tag far bigger than any buffer, as one with a cover is.
fn cover() -> Vec<u8> {
    vec![0xff; 3 << 20]
}

fn id3v2(content: &[u8]) -> Vec<u8> {
    let size = [21, 14, 7, 0].map(|shift| (content.len() >> shift & 0x7f) as u8);
    [b"ID3\x04\0\0", &size[..], content].concat()
}

fn id3v1() -> Vec<u8> {
    let mut tag = b"TAGFarol".to_vec();
    tag.resize(128, 0);
    tag
}

fn ape(version: u32) -> Vec<u8> {
    let mut tag = b"APETAGEX".to_vec();
    for field in [version, 32, 0, 0, 0, 0] {
        tag.extend(field.to_le_bytes());
    }
    tag
}

/// MPEG-1, 128 kbit/s, 44.1 kHz, stereo: 417 bytes a frame.
const HEADER: [u8; 4] = [0xff, 0xfb, 0x90, 0x00];

fn mp3(audio: &[u8]) -> Vec<u8> {
    frames(HEADER, 417, audio)
}

/// Frames of `size` bytes with `audio` in them. The last may be cut short.
fn frames(header: [u8; 4], size: usize, audio: &[u8]) -> Vec<u8> {
    let frames = audio.chunks(size - 4);
    frames.flat_map(|part| [&header, part].concat()).collect()
}

fn flac(blocks: &[(u8, &[u8])], audio: &[u8]) -> Vec<u8> {
    let mut file = b"fLaC".to_vec();
    for (i, (kind, content)) in blocks.iter().enumerate() {
        let last = if i + 1 == blocks.len() { 0x80 } else { 0 };
        file.push(kind | last);
        file.extend(&(content.len() as u32).to_be_bytes()[1..]);
        file.extend(*content);
    }
    [&file, audio].concat()
}

fn mp4_box(kind: &[u8; 4], content: &[u8]) -> Vec<u8> {
    let size = (content.len() as u32 + 8).to_be_bytes();
    [&size, &kind[..], content].concat()
}

fn riff(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let mut body = b"WAVE".to_vec();
    for (id, content) in chunks {
        body.extend(*id);
        body.extend((content.len() as u32).to_le_bytes());
        body.extend(*content);
        body.resize(body.len().next_multiple_of(2), 0);
    }
    [b"RIFF", &(body.len() as u32).to_le_bytes()[..], &body].concat()
}

/// The packets of one stream, at most `per_page` segments in each page.
fn ogg(serial: u32, packets: &[&[u8]], per_page: usize) -> Vec<u8> {
    let mut segments: Vec<(u8, &[u8], bool)> = Vec::new();
    for packet in packets {
        let mut starts = true;
        let mut rest = *packet;
        loop {
            let (part, after) = rest.split_at(rest.len().min(255));
            segments.push((part.len() as u8, part, starts));
            (rest, starts) = (after, false);
            if part.len() < 255 {
                break;
            }
        }
    }
    // The first packet has a page to itself.
    let pages: Vec<_> = std::iter::once(&segments[..1])
        .chain(segments[1..].chunks(per_page))
        .collect();
    let mut file = Vec::new();
    for (i, page) in pages.iter().enumerate() {
        let continued = u8::from(!page[0].2);
        let first = u8::from(i == 0) << 1;
        let last = u8::from(i + 1 == pages.len()) << 2;
        file.extend(b"OggS\0");
        file.push(continued | first | last);
        file.extend([0; 8]);
        file.extend(serial.to_le_bytes());
        file.extend((i as u32).to_le_bytes());
        file.extend([0; 4]);
        file.push(page.len() as u8);
        file.extend(page.iter().map(|segment| segment.0));
        page.iter().for_each(|segment| file.extend(segment.1));
    }
    file
}

fn opus(serial: u32, comment: &[u8], audio: &[u8], per_page: usize) -> Vec<u8> {
    ogg(serial, &[b"OpusHead", comment, audio, b"end"], per_page)
}

#[test]
fn every_vector_of_the_adrs() {
    let vectors = vectors();
    assert_eq!(vectors.len(), 21 + 6 + 13);
    for vector in vectors {
        match (hash(&vector.file), vector.hash) {
            (Ok(actual), Some(expected)) => assert_eq!(actual, expected, "{}", vector.name),
            (Err(HashError::NoAudio), None) => {}
            (actual, expected) => panic!("{}: {actual:?}, not {expected:?}", vector.name),
        }
    }
}

#[test]
fn tags_do_not_change_the_hash() {
    let (audio, cover) = (audio(), cover());

    let bare = mp3(&audio);
    let tagged = [id3v2(&cover), id3v2(b"x"), bare.clone(), ape(2000), id3v1()].concat();
    assert_eq!(hash(&bare).unwrap(), hash(&tagged).unwrap());

    let info = [0; 34];
    let bare = flac(&[(0, &info)], &audio);
    let tagged = flac(
        &[(0, &info), (4, b"Farol"), (6, &cover), (1, &cover)],
        &audio,
    );
    let tagged = [id3v2(&cover), tagged, id3v1()].concat();
    assert_eq!(hash(&bare).unwrap(), hash(&tagged).unwrap());

    let mdat = mp4_box(b"mdat", &audio);
    let ftyp = mp4_box(b"ftyp", b"M4A ");
    let bare = [ftyp.clone(), mdat.clone(), mp4_box(b"moov", b"x")].concat();
    let tagged = [ftyp, mp4_box(b"moov", &cover), mdat].concat();
    assert_eq!(hash(&bare).unwrap(), hash(&tagged).unwrap());

    let bare = riff(&[(b"data", &audio)]);
    let tagged = riff(&[(b"LIST", b"odd"), (b"data", &audio), (b"id3 ", &cover)]);
    assert_eq!(hash(&bare).unwrap(), hash(&tagged).unwrap());

    let bare = opus(1, b"OpusTags", &audio, 255);
    let tagged = opus(2, &cover, &audio, 7);
    assert_eq!(hash(&bare).unwrap(), hash(&tagged).unwrap());
}

/// Puts audio in a file of some format.
type Build = fn(&[u8]) -> Vec<u8>;

#[test]
fn any_audio_byte_changes_the_hash() {
    let audio = audio();
    let files: [Build; 5] = [
        mp3,
        |audio| flac(&[(0, &[0; 34])], audio),
        |audio| [mp4_box(b"ftyp", b"M4A "), mp4_box(b"mdat", audio)].concat(),
        |audio| riff(&[(b"data", audio)]),
        |audio| opus(1, b"OpusTags", audio, 9),
    ];
    for file in files {
        let original = hash(&file(&audio)).unwrap();
        for at in [0, 1, 254, 255, 2500, audio.len() - 1] {
            let mut changed = audio.clone();
            changed[at] ^= 1;
            assert_ne!(hash(&file(&changed)).unwrap(), original, "byte {at}");
        }
    }
}

#[test]
fn a_truncated_file_never_keeps_its_hash() {
    for Vector {
        name,
        hash: whole,
        file,
    } in vectors()
    {
        let Some(whole) = whole else { continue };
        for size in 0..file.len() {
            let Ok(cut) = hash(&file[..size]) else {
                continue;
            };
            if name.starts_with("mp4") {
                // Cut between two boxes, with all of the audio still there.
                assert!(cut != whole || file.len() - size == 19, "{name} at {size}");
            } else {
                // Neither MP3, AAC nor FLAC says where its audio ends. What
                // may still match is a file that only lost whole tags.
                assert!(["mp3", "aac", "flac"].iter().any(|f| name.starts_with(f)));
                assert!(cut != whole || name != "mp3-bare" && name != "flac-bare");
            }
        }
    }

    let tagged = [id3v2(&cover()), mp3(&audio())].concat();
    assert_fails!(tagged[..1 << 20], HashError::Truncated);
    let tagged = flac(&[(0, &[0; 34]), (6, &cover())], &audio());
    assert_fails!(tagged[..1 << 20], HashError::Truncated);
}

#[test]
fn damaged_files_never_panic() {
    for Vector { file, .. } in vectors() {
        for at in 0..file.len() {
            for value in [0, 1, 0x7f, 0x80, 0xff, file[at] ^ 1] {
                let mut damaged = file.clone();
                damaged[at] = value;
                let _ = hash(&damaged);
                let _ = hash(&damaged[at..]);
            }
        }
    }
    // The tag at the end reaches back into the signature.
    let mut file = [b"fLaC".to_vec(), ape(2000)].concat();
    file[16] = 34;
    assert_fails!(file, HashError::Truncated);
}

#[test]
fn what_the_adr_does_not_cover_is_refused() {
    let audio = audio();
    assert_fails!([], HashError::NoAudio);
    assert_fails!(audio, HashError::Unsupported);
    assert_fails!(b"RIFF\x04\0\0\0AVI "[..], HashError::Unsupported);
    // MPEG layer II.
    assert_fails!(
        [&[0xff, 0xfd, 0x90, 0], &audio[..]].concat(),
        HashError::Unsupported
    );
    // Tags the definition does not list.
    assert_fails!([mp3(&audio), ape(1000)].concat(), HashError::Unsupported);
    let lyrics3v1 = [mp3(&audio), b"LYRICSBEGINlaLYRICSEND".to_vec(), id3v1()];
    assert_fails!(lyrics3v1.concat(), HashError::Unsupported);
    let mut extended = b"TAG+".to_vec();
    extended.resize(227, 0);
    assert_fails!(
        [mp3(&audio), extended, id3v1()].concat(),
        HashError::Unsupported
    );
    // Tags around formats that do not have them.
    assert_fails!(
        [id3v2(b"x"), vector("wav")].concat(),
        HashError::Unsupported
    );
    assert_fails!([vector("opus"), id3v1()].concat(), HashError::Corrupt(_));
}

#[test]
fn an_ffmpeg_copy_with_new_tags_keeps_the_hash() {
    let mut copies = 0;
    for after in vectors() {
        let Some(name) = after.name.strip_suffix("-after-ffmpeg-copy") else {
            continue;
        };
        let before = vector(name);
        assert!(!before.starts_with(b"ID3") && after.file.starts_with(b"ID3"));
        // ffmpeg signs the Info frame that it writes.
        let signed = |file: &[u8]| file.windows(4).any(|bytes| bytes == b"Lavf");
        assert!(!signed(&before) && signed(&after.file), "{name}");
        assert_eq!(hash(&before).unwrap(), hash(&after.file).unwrap(), "{name}");
        copies += 1;
    }
    assert_eq!(copies, 8);
}

/// A frame of `size` bytes with `mark` at `at`.
fn marked(header: [u8; 4], size: usize, mark: &[u8; 4], at: usize) -> Vec<u8> {
    let mut frame = header.to_vec();
    frame.resize(size, 0);
    frame[at..at + 4].copy_from_slice(mark);
    frame
}

#[test]
fn index_frames_are_not_audio() {
    for (header, size, at) in [
        (HEADER, 417, 36),                   // MPEG-1, stereo
        ([0xff, 0xfb, 0x92, 0xc0], 418, 21), // MPEG-1, mono, padded
        ([0xff, 0xfa, 0x90, 0x00], 417, 36), // with a CRC
        ([0xff, 0xfa, 0x90, 0x00], 417, 38), // with a CRC, counted
        ([0xff, 0xf3, 0x80, 0x00], 208, 21), // MPEG-2, stereo
        ([0xff, 0xf3, 0x80, 0xc0], 208, 13), // MPEG-2, mono
        ([0xff, 0xe3, 0x88, 0xc0], 576, 13), // MPEG-2.5, mono
    ] {
        let audio = frames(header, size, &audio());
        let expected = hash(&audio).unwrap();
        for (mark, at) in [(b"Xing", at), (b"Info", at), (b"VBRI", 36)] {
            let index = marked(header, size, mark, at);
            let file = [index.clone(), audio.clone()].concat();
            assert_eq!(hash(&file).unwrap(), expected, "{header:x?} at {at}");
            // ffmpeg may put a new one before the old.
            let file = [index.repeat(2), audio.clone()].concat();
            assert_eq!(hash(&file).unwrap(), expected, "{header:x?} at {at}");
            // After the audio began, or anywhere else in the frame, it is
            // audio like any other.
            assert_ne!(hash(&[audio.clone(), index].concat()).unwrap(), expected);
            let file = [marked(header, size, mark, at + 1), audio.clone()].concat();
            assert_ne!(hash(&file).unwrap(), expected);
        }
    }

    let index = marked(HEADER, 417, b"VBRI", 36);
    assert_fails!(index, HashError::NoAudio);
    assert_fails!(index[..400], HashError::Truncated);
}

#[test]
fn stray_bytes_before_the_first_mp3_frame_are_not_audio() {
    let audio = mp3(&audio());
    let expected = hash(&audio).unwrap();
    let fake = |frames: usize| [mp3(&vec![7; 413 * frames]), vec![7; 1000]].concat();
    let strays = [
        vec![0; 1],
        vec![0; 60_000],
        vec![0xff; 999],
        audio[500..834].to_vec(),
        fake(1),
        fake(2),
        fake(3),
        // Looks like the start of an AAC file.
        [&[0xff, 0xf1, 0x50, 0x80], &[7; 700][..]].concat(),
    ];
    for (i, stray) in strays.into_iter().enumerate() {
        let file = [stray.clone(), audio.clone()].concat();
        assert_eq!(hash(&file).unwrap(), expected, "stray {i}");
        let file = [id3v2(&stray), stray, audio.clone(), id3v1()].concat();
        assert_eq!(hash(&file).unwrap(), expected, "tagged stray {i}");
    }

    // Never found, or never proven.
    assert_fails!([vec![0; 70_000], audio].concat(), HashError::Unsupported);
    assert_fails!(fake(3), HashError::Unsupported);
    // A file too short to have enough frames counts only from its start.
    let short = mp3(&[7; 800]);
    assert!(hash(&short).is_ok());
    assert_fails!([vec![0; 10], short].concat(), HashError::Unsupported);
}

#[test]
fn ogg_streams() {
    let audio = audio();
    let one = opus(1, b"OpusTags", &audio, 9);
    let two = opus(2, b"OpusTags", b"another", 9);
    let theora = ogg(3, &[b"\x80theora", b"video"], 9);

    // One after the other: the packets of both, in order.
    let joined = opus(1, b"OpusTags", &[&audio[..], b"endanother"].concat(), 9);
    assert_eq!(
        hash(&[one.clone(), two.clone()].concat()).unwrap(),
        hash(&joined).unwrap()
    );

    // Next to a video. Its first page is 27 + 1 + 7 bytes, theirs one more.
    let muxed = [&theora[..35], &one[..36], &theora[35..], &one[36..]].concat();
    assert_eq!(hash(&muxed).unwrap(), hash(&one).unwrap());
    assert_fails!(theora, HashError::Unsupported);

    // Two at the same time.
    let muxed = [&one[..36], &two[..36], &one[36..], &two[36..]].concat();
    assert_fails!(muxed, HashError::Unsupported);

    // An Ogg FLAC that does not count its headers.
    let counted = [b"\x7fFLAC\x01\0\0\x02fLaC", &[0; 38][..]].concat();
    let mut uncounted = counted.clone();
    uncounted[8] = 0;
    let of = |first: &[u8]| ogg(1, &[first, b"\x04tag", b"\x81pad", b"\xff\xf8", &audio], 9);
    assert_eq!(hash(&of(&counted)).unwrap(), hash(&of(&uncounted)).unwrap());
}

#[test]
fn rf64_takes_the_size_from_ds64() {
    let audio = audio();
    let mut ds64 = vec![0; 28];
    ds64[8..16].copy_from_slice(&(audio.len() as u64).to_le_bytes());
    let mut file = riff(&[(b"ds64", &ds64), (b"data", &audio)]);
    let size = file.len() as u64 - 8;
    file[..8].copy_from_slice(b"RF64\xff\xff\xff\xff");
    file[20..28].copy_from_slice(&size.to_le_bytes());
    let expected = hash(&riff(&[(b"data", &audio)])).unwrap();
    assert_eq!(hash(&file).unwrap(), expected);
    file[52..56].copy_from_slice(&[0xff; 4]);
    assert_eq!(hash(&file).unwrap(), expected);
    file[52..56].copy_from_slice(&[1, 0, 0, 0]);
    assert_fails!(file, HashError::Corrupt(_));
}
