// SPDX-License-Identifier: GPL-3.0-or-later

//! Minimal [ULID](https://github.com/ulid/spec) generation: a 48-bit
//! millisecond timestamp followed by 80 bits of randomness, Crockford
//! base32-encoded to a 26-character string. Hand-rolled instead of pulling in
//! a crate: the spec is small, and the obvious crate (`ulid`) drags in a
//! `rand`/`wasm-bindgen` dependency chain that is pure dead weight on
//! Android — see the PR body for the `.so` size this avoided. Randomness
//! doesn't need to be cryptographically strong here, just unique enough that
//! two recordings never collide; `getrandom` (already in the dependency tree
//! transitively via `rusqlite`) is the lightest source of OS randomness
//! available.

use std::time::{SystemTime, UNIX_EPOCH};

const CROCKFORD_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// Generates a new ULID string from the current time plus OS randomness.
pub fn new_ulid() -> String {
    let timestamp_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock is before the Unix epoch")
        .as_millis() as u64;
    new_ulid_at(timestamp_ms)
}

/// Generates a new ULID whose time component is `timestamp_ms` instead of
/// "now" -- e.g. a play's `started_at`, so play ids sort by when the play
/// happened rather than by when it was recorded.
pub fn new_ulid_at(timestamp_ms: u64) -> String {
    let mut random = [0u8; 10];
    getrandom::fill(&mut random).expect("OS randomness source is unavailable");

    encode(timestamp_ms, &random)
}

/// `timestamp_ms` must fit in 48 bits (true until year 10889) and `random`
/// supplies the 80 low bits.
fn encode(timestamp_ms: u64, random: &[u8; 10]) -> String {
    let mut bits: u128 = (timestamp_ms as u128) << 80;
    for (i, byte) in random.iter().enumerate() {
        bits |= (*byte as u128) << (8 * (9 - i));
    }

    let mut out = [0u8; 26];
    for (i, slot) in out.iter_mut().enumerate() {
        let shift = 5 * (25 - i);
        let index = ((bits >> shift) & 0x1f) as usize;
        *slot = CROCKFORD_ALPHABET[index];
    }
    String::from_utf8(out.to_vec()).expect("Crockford alphabet is ASCII")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn has_the_expected_shape() {
        let id = new_ulid();
        assert_eq!(id.len(), 26);
        assert!(
            id.chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        );
    }

    #[test]
    fn is_lexicographically_sortable_by_time() {
        let early = encode(0, &[0; 10]);
        let late = encode(1, &[0; 10]);
        assert!(early < late);
    }

    #[test]
    fn many_consecutive_calls_never_collide() {
        let ids: HashSet<String> = (0..10_000).map(|_| new_ulid()).collect();
        assert_eq!(ids.len(), 10_000);
    }
}
