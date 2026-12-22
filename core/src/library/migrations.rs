// SPDX-License-Identifier: GPL-3.0-or-later

//! Versioned schema migrations, tracked via SQLite's own `PRAGMA
//! user_version` instead of a crate like `rusqlite_migration`: the migration
//! set here is a short, strictly append-only list of whole-file SQL scripts,
//! and `user_version` is a single integer SQLite already gives us for free —
//! pulling in a migration framework would add a dependency (and its own
//! `.so` size cost on top of `rusqlite`/`bundled`, which already does the
//! heavy lifting) to save maybe a dozen lines of code. Revisit if migrations
//! grow data-dependent (not just schema) or need to run out of order.

use rusqlite::{Connection, Result};

const MIGRATIONS: &[&str] = &[
    include_str!("migrations/0001_init.sql"),
    include_str!("migrations/0002_playlists.sql"),
    include_str!("migrations/0003_listening_history.sql"),
    include_str!("migrations/0004_playlist_activity.sql"),
    include_str!("migrations/0005_track_identity.sql"),
];

/// The schema this build writes: how many migrations there are.
pub const SCHEMA_VERSION: u32 = MIGRATIONS.len() as u32;

pub fn version_of(conn: &Connection) -> Result<i64> {
    conn.query_row("PRAGMA user_version", [], |row| row.get(0))
}

pub fn apply(conn: &Connection) -> Result<()> {
    apply_up_to(conn, MIGRATIONS.len())
}

/// The first `count` migrations only: for tests that need an older database.
pub(crate) fn apply_up_to(conn: &Connection, count: usize) -> Result<()> {
    let current_version = version_of(conn)?;

    for (index, sql) in MIGRATIONS.iter().take(count).enumerate() {
        let version = (index + 1) as i64;
        if version <= current_version {
            continue;
        }
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", version)?;
        tx.commit()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
