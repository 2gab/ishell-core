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
];

pub fn apply(conn: &Connection) -> Result<()> {
    let current_version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;

    for (index, sql) in MIGRATIONS.iter().enumerate() {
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
mod tests {
    use super::*;

    #[test]
    fn applies_cleanly_from_scratch() {
        let conn = Connection::open_in_memory().unwrap();
        apply(&conn).unwrap();

        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap();
        assert_eq!(version, MIGRATIONS.len() as i64);
    }

    #[test]
    fn is_idempotent() {
        let conn = Connection::open_in_memory().unwrap();
        apply(&conn).unwrap();
        apply(&conn).unwrap();
    }
}
