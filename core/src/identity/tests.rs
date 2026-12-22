// SPDX-License-Identifier: GPL-3.0-or-later

use crate::history::{EndReason, ListeningHistory, PlayRecord, TimeRange};
use crate::library::{
    FileDetails, Library, LibraryError, RelinkReason, ScanSummary, ScannedTrack, SourceDescriptor,
    SourceKind,
};
use crate::playlist::{ItemRow, PlaylistSource, PlaylistStore, SqlitePlaylistStore};

/// A library, with the queue and the history that refer to it.
struct Bench {
    lib: Library,
    store: SqlitePlaylistStore,
    history: ListeningHistory,
}

impl Bench {
    fn new() -> Self {
        let lib = Library::open(":memory:").unwrap();
        let store = SqlitePlaylistStore::new(lib.shared_connection());
        let history = ListeningHistory::new(lib.shared_connection());
        Self {
            lib,
            store,
            history,
        }
    }

    /// What is in the folder now, whatever was there before.
    fn scan(&self, files: &[ScannedTrack]) -> ScanSummary {
        self.scan_source(SourceKind::File, "/music", files)
    }

    fn scan_source(&self, kind: SourceKind, root: &str, files: &[ScannedTrack]) -> ScanSummary {
        let root = root.to_string();
        let scan = self
            .lib
            .begin_scan(SourceDescriptor { kind, root })
            .unwrap();
        self.lib.upsert_batch(&scan, files.to_vec()).unwrap();
        self.lib.finish_scan(scan).unwrap()
    }

    /// The recording at `uri`.
    fn at(&self, uri: &str) -> String {
        let conn = self.lib.shared_connection();
        let conn = conn.lock().unwrap();
        conn.query_row(
            "SELECT recording_id FROM location WHERE uri = ?1",
            [uri],
            |row| row.get(0),
        )
        .unwrap()
    }

    /// Puts what is at `uris` in the queue, and in a playlist.
    fn queue(&self, uris: &[&str]) {
        let ids = uris.iter().map(|uri| self.at(uri)).collect();
        self.store.worktree_replace(ids).unwrap();
        self.store
            .create_playlist("estrada", PlaylistSource::Worktree)
            .unwrap();
    }

    fn play(&self, uri: &str) {
        self.history
            .record_play(PlayRecord {
                recording_id: self.at(uri),
                started_at: 0,
                ended_at: 200_000,
                played_ms: 200_000,
                track_ms: 200_000,
                end_reason: EndReason::Completed,
                context_playlist_id: None,
            })
            .unwrap();
    }

    fn items(&self) -> Vec<ItemRow> {
        self.store.worktree().unwrap().items
    }

    fn count(&self, sql: &str) -> i64 {
        let conn = self.lib.shared_connection();
        let conn = conn.lock().unwrap();
        conn.query_row(sql, [], |row| row.get(0)).unwrap()
    }

    /// What every row that refers to a track has to keep, after anything.
    fn check(&self) {
        for (table, only) in [
            ("worktree_item", "1"),
            ("playlist_commit_item", "1"),
            ("playlist_operation", "kind = 'insert'"),
            ("worktree_pending_op", "kind = 'insert'"),
            ("play", "1"),
        ] {
            let wrong = self.count(&format!(
                "SELECT COUNT(*) FROM {table} t LEFT JOIN track_identity i ON i.id = t.identity_id
                 WHERE ({only}) != (i.id IS NOT NULL) OR i.recording_id IS NOT t.recording_id"
            ));
            assert_eq!(wrong, 0, "{table}");
        }
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            self.check();
        }
    }
}

/// "Farol", by Lia Prado, in "Mar Aberto".
fn farol(uri: &str) -> ScannedTrack {
    ScannedTrack {
        uri: uri.to_string(),
        title: "Farol".to_string(),
        artist: Some("Lia Prado".to_string()),
        album: Some("Mar Aberto".to_string()),
        track_no: Some(3),
        disc_no: Some(1),
        duration_ms: Some(200_000),
        size: Some(9_000),
        mtime: Some(1),
        ..ScannedTrack::default()
    }
}

// --- what is kept ------------------------------------------------------------------

#[test]
fn items_and_plays_of_a_track_share_one_identity() {
    let bench = Bench::new();
    bench.scan(&[farol("/music/a.flac")]);
    bench.queue(&["/music/a.flac", "/music/a.flac"]);
    bench.play("/music/a.flac");
    let items = bench.items();
    assert!(items[0].identity_id.is_some());
    assert_eq!(items[0].identity_id, items[1].identity_id);
    assert_eq!(bench.count("SELECT COUNT(*) FROM track_identity"), 1);
}

#[test]
fn an_identity_leaves_with_the_last_that_was_known() {
    let bench = Bench::new();
    bench.scan(&[farol("/music/a.flac")]);
    bench.queue(&["/music/a.flac"]);
    let mut edited = farol("/music/a.flac");
    edited.title = "Farol (Ao Vivo)".to_string();
    edited.album_artist = Some("Vários".to_string());
    edited.mtime = Some(2);
    bench.scan(&[edited]);
    bench.scan(&[]);

    let kept = "SELECT COUNT(*) FROM track_identity WHERE title = 'Farol (Ao Vivo)'
        AND album_artist = 'Vários' AND uri = '/music/a.flac' AND source_root = '/music'
        AND size = 9000 AND recording_id IS NULL";
    assert_eq!(bench.count(kept), 1);
    let item = &bench.items()[0];
    assert!(!item.available);
    assert_eq!(item.title, "Farol", "the item keeps its own copy");
}

#[test]
fn removing_a_source_also_remembers() {
    let bench = Bench::new();
    bench.scan(&[farol("/music/a.flac")]);
    bench.play("/music/a.flac");
    let mut edited = farol("/music/a.flac");
    edited.track_no = Some(4);
    edited.mtime = Some(2);
    bench.scan(&[edited]);
    let source = bench.lib.sources().unwrap()[0].id.clone();
    bench.lib.remove_source(&source).unwrap();
    let kept = "SELECT COUNT(*) FROM track_identity WHERE track_no = 4 AND recording_id IS NULL";
    assert_eq!(bench.count(kept), 1);
}

#[test]
fn deleting_the_history_leaves_no_trace_of_it() {
    let bench = Bench::new();
    let mut other = farol("/music/b.flac");
    other.title = "Neblina".to_string();
    bench.scan(&[farol("/music/a.flac"), other]);
    bench.queue(&["/music/a.flac"]);
    bench.play("/music/a.flac");
    bench.play("/music/b.flac");
    assert_eq!(bench.count("SELECT COUNT(*) FROM track_identity"), 2);
    bench.history.delete_history(TimeRange::ALL).unwrap();
    let left = "SELECT COUNT(*) FROM track_identity WHERE title = 'Farol'";
    assert_eq!(bench.count(left), 1, "the playlist still needs it");
    assert_eq!(bench.count("SELECT COUNT(*) FROM track_identity"), 1);
}

// --- the same uri, another content --------------------------------------------------

/// Another track, at whatever uri.
fn neblina(uri: &str) -> ScannedTrack {
    ScannedTrack {
        title: "Neblina".to_string(),
        artist: Some("Banda Norte".to_string()),
        album: Some("Serra".to_string()),
        duration_ms: Some(310_000),
        size: Some(5_000),
        mtime: Some(7),
        ..farol(uri)
    }
}

#[test]
fn a_reused_uri_never_makes_an_item_play_other_music() {
    let bench = Bench::new();
    let phone =
        |files: &[ScannedTrack]| bench.scan_source(SourceKind::MediaStore, "external", files);
    phone(&[farol("content://media/57")]);
    bench.queue(&["content://media/57"]);
    bench.play("content://media/57");

    let summary = phone(&[neblina("content://media/57")]);
    assert_eq!((summary.added, summary.updated, summary.removed), (1, 0, 1));
    assert!(!bench.items()[0].available);
    let id = bench.at("content://media/57");
    assert_eq!(bench.lib.track(&id).unwrap().unwrap().title, "Neblina");
    assert_eq!(bench.history.recording_stats(&id).unwrap().play_count, 0);
}

#[test]
fn a_reused_uri_in_one_source_leaves_the_other_alone() {
    let bench = Bench::new();
    bench.scan_source(
        SourceKind::MediaStore,
        "external",
        &[farol("content://media/57")],
    );
    bench.scan(&[farol("/music/a.flac")]);
    bench.queue(&["/music/a.flac"]);
    let summary = bench.scan_source(
        SourceKind::MediaStore,
        "external",
        &[neblina("content://media/57")],
    );
    assert_eq!((summary.added, summary.removed), (1, 0));
    assert!(bench.items()[0].available);
    assert_ne!(bench.at("/music/a.flac"), bench.at("content://media/57"));
}

#[test]
fn what_counts_as_the_same_track_after_a_change() {
    let kept = |before: ScannedTrack, change: &dyn Fn(&mut ScannedTrack)| {
        let bench = Bench::new();
        let mut after = before.clone();
        bench.scan(&[before]);
        let id = bench.at("/music/a.flac");
        after.mtime = Some(2);
        change(&mut after);
        bench.scan(&[after]);
        bench.at("/music/a.flac") == id
    };
    let a = || farol("/music/a.flac");
    let text = |text: &str| Some(text.to_string());

    assert!(kept(a(), &|_| {}));
    assert!(kept(a(), &|t| t.title = "Farol Antigo".into()));
    assert!(kept(a(), &|t| t.artist = text("Lia P.")));
    assert!(kept(a(), &|t| (t.album, t.track_no) = (text("Outro"), Some(9))));
    assert!(kept(a(), &|t| t.duration_ms = Some(201_900)));

    // The next in the same album, with the same length.
    assert!(!kept(a(), &|t| (t.title, t.track_no) = ("Cais".into(), Some(4))));
    assert!(!kept(a(), &|t| t.duration_ms = Some(203_000)));
    assert!(!kept(a(), &|t| (t.title, t.artist) =
        ("Cais".into(), text("Outra"))));

    // With an MBID the rest doesn't matter.
    let mut with_mbid = a();
    with_mbid.mbid = text("mb-1");
    assert!(kept(with_mbid, &|t| {
        (t.title, t.artist, t.mbid) = ("Cais".into(), text("Outra"), text(" MB-1 "));
    }));

    // Tags for a file that had none.
    let mut untagged = a();
    (untagged.title, untagged.artist, untagged.album) = ("unknown title".into(), None, None);
    let tag = |t: &mut ScannedTrack| (t.title, t.artist) = ("Farol".into(), text("Lia Prado"));
    assert!(kept(untagged.clone(), &tag));
    assert!(!kept(untagged, &|t| {
        tag(t);
        t.duration_ms = Some(90_000);
    }));
}

#[test]
fn a_file_that_can_not_be_read_now_keeps_what_was_known() {
    let bench = Bench::new();
    bench.scan(&[farol("/music/a.flac")]);
    bench.queue(&["/music/a.flac"]);
    let unread = ScannedTrack {
        uri: "/music/a.flac".to_string(),
        title: "unknown title".to_string(),
        size: Some(1),
        mtime: Some(2),
        ..ScannedTrack::default()
    };
    let summary = bench.scan(&[unread]);
    assert_eq!((summary.updated, summary.removed), (0, 0));
    assert!(bench.items()[0].available);
    let id = bench.at("/music/a.flac");
    assert_eq!(bench.lib.track(&id).unwrap().unwrap().title, "Farol");
    let location = &bench.lib.locations(&id).unwrap()[0];
    assert_eq!(
        location.mtime,
        Some(1),
        "so that the next scan reads it again"
    );
}

#[test]
fn an_mbid_that_comes_later_is_stored_and_stays() {
    let bench = Bench::new();
    bench.scan(&[farol("/music/a.flac")]);
    let id = bench.at("/music/a.flac");
    let mbid = || bench.lib.track(&id).unwrap().unwrap().mbid;
    let mut tagged = farol("/music/a.flac");
    (tagged.mbid, tagged.mtime) = (Some("MB-1".to_string()), Some(2));
    bench.scan(&[tagged]);
    assert_eq!(mbid().as_deref(), Some("mb-1"));

    // A scanner that doesn't read it.
    let mut again = farol("/music/a.flac");
    again.mtime = Some(3);
    bench.scan(&[again]);
    assert_eq!(mbid().as_deref(), Some("mb-1"));
}

#[test]
fn an_mbid_from_a_second_source_is_stored() {
    let bench = Bench::new();
    bench.scan(&[farol("/music/a.flac")]);
    let mut tagged = farol("content://media/57");
    tagged.mbid = Some("mb-1".to_string());
    bench.scan_source(SourceKind::MediaStore, "external", &[tagged]);
    let id = bench.at("/music/a.flac");
    assert_eq!(id, bench.at("content://media/57"));
    assert_eq!(
        bench.lib.track(&id).unwrap().unwrap().mbid.as_deref(),
        Some("mb-1")
    );
}

// --- coming back --------------------------------------------------------------------

impl Bench {
    /// A queue, a playlist and a play of `before`, and then only `after` in
    /// the folder.
    fn replaced(before: ScannedTrack, after: &[ScannedTrack]) -> (Self, ScanSummary) {
        let bench = Self::new();
        let uri = before.uri.clone();
        bench.scan(&[before]);
        bench.queue(&[&uri]);
        bench.play(&uri);
        let summary = bench.scan(after);
        (bench, summary)
    }

    /// Whether the queue, the playlist and the play have the track at `uri`.
    fn follows(&self, uri: &str) -> bool {
        let id = self.at(uri);
        let everywhere = [
            "worktree_item",
            "playlist_commit_item",
            "playlist_operation",
            "play",
        ]
        .map(|table| {
            self.count(&format!(
                "SELECT COUNT(*) FROM {table} WHERE recording_id = '{id}'"
            ))
        });
        assert!(
            everywhere == [1; 4] || everywhere == [0; 4],
            "{everywhere:?}"
        );
        everywhere == [1; 4]
    }
}

fn edited(mut track: ScannedTrack, change: impl Fn(&mut ScannedTrack)) -> ScannedTrack {
    change(&mut track);
    track
}

fn text(text: &str) -> Option<String> {
    Some(text.to_string())
}

#[test]
fn renamed_moved_or_converted_is_found_by_its_tags() {
    let (bench, summary) = Bench::replaced(farol("/music/a.flac"), &[farol("/music/b/c.flac")]);
    assert!(bench.follows("/music/b/c.flac"));
    assert_eq!((summary.relinked, summary.doubtful), (3, 0));

    let converted = edited(farol("/music/a.opus"), |t| {
        (t.size, t.duration_ms) = (Some(3_000), Some(200_007));
    });
    let (bench, _) = Bench::replaced(farol("/music/a.flac"), &[converted]);
    assert!(bench.follows("/music/a.opus"));
}

#[test]
fn deleted_and_restored_keeps_its_place_in_every_commit() {
    let bench = Bench::new();
    bench.scan(&[farol("/music/a.flac"), neblina("/music/b.flac")]);
    bench.queue(&["/music/a.flac", "/music/b.flac"]);
    let before = bench.items();
    bench.store.worktree_remove(&before[1].item_id).unwrap();
    bench.store.commit("sem neblina").unwrap();

    bench.scan(&[]);
    let gone = bench.items();
    assert_eq!(gone.len(), 1);
    assert!(!gone[0].available);
    bench.scan(&[farol("/music/a.flac"), neblina("/music/b.flac")]);

    let items = bench.items();
    assert_eq!(items[0].item_id, before[0].item_id);
    assert!(items[0].available);
    let missing = "SELECT COUNT(*) FROM playlist_commit_item WHERE recording_id IS NULL";
    assert_eq!(bench.count(missing), 0, "also in the older commit");
    let id = bench.store.playlists().unwrap()[0].id.clone();
    assert_eq!(bench.store.log(&id).unwrap().len(), 2, "no commit was made");
}

#[test]
fn a_compilation_is_found_again() {
    let track = |uri: &str| edited(farol(uri), |t| t.album_artist = text("Vários"));
    let (bench, _) = Bench::replaced(track("/music/a.flac"), &[track("/music/b.flac")]);
    assert!(bench.follows("/music/b.flac"));

    // Other artist, same title and length, in the same compilation.
    let other = edited(track("/music/b.flac"), |t| t.artist = text("Banda Norte"));
    let (bench, summary) = Bench::replaced(track("/music/a.flac"), &[other]);
    assert!(!bench.follows("/music/b.flac"));
    assert_eq!(summary.doubtful, 1);
}

#[test]
fn a_loose_track_without_album_is_found_again() {
    let track = |uri: &str| edited(farol(uri), |t| t.album = None);
    let (bench, _) = Bench::replaced(track("/music/a.flac"), &[track("/music/b.flac")]);
    assert!(bench.follows("/music/b.flac"));
}

#[test]
fn other_versions_are_never_taken_for_the_track() {
    let b = || farol("/music/b.flac");
    for (what, other) in [
        (
            "other album",
            edited(b(), |t| t.album = text("Ao Vivo no Cais")),
        ),
        ("no album", edited(b(), |t| t.album = None)),
        (
            "live, by the title",
            edited(b(), |t| t.title = "Farol (Ao Vivo)".into()),
        ),
        (
            "live, by the length",
            edited(b(), |t| t.duration_ms = Some(260_000)),
        ),
        ("no length", edited(b(), |t| t.duration_ms = None)),
        ("other number", edited(b(), |t| t.track_no = Some(8))),
        ("other disc", edited(b(), |t| t.disc_no = Some(2))),
        (
            "other artist",
            edited(b(), |t| t.artist = text("Banda Norte")),
        ),
    ] {
        let (bench, summary) = Bench::replaced(farol("/music/a.flac"), &[other]);
        assert!(!bench.follows("/music/b.flac"), "{what}");
        assert_eq!(summary.relinked, 0, "{what}");
        assert_eq!(bench.items().len(), 1, "{what}");
    }

    let mbid = |uri: &str, mbid: &str| edited(farol(uri), |t| t.mbid = text(mbid));
    let (bench, summary) = Bench::replaced(
        mbid("/music/a.flac", "mb-1"),
        &[mbid("/music/b.flac", "mb-2")],
    );
    assert!(!bench.follows("/music/b.flac"));
    assert_eq!(summary.doubtful, 1);
}

#[test]
fn between_two_that_fit_the_user_decides() {
    let (bench, summary) = Bench::replaced(
        farol("/music/a.flac"),
        &[farol("/music/b.flac"), farol("/music/c.flac")],
    );
    assert!(!bench.items()[0].available);
    assert_eq!((summary.relinked, summary.doubtful), (0, 1));

    // One of them goes: there is no doubt any more.
    let summary = bench.scan(&[farol("/music/c.flac")]);
    assert!(bench.follows("/music/c.flac"));
    assert_eq!(summary.doubtful, 0);
}

#[test]
fn the_same_mbid_is_enough() {
    let before = edited(farol("/music/a.flac"), |t| t.mbid = text("mb-1"));
    let after = edited(neblina("/music/b.flac"), |t| {
        (t.mbid, t.duration_ms) = (text("MB-1"), Some(207_000));
    });
    let (bench, _) = Bench::replaced(before.clone(), std::slice::from_ref(&after));
    assert!(bench.follows("/music/b.flac"));

    // On two albums, the one it was on.
    let same_album = edited(after.clone(), |t| {
        (t.uri, t.album) = ("/music/c.flac".into(), text("Mar Aberto"));
    });
    let (bench, _) = Bench::replaced(before.clone(), &[after.clone(), same_album]);
    assert!(bench.follows("/music/c.flac"));

    // A minute shorter: the tag may be wrong. Not even the tags decide then.
    let short = edited(after, |t| t.duration_ms = Some(140_000));
    let (bench, summary) = Bench::replaced(before, &[short, farol("/music/c.flac")]);
    assert!(!bench.items()[0].available);
    assert_eq!(summary.doubtful, 1);
}

#[test]
fn without_tags_the_same_place_and_size_are_enough() {
    let untagged = |uri: &str| {
        edited(farol(uri), |t| {
            (t.title, t.artist, t.album) = ("unknown title".into(), text("<unknown>"), None);
        })
    };
    let bench = Bench::new();
    bench.scan(&[untagged("/music/a.flac")]);
    bench.queue(&["/music/a.flac"]);
    bench.scan(&[]);
    // Neither a file with other length there, nor the same one elsewhere.
    let other = edited(untagged("/music/a.flac"), |t| t.duration_ms = Some(90_000));
    assert_eq!(bench.scan(&[other]).relinked, 0);
    bench.scan(&[]);
    let summary = bench.scan(&[untagged("/music/b/a.flac")]);
    assert_eq!((summary.relinked, summary.doubtful), (0, 1));
    bench.scan(&[]);
    bench.scan(&[untagged("/music/a.flac")]);
    assert!(bench.items()[0].available);
}

#[test]
fn a_media_store_uri_proves_nothing() {
    let untagged = edited(farol("content://media/57"), |t| {
        (t.title, t.artist, t.album) = ("unknown title".into(), None, None);
    });
    let bench = Bench::new();
    let phone =
        |files: &[ScannedTrack]| bench.scan_source(SourceKind::MediaStore, "external", files);
    phone(std::slice::from_ref(&untagged));
    bench.queue(&["content://media/57"]);
    phone(&[]);
    let summary = phone(&[untagged]);
    assert_eq!((summary.relinked, summary.doubtful), (0, 0));
}

#[test]
fn removing_the_phone_leaves_the_files_of_the_computer() {
    // What importing a backup does: the uris of the phone are of no use, and
    // here the tags of a track are not quite the same.
    let bench = Bench::new();
    let phone = edited(farol("content://media/57"), |t| t.disc_no = None);
    bench.scan_source(SourceKind::MediaStore, "external", &[phone]);
    bench.queue(&["content://media/57"]);
    bench.play("content://media/57");
    bench.scan(&[farol("/music/a.flac")]);
    assert!(!bench.follows("/music/a.flac"));
    let source = bench.lib.sources().unwrap()[0].id.clone();
    bench.lib.remove_source(&source).unwrap();
    assert!(bench.follows("/music/a.flac"), "without another scan");
}

#[test]
fn a_reused_uri_and_the_track_under_a_new_one() {
    let bench = Bench::new();
    let phone =
        |files: &[ScannedTrack]| bench.scan_source(SourceKind::MediaStore, "external", files);
    phone(&[farol("content://media/57")]);
    bench.queue(&["content://media/57"]);
    bench.play("content://media/57");
    phone(&[neblina("content://media/57"), farol("content://media/58")]);
    assert!(bench.follows("content://media/58"));
}

#[test]
fn new_items_do_not_share_an_identity_that_was_relinked() {
    let (bench, _) = Bench::replaced(farol("/music/a.flac"), &[farol("/music/b.flac")]);
    bench
        .store
        .worktree_insert(None, vec![bench.at("/music/b.flac")])
        .unwrap();
    let items = bench.items();
    assert_eq!(items[0].recording_id, items[1].recording_id);
    assert_ne!(items[0].identity_id, items[1].identity_id);
}

#[test]
fn from_a_1_0_database_the_missing_come_back() {
    let path = std::env::temp_dir().join(format!("ishell-v4-{}.sqlite3", crate::ulid::new_ulid()));
    let conn = rusqlite::Connection::open(&path).unwrap();
    crate::library::migrate_up_to(&conn, 4);
    conn.execute_batch(
        "INSERT INTO worktree_item VALUES
            (0, 'i1', NULL, 'Farol', 'Lia Prado', 'Mar Aberto', 200000),
            (1, 'i2', NULL, 'unknown title', NULL, NULL, 200000);
         INSERT INTO play VALUES ('y1', NULL, 0, 200000, 200000, 200000, 'completed', NULL, 'Farol', 'farol',
            'Lia Prado', 'lia prado', 'Mar Aberto', 'mar aberto', 200000),
            ('y2', NULL, 0, 200000, 200000, 200000, 'completed', NULL, 'Farol', 'farol',
            'Vários', 'varios', 'Mar Aberto', 'mar aberto', 200000);",
    )
    .unwrap();
    drop(conn);

    let lib = Library::open(path.to_str().unwrap()).unwrap();
    let store = SqlitePlaylistStore::new(lib.shared_connection());
    let history = ListeningHistory::new(lib.shared_connection());
    let bench = Bench {
        lib,
        store,
        history,
    };
    bench.scan(&[edited(farol("/music/a.flac"), |t| {
        t.album_artist = text("Vários")
    })]);
    let available: Vec<bool> = bench.items().iter().map(|item| item.available).collect();
    assert_eq!(available, [true, false]);
    let id = bench.at("/music/a.flac");
    let plays = bench.history.recording_stats(&id).unwrap().play_count;
    assert_eq!(
        plays, 1,
        "only what named the artist of the album, as before"
    );
    drop(bench);
    for end in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{end}", path.display()));
    }
}

// --- by the audio ----------------------------------------------------------------

fn hashed(track: ScannedTrack, hash: &str) -> ScannedTrack {
    edited(track, |t| t.audio_hash = text(hash))
}

/// What the app says of a file it read in full.
fn details(track: &ScannedTrack, hash: Option<&str>) -> FileDetails {
    FileDetails {
        uri: track.uri.clone(),
        size: track.size,
        mtime: track.mtime,
        audio_hash: hash.map(str::to_string),
        genres: Some(vec![]),
        mbid: None,
    }
}

impl Bench {
    fn source(&self) -> String {
        self.lib.sources().unwrap()[0].id.clone()
    }

    fn needing_details(&self) -> Vec<String> {
        let files = self.lib.files_needing_details(&self.source(), 10).unwrap();
        files.into_iter().map(|file| file.uri).collect()
    }
}

#[test]
fn the_same_audio_is_found_whatever_the_tags_and_the_place() {
    let before = hashed(farol("/music/a.flac"), "a1:11");
    let after = hashed(
        edited(neblina("/music/x/b.flac"), |t| {
            t.duration_ms = Some(200_000)
        }),
        "a1:11",
    );
    let (bench, _) = Bench::replaced(before, &[after]);
    assert!(bench.follows("/music/x/b.flac"));
}

#[test]
fn without_tags_the_audio_is_enough() {
    let untagged = |uri: &str| {
        let bare = |t: &mut ScannedTrack| {
            (t.title, t.artist, t.album) = ("unknown title".into(), None, None);
        };
        hashed(edited(farol(uri), bare), "a1:11")
    };
    let other = hashed(untagged("/music/c.flac"), "a1:22");
    let (bench, _) = Bench::replaced(
        untagged("/music/a.flac"),
        &[untagged("/music/b.flac"), other],
    );
    assert!(bench.follows("/music/b.flac"));
}

#[test]
fn converted_the_audio_is_other_and_the_tags_decide() {
    let before = hashed(farol("/music/a.flac"), "a1:11");
    let (bench, _) = Bench::replaced(before, &[hashed(farol("/music/a.opus"), "a1:22")]);
    assert!(bench.follows("/music/a.opus"));
}

#[test]
fn the_same_audio_on_two_albums_goes_to_the_one_it_was_on() {
    let on =
        |uri: &str, album: &str| hashed(edited(farol(uri), |t| t.album = text(album)), "a1:11");
    let (bench, _) = Bench::replaced(
        on("/music/a.flac", "Mar Aberto"),
        &[
            on("/music/b.flac", "Coletânea"),
            on("/music/c.flac", "Mar Aberto"),
        ],
    );
    assert!(bench.follows("/music/c.flac"));
}

#[test]
fn the_same_audio_with_a_length_far_from_it_is_in_doubt() {
    let cut = edited(farol("/music/b.flac"), |t| t.duration_ms = Some(20_000));
    let (bench, summary) = Bench::replaced(
        hashed(farol("/music/a.flac"), "a1:11"),
        &[hashed(cut, "a1:11")],
    );
    assert!(!bench.items()[0].available);
    assert_eq!(summary.doubtful, 1);
}

#[test]
fn at_the_same_uri_the_audio_tells_a_new_tag_from_other_music() {
    let before = hashed(farol("/music/a.flac"), "a1:11");
    let renamed = |t: &mut ScannedTrack| {
        (t.title, t.artist, t.mtime) = ("Cais".into(), text("Outra"), Some(2));
    };
    let after = edited(before.clone(), renamed);
    let (bench, _) = Bench::replaced(before, &[after]);
    assert!(bench.follows("/music/a.flac"));
}

#[test]
fn details_come_after_the_scan() {
    let bench = Bench::new();
    let (a, b) = (farol("/music/b.flac"), neblina("/music/a.flac"));
    bench.scan(&[a.clone(), b.clone()]);
    bench.queue(&["/music/b.flac"]);
    assert_eq!(
        bench.needing_details(),
        ["/music/b.flac", "/music/a.flac"],
        "what a playlist has comes first"
    );
    let mut with_mbid = details(&a, Some("a1:11"));
    with_mbid.mbid = text("mb-1");
    let source = bench.source();
    // The second can't be calculated, and isn't asked for again.
    let all = vec![with_mbid, details(&b, None)];
    assert_eq!(bench.lib.add_file_details(&source, all).unwrap(), 0);
    assert!(bench.needing_details().is_empty());
    let id = bench.at("/music/b.flac");
    let track = bench.lib.track(&id).unwrap().unwrap();
    assert_eq!(track.mbid.as_deref(), Some("mb-1"));

    // Unchanged files keep them; a changed one needs them again.
    let changed = edited(b, |t| t.mtime = Some(99));
    bench.scan(&[a, changed]);
    assert_eq!(bench.needing_details(), ["/music/a.flac"]);
}

#[test]
fn details_of_a_file_that_changed_meanwhile_are_ignored() {
    let bench = Bench::new();
    let old = farol("/music/a.flac");
    bench.scan(&[edited(old.clone(), |t| t.mtime = Some(2))]);
    let source = bench.source();
    let late = vec![details(&old, Some("a1:11"))];
    bench.lib.add_file_details(&source, late).unwrap();
    assert_eq!(bench.needing_details(), ["/music/a.flac"]);
}

#[test]
fn a_hash_that_comes_later_finds_what_the_scan_could_not() {
    let before = farol("/music/a.flac");
    let bench = Bench::new();
    bench.scan(std::slice::from_ref(&before));
    bench.queue(&["/music/a.flac"]);
    bench.play("/music/a.flac");
    let source = bench.source();
    let known = vec![details(&before, Some("a1:11"))];
    bench.lib.add_file_details(&source, known).unwrap();

    let after = edited(neblina("/music/b.flac"), |t| t.duration_ms = Some(200_000));
    assert_eq!(bench.scan(std::slice::from_ref(&after)).relinked, 0);
    let read = vec![details(&after, Some("a1:11"))];
    assert_eq!(bench.lib.add_file_details(&source, read).unwrap(), 3);
    assert!(bench.follows("/music/b.flac"));
}

#[test]
fn a_hash_survives_edits_that_come_before_the_next_one() {
    let bench = Bench::new();
    let a = hashed(farol("/music/a.flac"), "a1:11");
    bench.scan(std::slice::from_ref(&a));
    bench.queue(&["/music/a.flac"]);
    bench.play("/music/a.flac");
    // Edited, not yet read again, and gone.
    bench.scan(&[edited(farol("/music/a.flac"), |t| t.mtime = Some(2))]);
    bench.scan(&[]);
    let back = edited(neblina("/music/b.flac"), |t| t.duration_ms = Some(200_000));
    bench.scan(&[hashed(back, "a1:11")]);
    assert!(bench.follows("/music/b.flac"));
}

#[test]
fn a_media_store_path_is_a_place() {
    let untagged = |uri: &str| {
        edited(farol(uri), |t| {
            (t.title, t.artist, t.album) = ("unknown title".into(), None, None);
            t.path = text("Music/a.flac");
        })
    };
    let bench = Bench::new();
    let phone =
        |files: &[ScannedTrack]| bench.scan_source(SourceKind::MediaStore, "external", files);
    // Indexed before the path was kept: an unchanged file still gets it.
    phone(&[edited(untagged("content://media/57"), |t| t.path = None)]);
    phone(&[untagged("content://media/57")]);
    bench.queue(&["content://media/57"]);
    phone(&[]);
    phone(&[untagged("content://media/90")]);
    assert!(bench.items()[0].available);
}

// --- by hand ---------------------------------------------------------------------

#[test]
fn candidates_come_with_the_reason_and_the_best_first() {
    let before = edited(farol("/music/a.flac"), |t| {
        (t.mbid, t.audio_hash) = (text("mb-1"), text("a1:11"));
    });
    let short = |t: &mut ScannedTrack| t.duration_ms = Some(100_000);
    let other = |uri: &str| edited(neblina(uri), short);
    let (bench, summary) = Bench::replaced(
        before,
        &[
            edited(neblina("/music/x/a.mp3"), |t| t.duration_ms = Some(200_000)),
            edited(farol("/music/1.flac"), |t| t.album = text("Coletânea")),
            farol("/music/2.flac"),
            hashed(other("/music/3.flac"), "a1:11"),
            edited(other("/music/4.flac"), |t| t.mbid = text("mb-1")),
            other("/music/5.flac"),
        ],
    );
    assert_eq!((summary.relinked, summary.doubtful), (0, 1));
    let identity = bench.items()[0].identity_id.clone().unwrap();
    let candidates = bench.lib.relink_candidates(&identity).unwrap();
    let found: Vec<_> = candidates
        .iter()
        .map(|candidate| (candidate.track.uri.as_str(), candidate.reason))
        .collect();
    assert_eq!(
        found,
        [
            ("/music/4.flac", RelinkReason::Mbid),
            ("/music/3.flac", RelinkReason::AudioHash),
            ("/music/2.flac", RelinkReason::Tags),
            ("/music/1.flac", RelinkReason::Title),
            ("/music/x/a.mp3", RelinkReason::FileName),
        ]
    );
    assert!(bench.lib.relink_candidates("none").unwrap().is_empty());
}

#[test]
fn the_user_chooses_and_may_change_their_mind() {
    let (bench, _) = Bench::replaced(
        hashed(farol("/music/a.flac"), "a1:11"),
        &[farol("/music/b.flac"), neblina("/music/c.flac")],
    );
    // Found by the tags, but it was not that one.
    assert!(bench.follows("/music/b.flac"));
    let identity = bench.items()[0].identity_id.clone().unwrap();
    let c = bench.at("/music/c.flac");
    assert_eq!(bench.lib.relink(&identity, &c).unwrap(), 3);
    assert!(bench.follows("/music/c.flac"));
    assert_eq!(bench.items()[0].title, "Farol", "its own copy stays");
    let playlist = bench.store.playlists().unwrap()[0].id.clone();
    assert_eq!(bench.store.log(&playlist).unwrap().len(), 1, "no commit");

    // The choice holds, even if what was there at first comes back.
    let first = hashed(farol("/music/a.flac"), "a1:11");
    bench.scan(std::slice::from_ref(&first));
    assert!(!bench.items()[0].available);
    bench.scan(&[first, neblina("/music/d.flac")]);
    assert!(bench.follows("/music/d.flac"));

    for (identity, recording) in [
        ("none", bench.at("/music/d.flac")),
        (&identity, "none".into()),
    ] {
        let error = bench.lib.relink(identity, &recording);
        assert!(matches!(error, Err(LibraryError::Database(_))), "{error:?}");
    }
    assert!(bench.follows("/music/d.flac"));
}

#[test]
fn changing_a_wrong_relink_leaves_new_items_alone() {
    let (bench, _) = Bench::replaced(
        farol("/music/a.flac"),
        &[farol("/music/b.flac"), neblina("/music/c.flac")],
    );
    let old = bench.items()[0].clone();
    let b = bench.at("/music/b.flac");
    let after = Some(old.item_id.clone());
    bench.store.worktree_insert(after, vec![b.clone()]).unwrap();
    let c = bench.at("/music/c.flac");
    bench.lib.relink(&old.identity_id.unwrap(), &c).unwrap();
    let now: Vec<_> = bench
        .items()
        .into_iter()
        .map(|item| item.recording_id)
        .collect();
    assert_eq!(now, [Some(c), Some(b)]);
}

#[test]
fn what_is_missing_says_where_it_is_missed() {
    let bench = Bench::new();
    let cais = |uri: &str| edited(neblina(uri), |t| t.title = "Cais".into());
    let ressaca = |uri: &str| edited(neblina(uri), |t| t.title = "Ressaca".into());
    let all = [
        farol("/music/a.flac"),
        neblina("/music/b.flac"),
        cais("/music/c.flac"),
        ressaca("/music/d.flac"),
    ];
    bench.scan(&all);
    bench.queue(&["/music/b.flac", "/music/a.flac", "/music/c.flac"]);
    let items = bench.items();
    // Cais: only in an older commit. Ressaca: only heard, twice.
    bench.store.worktree_remove(&items[2].item_id).unwrap();
    bench.store.commit("sem cais").unwrap();
    bench.play("/music/d.flac");
    bench.play("/music/d.flac");
    // Farol: in the playlist, but no longer in the queue.
    bench.store.worktree_remove(&items[1].item_id).unwrap();
    assert!(bench.lib.missing_tracks().unwrap().is_empty());

    bench.scan(&[edited(farol("/music/z.flac"), |t| t.album = None)]);
    let missing = bench.lib.missing_tracks().unwrap();
    let seen: Vec<_> = missing
        .iter()
        .map(|t| {
            (
                t.title.as_str(),
                t.in_queue,
                t.playlists,
                t.plays,
                t.candidates,
            )
        })
        .collect();
    assert_eq!(
        seen,
        [
            ("Farol", false, 1, 0, 1),
            ("Neblina", true, 1, 0, 0),
            ("Cais", false, 0, 0, 0),
            ("Ressaca", false, 0, 2, 0),
        ]
    );
    assert_eq!(missing[0].place.as_deref(), Some("/music/a.flac"));
}

// --- load -------------------------------------------------------------------------

#[test]
#[ignore = "load test: `cargo test --release -p ishell-core -- --ignored --nocapture load_identity`"]
fn load_identity_10k_tracks_and_500_commits() {
    use std::time::Instant;

    let path =
        std::env::temp_dir().join(format!("ishell-load-{}.sqlite3", crate::ulid::new_ulid()));
    let conn = rusqlite::Connection::open(&path).unwrap();
    crate::library::migrate_up_to(&conn, 4);
    // 500 commits, each with one more item than the last: about 125 thousand
    // rows. And 100 thousand plays.
    conn.execute_batch(
        "BEGIN;
         CREATE TEMP TABLE n (n INTEGER PRIMARY KEY);
         INSERT INTO n WITH RECURSIVE c(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM c WHERE n < 100000)
             SELECT n FROM c;
         INSERT INTO source VALUES ('s', 'file', '/music', 0, 1);
         INSERT INTO recording (id, title, title_sort, artist, artist_sort, album, album_sort,
             effective_artist, effective_artist_sort, duration_ms, added_at, updated_at)
         SELECT 'r' || n, 'Faixa ' || n, 'faixa ' || n, 'Lia', 'lia', 'Mar', 'mar', 'Lia', 'lia',
             200000, 0, 0 FROM n WHERE n <= 10000;
         INSERT INTO location SELECT 'r' || n, 's', '/music/' || n || '.flac', 1, 1, 1
             FROM n WHERE n <= 10000;
         INSERT INTO playlist_commit (id, parent_commit_id, message, created_at, added, removed)
             SELECT 'c' || n, IIF(n > 1, 'c' || (n - 1), NULL), '', n, 1, 0 FROM n WHERE n <= 500;
         INSERT INTO playlist_commit_item
             SELECT 'c' || c.n, i.n, 'i' || i.n, 'r' || i.n, 'Faixa ' || i.n, 'Lia', 'Mar', 200000
             FROM n c JOIN n i ON i.n <= c.n WHERE c.n <= 500;
         INSERT INTO playlist VALUES ('p', 'estrada', 'c500', 0, 0);
         INSERT INTO play SELECT 'y' || n, 'r' || (n % 10000 + 1), n, n + 200000, 200000, 200000,
             'completed', NULL, 'Faixa', 'faixa', 'Lia', 'lia', 'Mar', 'mar', 200000 FROM n;
         COMMIT;",
    )
    .unwrap();
    drop(conn);

    let start = Instant::now();
    let lib = Library::open(path.to_str().unwrap()).unwrap();
    println!("migration: {:?}", start.elapsed());
    let store = SqlitePlaylistStore::new(lib.shared_connection());
    let history = ListeningHistory::new(lib.shared_connection());
    let bench = Bench {
        lib,
        store,
        history,
    };

    let file = |n: usize, folder: &str| ScannedTrack {
        uri: format!("/music/{folder}{n}.flac"),
        title: format!("Faixa {n}"),
        artist: text("Lia"),
        album: text("Mar"),
        duration_ms: Some(200_000),
        size: Some(1),
        mtime: Some(1),
        ..ScannedTrack::default()
    };
    let timed = |what: &str, files: Vec<ScannedTrack>| {
        let start = Instant::now();
        let summary = bench.scan(&files);
        println!("{what}: {:?} {summary:?}", start.elapsed());
    };
    timed("nothing new", (1..=10_000).map(|n| file(n, "")).collect());
    timed(
        "every file moved",
        (1..=10_000).map(|n| file(n, "b/")).collect(),
    );
    timed(
        "9000 gone",
        (9_001..=10_000).map(|n| file(n, "b/")).collect(),
    );
    timed(
        "9000 still gone",
        (9_001..=10_000).map(|n| file(n, "b/")).collect(),
    );
    let start = Instant::now();
    assert_eq!(bench.lib.missing_tracks().unwrap().len(), 9_000);
    println!("missing_tracks: {:?}", start.elapsed());
    timed("back", (1..=10_000).map(|n| file(n, "c/")).collect());
    assert!(bench.lib.missing_tracks().unwrap().is_empty());
    let start = Instant::now();
    let found = bench.lib.search("faixa 99", 50, 0).unwrap().total;
    println!("search: {:?}", start.elapsed());
    let expected = (1..=10_000).filter(|n| n.to_string().contains("99"));
    assert_eq!(found as usize, expected.count());

    drop(bench);
    for end in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{end}", path.display()));
    }
}
