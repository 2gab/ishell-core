// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use crate::library::{Library, LibraryError};

const V4: usize = 4;

#[test]
fn applies_cleanly_from_scratch() {
    let conn = Connection::open_in_memory().unwrap();
    apply(&conn).unwrap();
    assert_eq!(version_of(&conn).unwrap(), i64::from(SCHEMA_VERSION));
}

#[test]
fn is_idempotent() {
    let conn = Connection::open_in_memory().unwrap();
    apply(&conn).unwrap();
    apply(&conn).unwrap();
}

/// A database as 1.0 leaves it: a playlist with three commits and the queue
/// on it, "Farol" in the library, "Neblina" (twice) and "Ressaca" gone.
fn schema_4() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    conn.pragma_update(None, "foreign_keys", "ON").unwrap();
    apply_up_to(&conn, V4).unwrap();
    conn.execute_batch(
        "INSERT INTO source VALUES ('s1', 'mediastore', 'external', 1, 3);
         INSERT INTO source VALUES ('s2', 'saf_tree', 'content://tree/a', 1, 5);
         INSERT INTO recording (id, title, title_sort, artist, artist_sort, album, album_sort,
             album_artist, album_artist_sort, effective_artist, effective_artist_sort, track_no,
             disc_no, duration_ms, mbid, added_at, updated_at)
         VALUES ('r1', 'Farol', 'farol', 'Lia Prado', 'lia prado', 'Mar Aberto', 'mar aberto',
             'Vários', 'varios', 'Vários', 'varios', 3, 1, 200000, 'mb-1', 1, 1),
            ('r2', 'Unused', 'unused', NULL, NULL, NULL, NULL, NULL, NULL, 'unknown artist',
             'unknown artist', NULL, NULL, NULL, NULL, 1, 1);
         INSERT INTO location VALUES ('r1', 's1', 'content://media/57', 900, 10, 3),
            ('r1', 's2', 'content://tree/a/farol.flac', 950, 11, 5),
            ('r2', 's1', 'content://media/58', 1, 1, 3);
         INSERT INTO playlist_commit (id, parent_commit_id, message, created_at, added, removed)
         VALUES ('c1', NULL, 'um', 10, 2, 0), ('c2', 'c1', 'dois', 20, 1, 0),
            ('c3', 'c2', 'três', 30, 0, 1);
         INSERT INTO playlist VALUES ('p1', 'estrada', 'c3', 10, 30);
         INSERT INTO playlist_operation VALUES
            ('c1', 0, 'insert', 'i1', NULL, 'r1', 'Farol', 'Lia Prado', 'Mar Aberto', 200000),
            ('c1', 1, 'insert', 'i2', 'i1', NULL, 'Neblina', NULL, NULL, 100000),
            ('c2', 0, 'insert', 'i3', 'i2', NULL, 'Neblina', NULL, NULL, 100000),
            ('c3', 0, 'remove', 'i2', NULL, NULL, NULL, NULL, NULL, NULL);
         INSERT INTO playlist_commit_item VALUES
            ('c1', 0, 'i1', 'r1', 'Farol', 'Lia Prado', 'Mar Aberto', 200000),
            ('c1', 1, 'i2', NULL, 'Neblina', NULL, NULL, 100000),
            ('c2', 0, 'i1', 'r1', 'Farol', 'Lia Prado', 'Mar Aberto', 200000),
            ('c2', 1, 'i2', NULL, 'Neblina', NULL, NULL, 100000),
            ('c2', 2, 'i3', NULL, 'Neblina', NULL, NULL, 100000),
            ('c3', 0, 'i1', 'r1', 'Farol', 'Lia Prado', 'Mar Aberto', 200000),
            ('c3', 1, 'i3', NULL, 'Neblina', NULL, NULL, 100000);
         INSERT INTO worktree_item VALUES
            (0, 'i1', 'r1', 'Farol', 'Lia Prado', 'Mar Aberto', 200000),
            (1, 'i4', NULL, 'Ressaca', 'Lia Prado', NULL, NULL);
         INSERT INTO worktree_pending_op (kind, item_id, after_item_id, title, artist)
         VALUES ('insert', 'i4', 'i3', 'Ressaca', 'Lia Prado'), ('remove', 'i3', NULL, NULL, NULL);
         UPDATE worktree SET checked_out_playlist_id = 'p1', base_commit_id = 'c3';
         INSERT INTO play VALUES
            ('y1', 'r1', 1, 2, 1, 1, 'completed', 'p1', 'Farol', 'farol', 'Vários', 'varios',
             'Mar Aberto', 'mar aberto', 200000),
            ('y2', NULL, 3, 4, 1, 1, 'skipped', NULL, 'Cais', 'cais', 'Vários', 'varios',
             'Porto', 'porto', 90000),
            ('y3', NULL, 5, 6, 1, 1, 'completed', NULL, 'Cais', 'cais', 'Vários', 'varios',
             'Porto', 'porto', 90000),
            ('y4', NULL, 7, 8, 1, 1, 'completed', NULL, 'Cais', 'cais', 'Vários', 'varios',
             NULL, NULL, 90000);",
    )
    .unwrap();
    conn
}

/// Every row of what 1.0 had, with only the columns it had.
fn contents(conn: &Connection) -> Vec<String> {
    let reference = Connection::open_in_memory().unwrap();
    apply_up_to(&reference, V4).unwrap();
    let mut tables = reference
        .prepare("SELECT name FROM sqlite_schema WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
        .unwrap();
    let tables: Vec<String> = tables
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_>>()
        .unwrap();
    let mut rows = Vec::new();
    for table in tables {
        let old = reference
            .prepare(&format!("SELECT * FROM {table}"))
            .unwrap();
        let columns = old.column_names().collect::<Vec<_>>().join(", ");
        let mut statement = conn
            .prepare(&format!("SELECT {columns} FROM {table} ORDER BY rowid"))
            .unwrap();
        let count = statement.column_count();
        let found = statement
            .query_map([], |row| {
                let values: Vec<String> = (0..count)
                    .map(|i| format!("{:?}", row.get_ref(i).unwrap()))
                    .collect();
                Ok(format!("{table}: {}", values.join(" | ")))
            })
            .unwrap();
        rows.extend(found.collect::<Result<Vec<_>>>().unwrap());
    }
    rows
}

fn count(conn: &Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |row| row.get(0)).unwrap()
}

#[test]
fn from_schema_4_nothing_is_lost_or_changed() {
    let conn = schema_4();
    let before = contents(&conn);
    assert!(before.len() > 25);
    apply(&conn).unwrap();
    assert_eq!(contents(&conn), before);
    assert_eq!(
        count(&conn, "SELECT COUNT(*) FROM pragma_foreign_key_check"),
        0
    );
}

#[test]
fn from_schema_4_every_track_gets_its_identity() {
    let conn = schema_4();
    apply(&conn).unwrap();

    let identity: (String, i64, String, String, String, i64) = conn
        .query_row(
            "SELECT album_artist, track_no, mbid, source_kind, uri, size
             FROM track_identity WHERE id = 'r1' AND recording_id = 'r1'",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .unwrap();
    let uri = "content://tree/a/farol.flac".to_string();
    assert_eq!(
        identity,
        (
            "Vários".into(),
            3,
            "mb-1".into(),
            "saf_tree".into(),
            uri,
            950
        ),
        "the preferred location"
    );

    // Two items that look the same stay apart, in every commit that has them.
    let of = |item: &str| {
        count(
            &conn,
            &format!(
                "SELECT COUNT(*) FROM playlist_commit_item WHERE item_id = '{item}' AND identity_id = '{item}'"
            ),
        )
    };
    assert_eq!((of("i2"), of("i3")), (2, 2));

    // r1, i2, i3, i4, and the two kinds of "Cais". Nothing for what no one uses.
    assert_eq!(count(&conn, "SELECT COUNT(*) FROM track_identity"), 6);
    for (table, only) in [
        ("worktree_item", "1"),
        ("playlist_commit_item", "1"),
        ("playlist_operation", "kind = 'insert'"),
        ("worktree_pending_op", "kind = 'insert'"),
        ("play", "1"),
    ] {
        let wrong = format!(
            "SELECT COUNT(*) FROM {table} t LEFT JOIN track_identity i ON i.id = t.identity_id
             WHERE ({only}) != (i.id IS NOT NULL) OR i.recording_id IS NOT t.recording_id"
        );
        assert_eq!(count(&conn, &wrong), 0, "{table}");
    }
}

#[test]
fn a_migration_that_fails_leaves_the_database_as_it_was() {
    let conn = schema_4();
    let before = contents(&conn);
    // The last index of the migration can't be created.
    conn.execute_batch("CREATE TABLE idx_play_missing (x)")
        .unwrap();
    apply(&conn).unwrap_err();
    assert_eq!(version_of(&conn).unwrap(), V4 as i64);
    assert_eq!(contents(&conn), before);

    conn.execute_batch("DROP TABLE idx_play_missing").unwrap();
    apply(&conn).unwrap();
    assert_eq!(contents(&conn), before);
}

#[test]
fn a_database_from_a_newer_version_is_refused_and_untouched() {
    let path =
        std::env::temp_dir().join(format!("ishell-newer-{}.sqlite3", crate::ulid::new_ulid()));
    let conn = Connection::open(&path).unwrap();
    conn.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
        .unwrap();
    drop(conn);
    let before = std::fs::read(&path).unwrap();

    let error = Library::open(path.to_str().unwrap()).err();
    let Some(LibraryError::Database(detail)) = error else {
        panic!("{error:?}");
    };
    assert!(detail.contains("newer"), "{detail}");
    assert_eq!(std::fs::read(&path).unwrap(), before);
    std::fs::remove_file(&path).unwrap();
}
