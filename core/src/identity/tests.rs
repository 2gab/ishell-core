// SPDX-License-Identifier: GPL-3.0-or-later

use crate::history::{EndReason, ListeningHistory, PlayRecord, TimeRange};
use crate::library::{Library, ScanSummary, ScannedTrack, SourceDescriptor, SourceKind};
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
