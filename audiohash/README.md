<!-- SPDX-License-Identifier: GPL-3.0-or-later -->
# ishell-audiohash

A hash of the audio in a file that stays the same when its tags change: `a1:` and the SHA-256 of
the audio bytes, in hex. ishell uses it to find a track again after its file was renamed, moved
or retagged, on the phone and on the PC. This is the only implementation, so both always agree.

It reads the structure of the file and decodes nothing. The definition is
[ADR 0002](../docs/adr/0002-track-identity.md), as changed by
[ADR 0003](../docs/adr/0003-audio-hash-clarifications.md), which also lists what is refused, and
[ADR 0004](../docs/adr/0004-mp3-first-frame.md), on where an MP3 starts. All have test vectors.

| Format | What is hashed |
|---|---|
| AAC (ADTS) | the file without its leading and trailing tags |
| MP3 | the same, from the first proven frame on, without the Xing/Info or VBRI index |
| FLAC | the same as AAC, from the first frame on |
| Ogg (Vorbis, Opus, FLAC) | the audio packets, without the pages |
| MP4, M4A | every top-level `mdat` |
| WAV, RF64 | the `data` chunk |

## Library

```rust
let hash = ishell_audiohash::audio_hash_path("song.flac")?;
println!("{hash}"); // a1:89c7…
```

`audio_hash` takes any `Read + Seek`. Both read the whole file, with less than 512 KiB of memory.

A file without a hash gives a `HashError`: `Unsupported`, `NoAudio`, `Truncated`, `Corrupt` or
`Io`. Damaged files never panic.

## Command line

```console
$ cargo run --release -p ishell-audiohash -- song.flac song.mp3
a1:89c7…  song.flac
a1:02b2…  song.mp3
```

Files without a hash go to stderr, and the exit code is 1.

## Android

`core-ffi` exposes `audioHash(fd)` and `audioHashPath(path)`. A `content://` URI has no path, so
open it and pass the descriptor, off the main thread:

```kotlin
contentResolver.openFileDescriptor(uri, "r")?.use { audioHash(it.fd) }
```

The app keeps ownership of the descriptor. A pipe, which some cloud providers return, gives an
`Io` error.

## Limits

- MP3, AAC and FLAC do not say where their audio ends. If one is cut in the middle of the audio,
  it still gets a hash, but a different one from the whole file.
- An MP3 in the free format has no hash: its frames do not declare their size.
- Converting to another format, or encoding again, changes the hash.
