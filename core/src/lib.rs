// SPDX-License-Identifier: GPL-3.0-or-later

pub mod history;
mod identity;
pub mod library;
pub(crate) mod normalize;
pub mod playlist;
pub(crate) mod ulid;

pub(crate) fn now_unix_ms() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

/// Crate version, suffixed with the short git SHA at build time when available
/// (e.g. from a source tarball without a `.git` directory, this is omitted).
pub fn core_version() -> String {
    match option_env!("ISHELL_CORE_GIT_SHA") {
        Some(sha) => format!("{}+{sha}", env!("CARGO_PKG_VERSION")),
        None => env!("CARGO_PKG_VERSION").to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn core_version_starts_with_cargo_pkg_version() {
        assert!(core_version().starts_with(env!("CARGO_PKG_VERSION")));
    }
}
