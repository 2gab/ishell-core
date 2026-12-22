// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use crate::library::{Library, ScannedTrack, SourceDescriptor, SourceKind};

fn store() -> (Library, SqlitePlaylistStore) {
    let lib = Library::open(":memory:").unwrap();
    let store = SqlitePlaylistStore::new(lib.shared_connection());
    (lib, store)
}

/// Seeds `lib` with one recording per `(title, artist, album, duration_ms)`
/// and returns their `recording_id`s in the same order.
fn seed_library(lib: &Library, songs: &[(&str, &str, &str, i64)]) -> Vec<String> {
    let scan = lib
        .begin_scan(SourceDescriptor {
            kind: SourceKind::MediaStore,
            root: "primary".to_string(),
        })
        .unwrap();
    let tracks: Vec<ScannedTrack> = songs
        .iter()
        .enumerate()
        .map(|(i, (title, artist, album, duration_ms))| ScannedTrack {
            uri: format!("content://{i}"),
            title: title.to_string(),
            artist: Some(artist.to_string()),
            album: Some(album.to_string()),
            album_artist: None,
            track_no: Some(i as i64 + 1),
            disc_no: Some(1),
            year: None,
            duration_ms: Some(*duration_ms),
            codec: None,
            bitrate: None,
            sample_rate: None,
            size: Some(1_000),
            mtime: Some(1_000 + i as i64),
            mbid: None,
            ..ScannedTrack::default()
        })
        .collect();
    lib.upsert_batch(&scan, tracks).unwrap();
    lib.finish_scan(scan).unwrap();

    songs
        .iter()
        .map(|(title, artist, album, _)| {
            lib.tracks(artist, Some(album))
                .unwrap()
                .into_iter()
                .find(|t| t.title == *title)
                .unwrap()
                .id
        })
        .collect()
}

fn titles(items: &[ItemRow]) -> Vec<&str> {
    items.iter().map(|item| item.title.as_str()).collect()
}

fn item_id_of(items: &[ItemRow], title: &str) -> String {
    items
        .iter()
        .find(|item| item.title == title)
        .unwrap()
        .item_id
        .clone()
}

/// Reads `commit_id`'s `playlist_operation` rows (the source of truth), in
/// `seq` order.
fn commit_ops(conn: &Connection, commit_id: &str) -> Vec<PendingOp> {
    let mut statement = conn
        .prepare(
            "SELECT kind, item_id, after_item_id, recording_id, title, artist, album, duration_ms,
                    identity_id
             FROM playlist_operation WHERE commit_id = ?1 ORDER BY seq",
        )
        .unwrap();
    statement
        .query_map([commit_id], |row| {
            Ok(PendingOp {
                kind: OpKind::from_db_str(&row.get::<_, String>(0)?),
                item_id: row.get(1)?,
                after_item_id: row.get(2)?,
                recording_id: row.get(3)?,
                title: row.get(4)?,
                artist: row.get(5)?,
                album: row.get(6)?,
                duration_ms: row.get(7)?,
                identity_id: row.get(8)?,
            })
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

/// Replays `commit_id`'s own operations on top of `start` (its parent's
/// list) -- for checking a commit's ops against its materialized cache.
fn replay_commit(conn: &Connection, commit_id: &str, start: Vec<ItemRow>) -> Vec<ItemRow> {
    let mut replayed = start;
    for op in &commit_ops(conn, commit_id) {
        match op.kind {
            OpKind::Insert => {
                let idx = match &op.after_item_id {
                    None => 0,
                    Some(anchor) => position_of(&replayed, anchor).unwrap() + 1,
                };
                replayed.insert(
                    idx,
                    ItemRow {
                        item_id: op.item_id.clone(),
                        available: op.recording_id.is_some(),
                        recording_id: op.recording_id.clone(),
                        identity_id: op.identity_id.clone(),
                        title: op.title.clone().unwrap(),
                        artist: op.artist.clone(),
                        album: op.album.clone(),
                        duration_ms: op.duration_ms,
                    },
                );
            }
            OpKind::Remove => {
                let idx = position_of(&replayed, &op.item_id).unwrap();
                replayed.remove(idx);
            }
            OpKind::Move => {
                let src = position_of(&replayed, &op.item_id).unwrap();
                let item = replayed.remove(src);
                let idx = match &op.after_item_id {
                    None => 0,
                    Some(anchor) => position_of(&replayed, anchor).unwrap() + 1,
                };
                replayed.insert(idx, item);
            }
        }
    }
    replayed
}

/// Every row of every playlist/worktree table, rendered as text -- compared
/// before and after a failing call to assert it changed nothing at all.
fn db_snapshot(lib: &Library) -> Vec<String> {
    const TABLES: &[&str] = &[
        "playlist",
        "playlist_creation",
        "playlist_commit",
        "playlist_operation",
        "playlist_commit_item",
        "worktree",
        "worktree_item",
        "worktree_pending_op",
    ];
    let conn = lib.shared_connection();
    let guard = conn.lock().unwrap();
    let mut out = Vec::new();
    for table in TABLES {
        let mut statement = guard
            .prepare(&format!("SELECT * FROM {table} ORDER BY rowid"))
            .unwrap();
        let columns = statement.column_count();
        let rows: Vec<String> = statement
            .query_map([], |row| {
                let values: Vec<String> = (0..columns)
                    .map(|i| format!("{:?}", row.get_ref(i).unwrap()))
                    .collect();
                Ok(format!("{table}: {}", values.join(" | ")))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        out.extend(rows);
    }
    out
}

#[test]
fn full_flow_worktree_to_commit_to_log_to_diff() {
    let (lib, store) = store();
    let ids = seed_library(
        &lib,
        &[
            ("A", "Artist", "Album", 100_000),
            ("B", "Artist", "Album", 100_000),
            ("C", "Artist", "Album", 100_000),
            ("D", "Artist", "Album", 100_000),
        ],
    );

    store.worktree_replace(ids[0..3].to_vec()).unwrap();
    let wt = store.worktree().unwrap();
    assert!(wt.dirty);
    assert_eq!(titles(&wt.items), vec!["A", "B", "C"]);

    // Detached (no playlist exists yet): create_playlist is how the first
    // commit gets made, not a standalone commit() call -- see the module
    // doc on DetachedWorktree.
    let playlist = store
        .create_playlist("daft-mix", PlaylistSource::Worktree)
        .unwrap();
    assert_eq!(playlist.track_count, 3);
    assert_eq!(
        store.worktree().unwrap().checked_out.unwrap().id,
        playlist.id
    );
    assert!(!store.worktree().unwrap().dirty);

    let first = store.log(&playlist.id).unwrap().into_iter().next().unwrap();
    assert_eq!(first.message, "+3 -0");
    assert_eq!(first.added, 3);
    assert_eq!(first.removed, 0);

    // Drop B, insert D after A.
    let items = store.worktree().unwrap().items;
    store.worktree_remove(&item_id_of(&items, "B")).unwrap();
    let items = store.worktree().unwrap().items;
    store
        .worktree_insert(Some(item_id_of(&items, "A")), vec![ids[3].clone()])
        .unwrap();
    let wt = store.worktree().unwrap();
    assert_eq!(titles(&wt.items), vec!["A", "D", "C"]);

    let second = store.commit("add D, drop B").unwrap();
    assert_eq!(second.added, 1);
    assert_eq!(second.removed, 1);

    let log = store.log(&playlist.id).unwrap();
    assert_eq!(log.len(), 2);
    assert_eq!(log[0].id, second.id, "log is newest first");
    assert_eq!(log[1].id, first.id);

    let diff = store
        .diff(
            PlaylistRef::Commit(first.id.clone()),
            PlaylistRef::Commit(second.id.clone()),
        )
        .unwrap();
    assert_eq!(diff.unchanged, 2, "A and C are unchanged");
    let removed: Vec<&str> = diff
        .lines
        .iter()
        .filter(|l| l.kind == DiffLineKind::Removed)
        .map(|l| l.item.title.as_str())
        .collect();
    let added: Vec<&str> = diff
        .lines
        .iter()
        .filter(|l| l.kind == DiffLineKind::Added)
        .map(|l| l.item.title.as_str())
        .collect();
    assert_eq!(removed, vec!["B"]);
    assert_eq!(added, vec!["D"]);
}

#[test]
fn checkout_with_dirty_worktree_errors_without_force() {
    let (lib, store) = store();
    let ids = seed_library(&lib, &[("A", "Artist", "Album", 100_000)]);

    store.worktree_replace(ids.clone()).unwrap();
    let playlist_a = store
        .create_playlist("a", PlaylistSource::Worktree)
        .unwrap();
    let commit_a = store
        .log(&playlist_a.id)
        .unwrap()
        .into_iter()
        .next()
        .unwrap();

    // Detach from "a" before building up "b", so emptying the worktree and
    // creating "b" below advances a fresh lineage instead of silently
    // moving "a"'s own head.
    store.checkout_commit(&commit_a.id).unwrap();
    store.worktree_replace(vec![]).unwrap();
    let playlist_b = store
        .create_playlist("b", PlaylistSource::Worktree)
        .unwrap();

    // Make the worktree dirty again relative to b's head.
    store.worktree_replace(ids.clone()).unwrap();
    assert!(store.worktree().unwrap().dirty);

    let err = store.checkout(&playlist_a.id, false).unwrap_err();
    assert!(matches!(err, PlaylistError::DirtyWorktree));
    // Unchanged: still dirty, still on b.
    assert_eq!(
        store.worktree().unwrap().checked_out.unwrap().id,
        playlist_b.id
    );

    store.checkout(&playlist_a.id, true).unwrap();
    let wt = store.worktree().unwrap();
    assert!(!wt.dirty);
    assert_eq!(wt.checked_out.unwrap().id, playlist_a.id);
    assert_eq!(titles(&wt.items), vec!["A"]);
}

#[test]
fn checkout_commit_detaches_without_moving_any_head() {
    let (lib, store) = store();
    let ids = seed_library(&lib, &[("A", "Artist", "Album", 100_000)]);
    store.worktree_replace(ids).unwrap();
    let playlist = store
        .create_playlist("a", PlaylistSource::Worktree)
        .unwrap();
    let commit = store.log(&playlist.id).unwrap().into_iter().next().unwrap();

    store.checkout_commit(&commit.id).unwrap();
    let wt = store.worktree().unwrap();
    assert!(
        wt.checked_out.is_none(),
        "detached: no playlist checked out"
    );
    assert_eq!(titles(&wt.items), vec!["A"]);

    // Playlist's head is untouched.
    assert_eq!(store.log(&playlist.id).unwrap().len(), 1);
}

#[test]
fn create_playlist_from_an_old_commit_shares_history_without_copying() {
    let (lib, store) = store();
    let ids = seed_library(
        &lib,
        &[
            ("A", "Artist", "Album", 100_000),
            ("B", "Artist", "Album", 100_000),
        ],
    );

    store.worktree_replace(vec![ids[0].clone()]).unwrap();
    let main = store
        .create_playlist("main", PlaylistSource::Worktree)
        .unwrap();
    let old_commit = store.log(&main.id).unwrap().into_iter().next().unwrap();

    // Advance main with a second commit.
    store.worktree_replace(ids.clone()).unwrap();
    store.commit("add B").unwrap();
    assert_eq!(store.log(&main.id).unwrap().len(), 2);

    // Branch a new playlist from the OLD commit -- no new commit object is
    // created, it just points at the same id (see module doc).
    let forked = store
        .create_playlist("old-fork", PlaylistSource::Commit(old_commit.id.clone()))
        .unwrap();
    assert_eq!(forked.head_short, short::short_hash(&old_commit.id));
    assert_eq!(forked.track_count, 1);

    let log = store.log(&forked.id).unwrap();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].id, old_commit.id);

    // Doesn't touch the worktree, which is still mid-edit on `main`.
    let wt = store.worktree().unwrap();
    assert_eq!(wt.checked_out.unwrap().id, main.id);
}

#[test]
fn insert_remove_move_with_anchors() {
    let (lib, store) = store();
    let ids = seed_library(
        &lib,
        &[
            ("A", "Artist", "Album", 100_000),
            ("B", "Artist", "Album", 100_000),
            ("C", "Artist", "Album", 100_000),
        ],
    );

    // Insert at the start (after_item_id = None).
    store.worktree_insert(None, vec![ids[1].clone()]).unwrap(); // [B]
    let b_id = item_id_of(&store.worktree().unwrap().items, "B");
    store.worktree_insert(None, vec![ids[0].clone()]).unwrap(); // [A, B]
    assert_eq!(titles(&store.worktree().unwrap().items), vec!["A", "B"]);

    // Insert after an anchor.
    store
        .worktree_insert(Some(b_id.clone()), vec![ids[2].clone()])
        .unwrap(); // [A, B, C]
    assert_eq!(
        titles(&store.worktree().unwrap().items),
        vec!["A", "B", "C"]
    );

    // Move C to the start.
    let c_id = item_id_of(&store.worktree().unwrap().items, "C");
    store.worktree_move(&c_id, None).unwrap();
    assert_eq!(
        titles(&store.worktree().unwrap().items),
        vec!["C", "A", "B"]
    );

    // Move A after B.
    let a_id = item_id_of(&store.worktree().unwrap().items, "A");
    store.worktree_move(&a_id, Some(b_id.clone())).unwrap();
    assert_eq!(
        titles(&store.worktree().unwrap().items),
        vec!["C", "B", "A"]
    );

    // Remove B.
    store.worktree_remove(&b_id).unwrap();
    assert_eq!(titles(&store.worktree().unwrap().items), vec!["C", "A"]);

    // Errors on unknown anchors/items.
    assert!(matches!(
        store.worktree_insert(Some("not-an-item".into()), vec![ids[0].clone()]),
        Err(PlaylistError::UnknownItem)
    ));
    assert!(matches!(
        store.worktree_move(&a_id, Some("not-an-item".into())),
        Err(PlaylistError::UnknownItem)
    ));
    assert!(matches!(
        store.worktree_remove("not-an-item"),
        Err(PlaylistError::UnknownItem)
    ));

    // Moving an item after itself is a documented no-op.
    store.worktree_move(&a_id, Some(a_id.clone())).unwrap();
    assert_eq!(titles(&store.worktree().unwrap().items), vec!["C", "A"]);

    // Inserting an unknown recording id is also a clear error.
    assert!(matches!(
        store.worktree_insert(None, vec!["not-a-recording".into()]),
        Err(PlaylistError::UnknownRecording)
    ));
}

#[test]
fn commit_while_detached_errors() {
    let (_lib, store) = store();
    // Initial state: no playlist has ever been created.
    assert!(matches!(
        store.commit(""),
        Err(PlaylistError::DetachedWorktree)
    ));
}

#[test]
fn commit_while_detached_after_checkout_commit_errors() {
    let (lib, store) = store();
    let ids = seed_library(&lib, &[("A", "Artist", "Album", 100_000)]);
    store.worktree_insert(None, vec![ids[0].clone()]).unwrap();
    let playlist = store
        .create_playlist("a", PlaylistSource::Worktree)
        .unwrap();
    let commit = store.log(&playlist.id).unwrap().into_iter().next().unwrap();

    store.checkout_commit(&commit.id).unwrap();
    assert!(store.worktree().unwrap().checked_out.is_none());
    assert!(matches!(
        store.commit(""),
        Err(PlaylistError::DetachedWorktree)
    ));
}

#[test]
fn commit_with_no_net_changes_errors_and_clears_pending_log() {
    let (_lib, store) = store();
    // An empty worktree attached to a freshly-created, equally-empty
    // playlist: nothing to commit even though we're attached.
    store
        .create_playlist("a", PlaylistSource::Worktree)
        .unwrap();
    assert!(!store.worktree().unwrap().dirty);
    assert!(matches!(store.commit(""), Err(PlaylistError::NoChanges)));
}

#[test]
fn insert_then_remove_the_same_item_nets_to_no_change() {
    let (lib, store) = store();
    let ids = seed_library(&lib, &[("A", "Artist", "Album", 100_000)]);
    let playlist = store
        .create_playlist("a", PlaylistSource::Worktree)
        .unwrap();

    store.worktree_insert(None, vec![ids[0].clone()]).unwrap();
    assert!(store.worktree().unwrap().dirty, "mid-flight, it is dirty");
    let item_id = item_id_of(&store.worktree().unwrap().items, "A");
    store.worktree_remove(&item_id).unwrap();

    assert!(
        !store.worktree().unwrap().dirty,
        "back to exactly the base commit's list"
    );
    assert!(matches!(store.commit(""), Err(PlaylistError::NoChanges)));
    // The playlist's head never moved.
    assert_eq!(store.log(&playlist.id).unwrap().len(), 1);
}

#[test]
fn moving_an_item_back_to_where_it_started_nets_to_no_change() {
    let (lib, store) = store();
    let ids = seed_library(
        &lib,
        &[
            ("A", "Artist", "Album", 100_000),
            ("B", "Artist", "Album", 100_000),
        ],
    );
    store.worktree_replace(ids).unwrap();
    let playlist = store
        .create_playlist("a", PlaylistSource::Worktree)
        .unwrap();

    let items = store.worktree().unwrap().items;
    let a_id = item_id_of(&items, "A");
    let b_id = item_id_of(&items, "B");

    store.worktree_move(&a_id, Some(b_id.clone())).unwrap(); // [B, A]
    assert_eq!(titles(&store.worktree().unwrap().items), vec!["B", "A"]);
    assert!(store.worktree().unwrap().dirty);

    store.worktree_move(&a_id, None).unwrap(); // back to [A, B]
    assert_eq!(titles(&store.worktree().unwrap().items), vec!["A", "B"]);
    assert!(
        !store.worktree().unwrap().dirty,
        "same order as the base commit again"
    );
    assert!(matches!(store.commit(""), Err(PlaylistError::NoChanges)));
    assert_eq!(store.log(&playlist.id).unwrap().len(), 1);
}

#[test]
fn replacing_with_the_same_list_nets_to_no_change() {
    let (lib, store) = store();
    let ids = seed_library(
        &lib,
        &[
            ("A", "Artist", "Album", 100_000),
            ("B", "Artist", "Album", 100_000),
        ],
    );
    store.worktree_replace(ids.clone()).unwrap();
    let playlist = store
        .create_playlist("a", PlaylistSource::Worktree)
        .unwrap();
    let item_ids_before: Vec<String> = store
        .worktree()
        .unwrap()
        .items
        .into_iter()
        .map(|item| item.item_id)
        .collect();

    store.worktree_replace(ids).unwrap();

    let wt = store.worktree().unwrap();
    assert!(
        !wt.dirty,
        "replacing with the same recordings changes nothing"
    );
    let item_ids_after: Vec<String> = wt.items.into_iter().map(|item| item.item_id).collect();
    assert_eq!(
        item_ids_before, item_ids_after,
        "existing items are reused by recording_id, not recreated"
    );
    assert!(matches!(store.commit(""), Err(PlaylistError::NoChanges)));
    assert_eq!(store.log(&playlist.id).unwrap().len(), 1);
}

#[test]
fn replaying_operations_reproduces_the_cache() {
    let (lib, store) = store();
    let ids = seed_library(
        &lib,
        &[
            ("A", "Artist", "Album", 100_000),
            ("B", "Artist", "Album", 100_000),
            ("C", "Artist", "Album", 100_000),
        ],
    );

    // Attach to a (freshly, empty) playlist first -- commit() requires a
    // checked-out playlist (see DetachedWorktree in the module doc).
    let playlist = store
        .create_playlist("p", PlaylistSource::Worktree)
        .unwrap();
    assert_eq!(store.log(&playlist.id).unwrap().len(), 1);

    store.worktree_insert(None, vec![ids[0].clone()]).unwrap();
    let a_id = item_id_of(&store.worktree().unwrap().items, "A");
    store
        .worktree_insert(Some(a_id.clone()), vec![ids[1].clone()])
        .unwrap();
    let b_id = item_id_of(&store.worktree().unwrap().items, "B");
    store
        .worktree_insert(Some(b_id.clone()), vec![ids[2].clone()])
        .unwrap();
    store.worktree_move(&a_id, None).unwrap();
    store.worktree_remove(&b_id).unwrap();
    let commit = store.commit("mixed ops").unwrap();
    // The raw pending-op log recorded 5 actions, but what actually gets
    // persisted is the net: B never existed as far as history is
    // concerned (inserted and removed in the same session), and A's
    // round-trip move leaves no trace -- just two inserts.
    assert_eq!(commit.added, 2);
    assert_eq!(commit.removed, 0);

    let conn = lib.shared_connection();
    let guard = conn.lock().unwrap();

    // Replay playlist_operation (the source of truth) in order...
    let replayed = replay_commit(&guard, &commit.id, Vec::new());

    // ...and compare against the materialized cache.
    let cached = load_commit_items(&guard, &commit.id).unwrap();
    assert_eq!(replayed, cached);
    // A ends up first (it was already first when moved to the start), B
    // was removed, C stays last.
    assert_eq!(titles(&replayed), vec!["A", "C"]);
}

#[test]
fn item_becomes_unavailable_after_its_recording_leaves_the_library() {
    let (lib, store) = store();
    let ids = seed_library(&lib, &[("Gone", "Artist", "Album", 100_000)]);

    store.worktree_replace(ids.clone()).unwrap();
    let playlist = store
        .create_playlist("p", PlaylistSource::Worktree)
        .unwrap();
    let commit = store.log(&playlist.id).unwrap().into_iter().next().unwrap();

    let wt = store.worktree().unwrap();
    assert!(wt.items[0].available);

    // Drop the only source, which cascades the location and then the
    // recording itself out of the library.
    let source_id = lib.sources().unwrap()[0].id.clone();
    lib.remove_source(&source_id).unwrap();
    assert!(lib.track(&ids[0]).unwrap().is_none());

    store.checkout_commit(&commit.id).unwrap();
    let wt = store.worktree().unwrap();
    assert_eq!(wt.items.len(), 1, "the item itself is never deleted");
    assert!(!wt.items[0].available);
    assert_eq!(wt.items[0].title, "Gone", "snapshot survives");
    assert_eq!(wt.items[0].recording_id, None);
}

#[test]
fn diff_between_unrelated_playlists_matches_by_recording_id_then_snapshot() {
    let (lib, store) = store();
    let ids = seed_library(
        &lib,
        &[
            ("Shared", "Artist", "Album", 100_000),
            ("OnlyMine", "Artist", "Album", 100_000),
            ("OnlyTheirs", "Artist", "Album", 100_000),
        ],
    );

    let conn = lib.shared_connection();
    {
        let guard = conn.lock().unwrap();
        insert_standalone_playlist(
            &guard,
            "p1",
            "c1",
            "mine",
            &[
                (
                    "item-shared-1",
                    Some(ids[0].as_str()),
                    "Shared",
                    "Artist",
                    "Album",
                ),
                (
                    "item-onlymine-1",
                    Some(ids[1].as_str()),
                    "OnlyMine",
                    "Artist",
                    "Album",
                ),
                // No recording_id: must fall back to normalized snapshot.
                (
                    "item-ghost-1",
                    None,
                    "Ghost Track",
                    "Ghost Artist",
                    "Ghost Album",
                ),
            ],
        );
        insert_standalone_playlist(
            &guard,
            "p2",
            "c2",
            "theirs",
            &[
                (
                    "item-onlytheirs-1",
                    Some(ids[2].as_str()),
                    "OnlyTheirs",
                    "Artist",
                    "Album",
                ),
                (
                    "item-shared-2",
                    Some(ids[0].as_str()),
                    "Shared",
                    "Artist",
                    "Album",
                ),
                // Different item_id/recording_id, same normalized text --
                // the article "THE" and accents should fold too.
                (
                    "item-ghost-2",
                    None,
                    "THE Ghost Track",
                    "Ghost Artist",
                    "Ghost Album",
                ),
            ],
        );
    }

    let diff = store
        .diff(
            PlaylistRef::Head("p1".to_string()),
            PlaylistRef::Head("p2".to_string()),
        )
        .unwrap();

    assert_eq!(
        diff.unchanged, 2,
        "Shared (by recording_id) and Ghost Track (by snapshot)"
    );
    let removed: Vec<&str> = diff
        .lines
        .iter()
        .filter(|l| l.kind == DiffLineKind::Removed)
        .map(|l| l.item.title.as_str())
        .collect();
    let added: Vec<&str> = diff
        .lines
        .iter()
        .filter(|l| l.kind == DiffLineKind::Added)
        .map(|l| l.item.title.as_str())
        .collect();
    assert_eq!(removed, vec!["OnlyMine"]);
    assert_eq!(added, vec!["OnlyTheirs"]);
}

/// Inserts a self-contained playlist + commit + cached items directly via
/// SQL, bypassing the normal API -- used to set up two playlists with no
/// shared ancestor, which the worktree-driven API (a single global worktree
/// with a single lineage) cannot produce on its own in 1.0, but which
/// `diff()` must still handle correctly once sync (1.5+) starts fetching
/// other accounts' playlists.
fn insert_standalone_playlist(
    conn: &Connection,
    playlist_id: &str,
    commit_id: &str,
    name: &str,
    items: &[(&str, Option<&str>, &str, &str, &str)],
) {
    conn.execute(
        "INSERT INTO playlist_commit (id, parent_commit_id, message, created_at, added, removed)
         VALUES (?1, NULL, 'init', 0, ?2, 0)",
        (commit_id, items.len() as i64),
    )
    .unwrap();
    for (position, (item_id, recording_id, title, artist, album)) in items.iter().enumerate() {
        conn.execute(
            "INSERT INTO playlist_commit_item
                (commit_id, position, item_id, recording_id, title, artist, album, duration_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL)",
            (
                commit_id,
                position as i64,
                item_id,
                recording_id,
                title,
                artist,
                album,
            ),
        )
        .unwrap();
    }
    conn.execute(
        "INSERT INTO playlist (id, name, head_commit_id, created_at, updated_at)
         VALUES (?1, ?2, ?3, 0, 0)",
        (playlist_id, name, commit_id),
    )
    .unwrap();
}

#[test]
fn rename_playlist_rejects_duplicate_names() {
    let (_lib, store) = store();
    // Both from a never-committed, empty worktree: each mints its own
    // empty root commit (see create_playlist's module doc).
    let a = store
        .create_playlist("a", PlaylistSource::Worktree)
        .unwrap();
    let b = store
        .create_playlist("b", PlaylistSource::Worktree)
        .unwrap();

    assert!(matches!(
        store.rename_playlist(&b.id, "a"),
        Err(PlaylistError::DuplicateName)
    ));
    // Renaming to its own current name is not a conflict.
    store.rename_playlist(&a.id, "a").unwrap();
    store.rename_playlist(&b.id, "b-renamed").unwrap();
    let names: Vec<String> = store
        .playlists()
        .unwrap()
        .into_iter()
        .map(|p| p.name)
        .collect();
    assert_eq!(names, vec!["a", "b-renamed"]);
}

#[test]
fn delete_playlist_detaches_it_from_the_worktree() {
    let (lib, store) = store();
    let ids = seed_library(&lib, &[("A", "Artist", "Album", 100_000)]);
    store.worktree_replace(ids).unwrap();
    let playlist = store
        .create_playlist("a", PlaylistSource::Worktree)
        .unwrap();

    store.delete_playlist(&playlist.id).unwrap();
    assert!(store.worktree().unwrap().checked_out.is_none());
    assert!(matches!(
        store.delete_playlist(&playlist.id),
        Err(PlaylistError::UnknownPlaylist)
    ));
}

/// A library of four invented tracks and a clean, checked-out playlist
/// ("estrada") holding the first three. Returns every recording id.
fn store_with_checked_out_playlist() -> (Library, SqlitePlaylistStore, PlaylistRow, Vec<String>) {
    let (lib, store) = store();
    let ids = seed_library(
        &lib,
        &[
            ("Farol", "Banda Inventada", "Maré", 100_000),
            ("Neblina", "Banda Inventada", "Maré", 110_000),
            ("Cais", "Banda Inventada", "Maré", 120_000),
            ("Vento", "Banda Inventada", "Maré", 130_000),
        ],
    );
    store.worktree_replace(ids[..3].to_vec()).unwrap();
    let playlist = store
        .create_playlist("estrada", PlaylistSource::Worktree)
        .unwrap();
    (lib, store, playlist, ids)
}

/// Inserts "Vento", removes "Neblina" and moves "Cais" to the start:
/// Cais, Farol, Vento.
fn edit_worktree(store: &SqlitePlaylistStore, ids: &[String]) {
    let items = store.worktree().unwrap().items;
    let cais = item_id_of(&items, "Cais");
    store
        .worktree_insert(Some(cais.clone()), vec![ids[3].clone()])
        .unwrap();
    store
        .worktree_remove(&item_id_of(&items, "Neblina"))
        .unwrap();
    store.worktree_move(&cais, None).unwrap();
}

fn base_commit_id(lib: &Library) -> Option<String> {
    let conn = lib.shared_connection();
    let guard = conn.lock().unwrap();
    base_state(&guard).unwrap().0
}

/// [`db_snapshot`] without the `worktree` row, the only one `detach` writes.
fn db_snapshot_but_worktree_row(lib: &Library) -> Vec<String> {
    db_snapshot(lib)
        .into_iter()
        .filter(|row| !row.starts_with("worktree: "))
        .collect()
}

#[test]
fn detach_from_a_clean_playlist_keeps_items_and_base() {
    let (lib, store, playlist, _) = store_with_checked_out_playlist();
    let before = store.worktree().unwrap();
    assert_eq!(before.checked_out, Some(playlist));
    let base = base_commit_id(&lib);
    assert!(base.is_some());

    store.detach().unwrap();

    let expected = Worktree {
        checked_out: None,
        ..before
    };
    assert!(!expected.dirty);
    assert_eq!(store.worktree().unwrap(), expected);
    assert_eq!(base_commit_id(&lib), base);
}

#[test]
fn detach_from_a_dirty_playlist_keeps_uncommitted_changes_and_the_playlist() {
    let (lib, store, playlist, ids) = store_with_checked_out_playlist();
    edit_worktree(&store, &ids);
    let before = store.worktree().unwrap();
    assert!(before.dirty);
    let base = base_commit_id(&lib);
    let log = store.log(&playlist.id).unwrap();
    let activity = store.playlist_activity(TimeRange::ALL).unwrap();
    let rows = db_snapshot_but_worktree_row(&lib);

    store.detach().unwrap();

    let after = store.worktree().unwrap();
    assert_eq!(titles(&after.items), vec!["Cais", "Farol", "Vento"]);
    assert_eq!(
        after,
        Worktree {
            checked_out: None,
            ..before
        }
    );
    assert_eq!(base_commit_id(&lib), base);
    // Head, updated_at, commits and pending ops: not one other row changed.
    assert_eq!(db_snapshot_but_worktree_row(&lib), rows);
    assert_eq!(store.playlists().unwrap(), vec![playlist.clone()]);
    assert_eq!(store.log(&playlist.id).unwrap(), log);
    assert_eq!(store.playlist_activity(TimeRange::ALL).unwrap(), activity);
}

#[test]
fn detach_when_already_detached_changes_nothing() {
    // Never had a playlist.
    let (lib, fresh) = store();
    let before = db_snapshot(&lib);
    fresh.detach().unwrap();
    assert_eq!(db_snapshot(&lib), before);

    // Detached by checkout_commit, then by detach itself.
    let (lib, store, playlist, _) = store_with_checked_out_playlist();
    let head = store.log(&playlist.id).unwrap()[0].id.clone();
    store.checkout_commit(&head).unwrap();
    let before = db_snapshot(&lib);
    store.detach().unwrap();
    store.detach().unwrap();
    assert_eq!(db_snapshot(&lib), before);
}

#[test]
fn commit_after_detach_errors_without_losing_the_queue() {
    let (lib, store, _, ids) = store_with_checked_out_playlist();
    edit_worktree(&store, &ids);
    store.detach().unwrap();

    let before = db_snapshot(&lib);
    assert!(matches!(
        store.commit(""),
        Err(PlaylistError::DetachedWorktree)
    ));
    assert_eq!(db_snapshot(&lib), before);
}

#[test]
fn create_playlist_after_a_dirty_detach_branches_from_the_old_base() {
    let (lib, store, old, ids) = store_with_checked_out_playlist();
    edit_worktree(&store, &ids);
    store.detach().unwrap();

    let new = store
        .create_playlist("serra", PlaylistSource::Worktree)
        .unwrap();

    let old_log = store.log(&old.id).unwrap();
    let new_log = store.log(&new.id).unwrap();
    assert_eq!(old_log.len(), 1);
    assert_eq!(new_log.len(), 2);
    assert_eq!(new_log[1], old_log[0]);
    assert_eq!((new_log[0].added, new_log[0].removed), (1, 1));
    assert_eq!(base_commit_id(&lib).as_ref(), Some(&new_log[0].id));
    let wt = store.worktree().unwrap();
    assert!(!wt.dirty);
    assert_eq!(wt.checked_out, Some(new));
    assert!(store.playlists().unwrap().contains(&old));
}

#[test]
fn create_playlist_after_a_clean_detach_reuses_the_base_commit() {
    let (_lib, store, old, _) = store_with_checked_out_playlist();
    store.detach().unwrap();

    let new = store
        .create_playlist("serra", PlaylistSource::Worktree)
        .unwrap();
    assert_eq!(store.log(&new.id).unwrap(), store.log(&old.id).unwrap());
}

#[test]
fn checkout_after_a_dirty_detach_still_needs_force() {
    let (lib, store, playlist, ids) = store_with_checked_out_playlist();
    edit_worktree(&store, &ids);
    store.detach().unwrap();

    let before = db_snapshot(&lib);
    assert!(matches!(
        store.checkout(&playlist.id, false),
        Err(PlaylistError::DirtyWorktree)
    ));
    assert_eq!(db_snapshot(&lib), before);

    store.checkout(&playlist.id, true).unwrap();
    let wt = store.worktree().unwrap();
    assert_eq!(wt.checked_out, Some(playlist));
    assert!(!wt.dirty);
    assert_eq!(titles(&wt.items), vec!["Farol", "Neblina", "Cais"]);
}

#[test]
fn append_to_the_detached_playlist_leaves_the_queue_alone() {
    let (lib, store, playlist, ids) = store_with_checked_out_playlist();
    store.detach().unwrap();
    let queue = store.worktree().unwrap();
    let base = base_commit_id(&lib);

    let commit = store
        .append_to_playlist(&playlist.id, vec![ids[3].clone()])
        .unwrap();

    assert_eq!(store.log(&playlist.id).unwrap()[0], commit);
    assert_eq!(store.worktree().unwrap(), queue);
    assert_eq!(base_commit_id(&lib), base);
}

/// What the app does when a library track is tapped.
#[test]
fn replacing_the_queue_after_detach_leaves_the_playlist_intact() {
    let (_lib, store, playlist, ids) = store_with_checked_out_playlist();
    let log = store.log(&playlist.id).unwrap();

    store.detach().unwrap();
    store.worktree_replace(vec![ids[3].clone()]).unwrap();

    let wt = store.worktree().unwrap();
    assert!(wt.checked_out.is_none());
    assert_eq!(titles(&wt.items), vec!["Vento"]);
    assert_eq!(store.playlists().unwrap(), vec![playlist.clone()]);
    assert_eq!(store.log(&playlist.id).unwrap(), log);
}

#[test]
fn detach_leaves_the_worktree_as_deleting_the_playlist_would() {
    let (lib, store, playlist, ids) = store_with_checked_out_playlist();
    edit_worktree(&store, &ids);
    let worktree_rows = || -> Vec<String> {
        db_snapshot(&lib)
            .into_iter()
            .filter(|row| row.starts_with("worktree"))
            .collect()
    };

    store.detach().unwrap();
    let detached = worktree_rows();

    // Re-attach by hand, keeping the edits, to compare the same queue.
    lib.shared_connection()
        .lock()
        .unwrap()
        .execute(
            "UPDATE worktree SET checked_out_playlist_id = ?1 WHERE id = 1",
            [&playlist.id],
        )
        .unwrap();
    assert_ne!(worktree_rows(), detached);
    store.delete_playlist(&playlist.id).unwrap();
    assert_eq!(worktree_rows(), detached);
}

#[test]
fn migration_0002_applies_cleanly_over_an_0001_database_with_existing_data() {
    let db_path = std::env::temp_dir().join(format!(
        "ishell-playlist-migration-{}.sqlite3",
        ulid::new_ulid()
    ));
    let path = db_path.to_str().unwrap().to_string();

    {
        // Simulate a device that already ran 0001_init.sql before
        // 0002_playlists.sql existed, with real data in it.
        let conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        conn.execute_batch(include_str!("../library/migrations/0001_init.sql"))
            .unwrap();
        conn.pragma_update(None, "user_version", 1i64).unwrap();
        conn.execute(
            "INSERT INTO recording
                (id, title, title_sort, effective_artist, effective_artist_sort, added_at, updated_at)
             VALUES ('rec-1', 'Legacy Track', 'legacy track', 'Legacy Artist', 'legacy artist', 0, 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO source (id, kind, root, added_at, scan_seq)
             VALUES ('src-1', 'file', 'legacy-root', 0, 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO location (recording_id, source_id, uri, size, mtime, last_seen_scan)
             VALUES ('rec-1', 'src-1', 'file:///legacy.mp3', 123, 0, 1)",
            [],
        )
        .unwrap();
    }

    // Opening via Library applies only the new migration (0002), since
    // user_version is already 1.
    let lib = Library::open(&path).unwrap();
    let tracks = lib.tracks("Legacy Artist", None).unwrap();
    assert_eq!(tracks.len(), 1, "pre-existing data survived the migration");
    assert_eq!(tracks[0].title, "Legacy Track");

    // The new schema is immediately usable against that pre-existing data.
    let playlist_store = SqlitePlaylistStore::new(lib.shared_connection());
    playlist_store
        .worktree_insert(None, vec!["rec-1".to_string()])
        .unwrap();
    let wt = playlist_store.worktree().unwrap();
    assert_eq!(wt.items.len(), 1);
    assert_eq!(wt.items[0].title, "Legacy Track");

    let _ = std::fs::remove_file(&db_path);
    let _ = std::fs::remove_file(db_path.with_extension("sqlite3-wal"));
    let _ = std::fs::remove_file(db_path.with_extension("sqlite3-shm"));
}

const FIVE_SONGS: &[(&str, &str, &str, i64)] = &[
    ("A", "Artist", "Album", 100_000),
    ("B", "Artist", "Album", 100_000),
    ("C", "Artist", "Album", 100_000),
    ("D", "Artist", "Album", 100_000),
    ("E", "Artist", "Album", 100_000),
];

/// A worktree checked out on playlist `p` = [A, B] (clean), plus playlist
/// `q` pointing at the same head but **not** checked out -- the usual
/// "append to some other playlist while listening to this one" setup.
fn checked_out_p_and_inactive_q() -> (
    Library,
    SqlitePlaylistStore,
    Vec<String>,
    PlaylistRow,
    PlaylistRow,
) {
    let (lib, store) = store();
    let ids = seed_library(&lib, FIVE_SONGS);
    store
        .worktree_replace(vec![ids[0].clone(), ids[1].clone()])
        .unwrap();
    let p = store
        .create_playlist("p", PlaylistSource::Worktree)
        .unwrap();
    let p_head = store.log(&p.id).unwrap()[0].id.clone();
    let q = store
        .create_playlist("q", PlaylistSource::Commit(p_head))
        .unwrap();
    (lib, store, ids, p, q)
}

fn head_items(lib: &Library, store: &SqlitePlaylistStore, playlist_id: &str) -> Vec<ItemRow> {
    let head = store.log(playlist_id).unwrap()[0].id.clone();
    let conn = lib.shared_connection();
    let guard = conn.lock().unwrap();
    load_commit_items(&guard, &head).unwrap()
}

#[test]
fn create_empty_playlist_has_no_items_and_leaves_worktree_alone() {
    let (lib, store) = store();
    let ids = seed_library(&lib, FIVE_SONGS);
    // A dirty, detached worktree: exactly the state create_playlist(from:
    // Worktree) would consume -- Empty must not.
    store
        .worktree_replace(vec![ids[0].clone(), ids[1].clone()])
        .unwrap();
    let worktree_before = store.worktree().unwrap();
    assert!(worktree_before.dirty);
    let snapshot_before: Vec<String> = db_snapshot(&lib)
        .into_iter()
        .filter(|row| row.starts_with("worktree"))
        .collect();

    let empty = store
        .create_playlist("empty", PlaylistSource::Empty)
        .unwrap();
    assert_eq!(empty.name, "empty");
    assert_eq!(empty.track_count, 0);

    assert_eq!(store.worktree().unwrap(), worktree_before);
    let snapshot_after: Vec<String> = db_snapshot(&lib)
        .into_iter()
        .filter(|row| row.starts_with("worktree"))
        .collect();
    assert_eq!(snapshot_after, snapshot_before);

    let playlists = store.playlists().unwrap();
    assert_eq!(playlists, vec![empty.clone()]);
    assert!(head_items(&lib, &store, &empty.id).is_empty());

    // Its head is a fresh empty root commit: no parent, no operations.
    let log = store.log(&empty.id).unwrap();
    assert_eq!(log.len(), 1);
    assert_eq!((log[0].added, log[0].removed), (0, 0));
    assert_eq!(log[0].short, empty.head_short);
    let conn = lib.shared_connection();
    let guard = conn.lock().unwrap();
    assert!(commit_ops(&guard, &log[0].id).is_empty());
}

#[test]
fn each_empty_playlist_gets_its_own_root_commit() {
    let (_lib, store) = store();
    let a = store.create_playlist("a", PlaylistSource::Empty).unwrap();
    let b = store.create_playlist("b", PlaylistSource::Empty).unwrap();
    assert_ne!(
        store.log(&a.id).unwrap()[0].id,
        store.log(&b.id).unwrap()[0].id
    );
}

#[test]
fn create_playlist_with_a_duplicate_name_errors_without_side_effects() {
    let (lib, store) = store();
    let ids = seed_library(&lib, FIVE_SONGS);
    store.create_playlist("a", PlaylistSource::Empty).unwrap();
    // Dirty worktree, so a Worktree-sourced create would otherwise commit
    // and attach.
    store.worktree_replace(vec![ids[0].clone()]).unwrap();
    let before = db_snapshot(&lib);

    for source in [PlaylistSource::Empty, PlaylistSource::Worktree] {
        assert!(matches!(
            store.create_playlist("a", source),
            Err(PlaylistError::DuplicateName)
        ));
        assert_eq!(db_snapshot(&lib), before);
    }
}

#[test]
fn append_to_inactive_playlist_advances_its_head_only() {
    let (lib, store, ids, p, q) = checked_out_p_and_inactive_q();
    let worktree_before = store.worktree().unwrap();
    let q_log_before = store.log(&q.id).unwrap();
    let parent_items = head_items(&lib, &store, &q.id);
    let b_item_id = item_id_of(&parent_items, "B");

    // Deliberately not in library order: the given order must be kept.
    let commit = store
        .append_to_playlist(&q.id, vec![ids[4].clone(), ids[2].clone()])
        .unwrap();
    assert_eq!((commit.added, commit.removed), (2, 0));
    assert_eq!(commit.message, "+2 -0");

    // Head advanced by exactly one commit, parented on the old head.
    let q_log = store.log(&q.id).unwrap();
    assert_eq!(q_log.len(), q_log_before.len() + 1);
    assert_eq!(q_log[0], commit);
    assert_eq!(q_log[1..], q_log_before[..]);

    let items = head_items(&lib, &store, &q.id);
    assert_eq!(titles(&items), vec!["A", "B", "E", "C"]);
    let q_row = store
        .playlists()
        .unwrap()
        .into_iter()
        .find(|row| row.id == q.id)
        .unwrap();
    assert_eq!(q_row.track_count, 4);
    assert_eq!(q_row.head_short, commit.short);

    // Net ops: two inserts chained off the previous last item.
    {
        let conn = lib.shared_connection();
        let guard = conn.lock().unwrap();
        let ops = commit_ops(&guard, &commit.id);
        assert_eq!(ops.len(), 2);
        assert!(ops.iter().all(|op| op.kind == OpKind::Insert));
        assert_eq!(ops[0].after_item_id.as_deref(), Some(b_item_id.as_str()));
        assert_eq!(ops[0].recording_id.as_deref(), Some(ids[4].as_str()));
        assert_eq!(
            ops[1].after_item_id.as_deref(),
            Some(ops[0].item_id.as_str())
        );
        assert_eq!(ops[1].recording_id.as_deref(), Some(ids[2].as_str()));
        assert_eq!(replay_commit(&guard, &commit.id, parent_items), items);
    }

    // Worktree and the checked-out playlist (which shared q's old head)
    // are untouched.
    assert_eq!(store.worktree().unwrap(), worktree_before);
    assert_eq!(titles(&head_items(&lib, &store, &p.id)), vec!["A", "B"]);
}

#[test]
fn append_to_an_empty_playlist_anchors_at_the_start() {
    let (lib, store) = store();
    let ids = seed_library(&lib, FIVE_SONGS);
    let empty = store
        .create_playlist("empty", PlaylistSource::Empty)
        .unwrap();
    let worktree_before = store.worktree().unwrap();

    let commit = store
        .append_to_playlist(&empty.id, vec![ids[1].clone(), ids[0].clone()])
        .unwrap();

    let items = head_items(&lib, &store, &empty.id);
    assert_eq!(titles(&items), vec!["B", "A"]);
    assert_eq!(store.log(&empty.id).unwrap().len(), 2);
    let conn = lib.shared_connection();
    let guard = conn.lock().unwrap();
    let ops = commit_ops(&guard, &commit.id);
    assert_eq!(ops[0].after_item_id, None);
    assert_eq!(replay_commit(&guard, &commit.id, Vec::new()), items);
    drop(guard);
    assert_eq!(store.worktree().unwrap(), worktree_before);
}

#[test]
fn append_to_the_checked_out_playlist_errors_without_side_effects() {
    let (lib, store, ids, p, _q) = checked_out_p_and_inactive_q();
    let before = db_snapshot(&lib);
    assert!(matches!(
        store.append_to_playlist(&p.id, vec![ids[2].clone()]),
        Err(PlaylistError::PlaylistCheckedOut)
    ));
    assert_eq!(db_snapshot(&lib), before);
}

#[test]
fn append_with_an_unknown_recording_rolls_everything_back() {
    let (lib, store, ids, _p, q) = checked_out_p_and_inactive_q();
    let before = db_snapshot(&lib);
    // The valid first id gets as far as being snapshotted before the
    // unknown one fails -- nothing of it may survive.
    assert!(matches!(
        store.append_to_playlist(&q.id, vec![ids[2].clone(), "no-such-recording".to_string()]),
        Err(PlaylistError::UnknownRecording)
    ));
    assert_eq!(db_snapshot(&lib), before);
}

#[test]
fn append_with_no_recordings_or_unknown_playlist_errors_without_side_effects() {
    let (lib, store, ids, _p, q) = checked_out_p_and_inactive_q();
    let before = db_snapshot(&lib);
    assert!(matches!(
        store.append_to_playlist(&q.id, Vec::new()),
        Err(PlaylistError::NoChanges)
    ));
    assert!(matches!(
        store.append_to_playlist("no-such-playlist", vec![ids[0].clone()]),
        Err(PlaylistError::UnknownPlaylist)
    ));
    assert_eq!(db_snapshot(&lib), before);
}

#[test]
fn checkout_after_append_shows_the_new_items() {
    let (_lib, store, ids, _p, q) = checked_out_p_and_inactive_q();
    store
        .append_to_playlist(&q.id, vec![ids[3].clone()])
        .unwrap();

    store.checkout(&q.id, false).unwrap();
    let worktree = store.worktree().unwrap();
    assert_eq!(titles(&worktree.items), vec!["A", "B", "D"]);
    assert!(!worktree.dirty);
    assert_eq!(worktree.checked_out.unwrap().id, q.id);

    // And it's now the checked-out one: further appends must go through
    // the worktree.
    assert!(matches!(
        store.append_to_playlist(&q.id, vec![ids[4].clone()]),
        Err(PlaylistError::PlaylistCheckedOut)
    ));
}

// --- playlist_activity ------------------------------------------------------

const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;
/// 2026-03-11T00:00:00Z.
const MAR_11: i64 = 1_773_187_200_000;

fn range(from_ms: i64, to_ms: i64) -> TimeRange {
    TimeRange { from_ms, to_ms }
}

fn activity(
    commits: u32,
    merges: u32,
    branches: u32,
    added: u32,
    removed: u32,
) -> PlaylistActivity {
    PlaylistActivity {
        commits,
        merges,
        branches,
        added,
        removed,
    }
}

/// The store stamps everything with the real clock; these move a commit /
/// a playlist's creation to a known instant.
fn date_commit(lib: &Library, commit_id: &str, at: i64) {
    let conn = lib.shared_connection();
    let changed = conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE playlist_commit SET created_at = ?1 WHERE id = ?2",
            (at, commit_id),
        )
        .unwrap();
    assert_eq!(changed, 1);
}

fn date_creation(lib: &Library, playlist_id: &str, at: i64) {
    let conn = lib.shared_connection();
    let changed = conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE playlist_creation SET created_at = ?1 WHERE playlist_id = ?2",
            (at, playlist_id),
        )
        .unwrap();
    assert_eq!(changed, 1);
}

#[test]
fn activity_is_all_zeros_without_playlists_and_rejects_a_backwards_range() {
    let (_lib, store) = store();
    let zeros = activity(0, 0, 0, 0, 0);
    assert_eq!(store.playlist_activity(TimeRange::ALL).unwrap(), zeros);
    assert_eq!(store.playlist_activity(range(5, 5)).unwrap(), zeros);
    assert!(matches!(
        store.playlist_activity(range(6, 5)),
        Err(PlaylistError::InvalidRange)
    ));
}

#[test]
fn activity_sums_only_the_commits_inside_the_half_open_range() {
    let (lib, store) = store();
    let ids = seed_library(&lib, FIVE_SONGS);

    store.worktree_replace(ids[..3].to_vec()).unwrap();
    let p = store
        .create_playlist("p", PlaylistSource::Worktree)
        .unwrap();
    let first = store.log(&p.id).unwrap()[0].id.clone(); // +3 -0

    // +1 -2, plus a move that must count as neither.
    let items = store.worktree().unwrap().items;
    store.worktree_remove(&items[0].item_id).unwrap();
    store.worktree_remove(&items[1].item_id).unwrap();
    store.worktree_insert(None, vec![ids[3].clone()]).unwrap();
    store.worktree_move(&items[2].item_id, None).unwrap();
    let second = store.commit("swap").unwrap();
    assert_eq!((second.added, second.removed), (1, 2));

    store
        .worktree_insert(None, vec![ids[4].clone(), ids[0].clone()])
        .unwrap();
    let third = store.commit("more").unwrap(); // +2 -0

    date_creation(&lib, &p.id, MAR_11 - DAY);
    date_commit(&lib, &first, MAR_11 - 1);
    date_commit(&lib, &second.id, MAR_11);
    date_commit(&lib, &third.id, MAR_11 + DAY);

    let day = store.playlist_activity(range(MAR_11, MAR_11 + DAY));
    assert_eq!(day.unwrap(), activity(1, 0, 0, 1, 2));
    let two_days = store.playlist_activity(range(MAR_11, MAR_11 + DAY + 1));
    assert_eq!(two_days.unwrap(), activity(2, 0, 0, 3, 2));
    let all = store.playlist_activity(TimeRange::ALL);
    assert_eq!(all.unwrap(), activity(3, 0, 1, 6, 2));
}

#[test]
fn activity_counts_a_merge_once_as_a_commit_and_as_a_merge() {
    let (lib, store, ids, p, q) = checked_out_p_and_inactive_q();
    let on_q = store
        .append_to_playlist(&q.id, vec![ids[2].clone()])
        .unwrap();
    store.worktree_insert(None, vec![ids[2].clone()]).unwrap();
    let merge = store.commit("merge q").unwrap();
    assert_eq!(store.log(&p.id).unwrap()[0].id, merge.id);
    assert_eq!(
        store.playlist_activity(TimeRange::ALL).unwrap(),
        activity(3, 0, 2, 4, 0)
    );

    // No operation makes merges yet: write the second parent the way one
    // will have to.
    lib.shared_connection()
        .lock()
        .unwrap()
        .execute(
            "UPDATE playlist_commit SET merge_parent_commit_id = ?1 WHERE id = ?2",
            (&on_q.id, &merge.id),
        )
        .unwrap();
    assert_eq!(
        store.playlist_activity(TimeRange::ALL).unwrap(),
        activity(3, 1, 2, 4, 0)
    );

    date_commit(&lib, &merge.id, MAR_11);
    let day = store.playlist_activity(range(MAR_11, MAR_11 + DAY));
    assert_eq!(day.unwrap(), activity(1, 1, 0, 1, 0));
    let before = store.playlist_activity(range(MAR_11 - DAY, MAR_11));
    assert_eq!(before.unwrap(), activity(0, 0, 0, 0, 0));
}

#[test]
fn activity_counts_created_playlists_even_after_they_are_deleted() {
    let (lib, store, ids, _p, q) = checked_out_p_and_inactive_q();
    // q shares p's commit: two branches, one commit, its +2 counted once.
    assert_eq!(
        store.playlist_activity(TimeRange::ALL).unwrap(),
        activity(1, 0, 2, 2, 0)
    );

    let empty = store
        .create_playlist("empty", PlaylistSource::Empty)
        .unwrap();
    store
        .append_to_playlist(&empty.id, vec![ids[0].clone()])
        .unwrap();
    let before = store.playlist_activity(TimeRange::ALL).unwrap();
    assert_eq!(before, activity(3, 0, 3, 3, 0));

    store.rename_playlist(&q.id, "renamed").unwrap();
    store.delete_playlist(&empty.id).unwrap();
    assert_eq!(store.playlist_activity(TimeRange::ALL).unwrap(), before);

    date_creation(&lib, &empty.id, MAR_11);
    let day = store.playlist_activity(range(MAR_11, MAR_11 + DAY));
    assert_eq!(day.unwrap(), activity(0, 0, 1, 0, 0));
}

#[test]
fn activity_at_2330_in_utc_minus_3_lands_on_its_local_day() {
    let (lib, store) = store();
    let ids = seed_library(&lib, FIVE_SONGS);
    store.worktree_replace(ids[..2].to_vec()).unwrap();
    let late = store
        .create_playlist("late", PlaylistSource::Worktree)
        .unwrap();
    let commit = store.log(&late.id).unwrap()[0].id.clone();
    // 23:30 on March 10th in UTC-3 is already 02:30 on the 11th in UTC.
    let at = MAR_11 + 2 * HOUR + HOUR / 2;
    date_commit(&lib, &commit, at);
    date_creation(&lib, &late.id, at);

    // Local midnights in UTC-3 are 03:00 UTC.
    let local_11 = MAR_11 + 3 * HOUR;
    let on_10 = store.playlist_activity(range(local_11 - DAY, local_11));
    assert_eq!(on_10.unwrap(), activity(1, 0, 1, 2, 0));
    let on_11 = store.playlist_activity(range(local_11, local_11 + DAY));
    assert_eq!(on_11.unwrap(), activity(0, 0, 0, 0, 0));
}

#[test]
fn migration_0004_applies_cleanly_over_an_0003_database_with_existing_data() {
    let db_path = std::env::temp_dir().join(format!(
        "ishell-activity-migration-{}.sqlite3",
        ulid::new_ulid()
    ));
    let path = db_path.to_str().unwrap().to_string();

    {
        let conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        for sql in [
            include_str!("../library/migrations/0001_init.sql"),
            include_str!("../library/migrations/0002_playlists.sql"),
            include_str!("../library/migrations/0003_listening_history.sql"),
        ] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 3i64).unwrap();
        conn.execute_batch(
            "INSERT INTO playlist_commit VALUES ('c1', NULL, 'one', 1000, 4, 0);
             INSERT INTO playlist_commit VALUES ('c2', 'c1', 'two', 2000, 1, 3);
             INSERT INTO playlist VALUES ('p1', 'old mix', 'c2', 1000, 2000);",
        )
        .unwrap();
    }

    let lib = Library::open(&path).unwrap();
    let store = SqlitePlaylistStore::new(lib.shared_connection());
    // The old commits and the surviving playlist keep their real dates;
    // none of them is a merge.
    assert_eq!(
        store.playlist_activity(range(0, 3000)).unwrap(),
        activity(2, 0, 1, 5, 3)
    );
    assert_eq!(
        store.playlist_activity(range(2000, 3000)).unwrap(),
        activity(1, 0, 0, 1, 3)
    );
    // And the migrated database keeps recording.
    store.create_playlist("new", PlaylistSource::Empty).unwrap();
    store.delete_playlist("p1").unwrap();
    assert_eq!(
        store.playlist_activity(TimeRange::ALL).unwrap(),
        activity(3, 0, 2, 5, 3)
    );

    drop(store);
    drop(lib);
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", db_path.display()));
    }
}
