// SPDX-License-Identifier: GPL-3.0-or-later

//! Short, stable 5-character hex ids for display (`CommitRow::short`,
//! `PlaylistRow::head_short`) -- the lazygit-style short hash shown next to
//! a commit message. Deliberately **not** a substring of the id: ids here
//! are ULIDs, whose leading characters are a millisecond timestamp (see
//! `crate::ulid`), so two commits made moments apart would share most of
//! their prefix and only diverge in the last few characters -- the opposite
//! of what a short hash is for. Instead this hashes the *whole* id with
//! FNV-1a (hand-rolled for the same reason `crate::ulid` hand-rolls ULIDs:
//! avoids pulling in a hashing crate for eight lines of arithmetic) and
//! renders the low 20 bits as 5 lowercase hex digits. Like a truncated git
//! hash, two different ids can in principle collide on their short form;
//! unlike git, nothing here grows the display length on collision -- that's
//! an acceptable, documented limitation at the dataset sizes a local
//! playlist history reaches.

const FNV_OFFSET_BASIS: u32 = 0x811c_9dc5;
const FNV_PRIME: u32 = 0x0100_0193;

fn fnv1a_32(bytes: &[u8]) -> u32 {
    let mut hash = FNV_OFFSET_BASIS;
    for byte in bytes {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// Derives a stable 5-character lowercase hex id from `id`, for display
/// next to a commit message or playlist head -- see the module doc for why
/// this hashes the full id instead of taking a prefix.
pub fn short_hash(id: &str) -> String {
    format!("{:05x}", fnv1a_32(id.as_bytes()) & 0x000f_ffff)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_five_lowercase_hex_characters() {
        let short = short_hash("01ARZ3NDEKTSV4RRFFQ69G5FAV");
        assert_eq!(short.len(), 5);
        assert!(
            short
                .chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
    }

    #[test]
    fn is_stable_for_the_same_id() {
        assert_eq!(short_hash("same-id"), short_hash("same-id"));
    }

    #[test]
    fn does_not_just_reuse_the_shared_ulid_time_prefix() {
        // Two ULIDs minted a millisecond apart share their leading
        // characters (the timestamp) almost entirely -- a short hash must
        // not reduce to "take a prefix", or near-simultaneous commits would
        // collide far more often than their random tail would suggest.
        let a = short_hash("01ARZ3NDEKTSV4RRFFQ69G5FAA");
        let b = short_hash("01ARZ3NDEKTSV4RRFFQ69G5FAB");
        assert_ne!(a, b);
    }

    #[test]
    fn different_ids_usually_differ() {
        let hashes: std::collections::HashSet<String> =
            (0..1000).map(|i| short_hash(&format!("id-{i}"))).collect();
        // Not a uniqueness guarantee (collisions are possible by design,
        // see module doc) -- just a sanity check that it's not degenerate.
        assert!(hashes.len() > 950);
    }
}
