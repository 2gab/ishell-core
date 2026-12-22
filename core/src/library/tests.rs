// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use crate::playlist::{PlaylistSource, PlaylistStore, SqlitePlaylistStore};

fn track(uri: &str, title: &str, artist: &str, album: &str, track_no: i64) -> ScannedTrack {
    ScannedTrack {
        uri: uri.to_string(),
        title: title.to_string(),
        artist: Some(artist.to_string()),
        album: Some(album.to_string()),
        album_artist: None,
        track_no: Some(track_no),
        disc_no: Some(1),
        year: Some(2001),
        duration_ms: Some(200_000),
        codec: Some("flac".to_string()),
        bitrate: Some(900_000),
        sample_rate: Some(44_100),
        size: Some(10_000_000),
        mtime: Some(1_000),
        mbid: None,
        ..ScannedTrack::default()
    }
}

fn mediastore(root: &str) -> SourceDescriptor {
    SourceDescriptor {
        kind: SourceKind::MediaStore,
        root: root.to_string(),
    }
}

#[test]
fn initial_scan_indexes_every_track() {
    let lib = Library::open(":memory:").unwrap();
    let scan = lib.begin_scan(mediastore("primary")).unwrap();
    lib.upsert_batch(
        &scan,
        vec![
            track("content://1", "Track One", "Artist", "Album", 1),
            track("content://2", "Track Two", "Artist", "Album", 2),
        ],
    )
    .unwrap();
    let summary = lib.finish_scan(scan).unwrap();

    assert_eq!(
        summary,
        ScanSummary {
            added: 2,
            updated: 0,
            removed: 0,
            relinked: 0,
            doubtful: 0,
        }
    );
    let tracks = lib.tracks("Artist", Some("Album")).unwrap();
    assert_eq!(tracks.len(), 2);
    assert_eq!(tracks[0].title, "Track One");
    assert_eq!(tracks[1].title, "Track Two");
}

#[test]
fn rescan_detects_new_changed_and_removed_files() {
    let lib = Library::open(":memory:").unwrap();
    let source = mediastore("primary");

    let scan1 = lib.begin_scan(source.clone()).unwrap();
    lib.upsert_batch(
        &scan1,
        vec![
            track("content://keep", "Keep", "Artist", "Album", 1),
            track("content://drop", "Drop", "Artist", "Album", 2),
        ],
    )
    .unwrap();
    assert_eq!(
        lib.finish_scan(scan1).unwrap(),
        ScanSummary {
            added: 2,
            updated: 0,
            removed: 0,
            relinked: 0,
            doubtful: 0,
        }
    );

    // Second scan: "keep" is re-seen unchanged, "drop" is gone, "add" is new,
    // and we also feed "keep" again but with different size/mtime (changed).
    let scan2 = lib.begin_scan(source).unwrap();
    let mut changed = track("content://keep", "Keep (Remaster)", "Artist", "Album", 1);
    changed.size = Some(999);
    changed.mtime = Some(999);
    lib.upsert_batch(
        &scan2,
        vec![changed, track("content://add", "Add", "Artist", "Album", 3)],
    )
    .unwrap();
    let summary = lib.finish_scan(scan2).unwrap();

    assert_eq!(
        summary,
        ScanSummary {
            added: 1,
            updated: 1,
            removed: 1,
            relinked: 0,
            doubtful: 0,
        }
    );

    let titles: Vec<String> = lib
        .tracks("Artist", Some("Album"))
        .unwrap()
        .into_iter()
        .map(|t| t.title)
        .collect();
    assert_eq!(titles, vec!["Keep (Remaster)", "Add"]);
}

#[test]
fn two_sources_same_track_is_one_recording_two_locations() {
    let lib = Library::open(":memory:").unwrap();

    let scan_a = lib.begin_scan(mediastore("device-storage")).unwrap();
    lib.upsert_batch(
        &scan_a,
        vec![track("content://a/1", "Shared", "Artist", "Album", 1)],
    )
    .unwrap();
    lib.finish_scan(scan_a).unwrap();

    let scan_b = lib
        .begin_scan(SourceDescriptor {
            kind: SourceKind::SafTree,
            root: "tree://sd-card".to_string(),
        })
        .unwrap();
    let summary_b = {
        lib.upsert_batch(
            &scan_b,
            vec![track("content://b/1", "Shared", "Artist", "Album", 1)],
        )
        .unwrap();
        lib.finish_scan(scan_b).unwrap()
    };

    // The second source's copy matches the first by normalized metadata, so
    // it should NOT create a second recording.
    assert_eq!(
        summary_b,
        ScanSummary {
            added: 0,
            updated: 0,
            removed: 0,
            relinked: 0,
            doubtful: 0,
        }
    );

    let tracks = lib.tracks("Artist", Some("Album")).unwrap();
    assert_eq!(tracks.len(), 1);

    let sources = lib.sources().unwrap();
    assert_eq!(sources.len(), 2);
}

#[test]
fn removing_a_source_drops_its_only_recordings_but_keeps_shared_ones() {
    let lib = Library::open(":memory:").unwrap();

    let scan_a = lib.begin_scan(mediastore("a")).unwrap();
    let source_a = scan_a.source_id.clone();
    lib.upsert_batch(
        &scan_a,
        vec![
            track("content://a/shared", "Shared", "Artist", "Album", 1),
            track("content://a/only", "OnlyA", "Artist", "Album", 2),
        ],
    )
    .unwrap();
    lib.finish_scan(scan_a).unwrap();

    let scan_b = lib
        .begin_scan(SourceDescriptor {
            kind: SourceKind::SafTree,
            root: "b".to_string(),
        })
        .unwrap();
    lib.upsert_batch(
        &scan_b,
        vec![track("content://b/shared", "Shared", "Artist", "Album", 1)],
    )
    .unwrap();
    lib.finish_scan(scan_b).unwrap();

    lib.remove_source(&source_a).unwrap();

    let titles: Vec<String> = lib
        .tracks("Artist", Some("Album"))
        .unwrap()
        .into_iter()
        .map(|t| t.title)
        .collect();
    assert_eq!(titles, vec!["Shared"]);
}

#[test]
fn sort_ordering_ignores_case_accents_and_leading_articles() {
    let lib = Library::open(":memory:").unwrap();
    let scan = lib.begin_scan(mediastore("primary")).unwrap();
    lib.upsert_batch(
        &scan,
        vec![
            track("content://1", "T1", "The Zephyrs", "Album", 1),
            track("content://2", "T2", "Água", "Album", 1),
            track("content://3", "T3", "beatles", "Album", 1),
        ],
    )
    .unwrap();
    lib.finish_scan(scan).unwrap();

    let names: Vec<String> = lib.artists().unwrap().into_iter().map(|a| a.name).collect();
    // "The Zephyrs" sorts under "zephyrs", "Água" folds to "agua", "beatles"
    // stays "beatles" -> expected order: agua, beatles, zephyrs.
    assert_eq!(names, vec!["Água", "beatles", "The Zephyrs"]);
}

#[test]
fn compilation_groups_by_album_artist_not_track_artist() {
    let lib = Library::open(":memory:").unwrap();
    let scan = lib.begin_scan(mediastore("primary")).unwrap();
    let mut t1 = track("content://1", "Song A", "Artist One", "Various Hits", 1);
    t1.album_artist = Some("Various Artists".to_string());
    let mut t2 = track("content://2", "Song B", "Artist Two", "Various Hits", 2);
    t2.album_artist = Some("Various Artists".to_string());
    lib.upsert_batch(&scan, vec![t1, t2]).unwrap();
    lib.finish_scan(scan).unwrap();

    let artists = lib.artists().unwrap();
    assert_eq!(artists.len(), 1);
    assert_eq!(artists[0].name, "Various Artists");
    assert_eq!(artists[0].track_count, 2);

    let albums = lib.albums("Various Artists").unwrap();
    assert_eq!(albums.len(), 1);
    assert_eq!(albums[0].title, Some("Various Hits".to_string()));
    assert_eq!(albums[0].track_count, 2);
}

#[test]
fn missing_artist_falls_back_to_unknown_artist() {
    let lib = Library::open(":memory:").unwrap();
    let scan = lib.begin_scan(mediastore("primary")).unwrap();
    let mut untagged = track("content://1", "Mystery Track", "", "", 1);
    untagged.artist = None;
    untagged.album = None;
    untagged.album_artist = None;
    lib.upsert_batch(&scan, vec![untagged]).unwrap();
    lib.finish_scan(scan).unwrap();

    let artists = lib.artists().unwrap();
    assert_eq!(artists.len(), 1);
    assert_eq!(artists[0].name, "unknown artist");
}

#[test]
fn track_by_id_round_trips() {
    let lib = Library::open(":memory:").unwrap();
    let scan = lib.begin_scan(mediastore("primary")).unwrap();
    lib.upsert_batch(
        &scan,
        vec![track("content://1", "Solo", "Artist", "Album", 1)],
    )
    .unwrap();
    lib.finish_scan(scan).unwrap();

    let found = lib.tracks("Artist", Some("Album")).unwrap();
    let id = found[0].id.clone();

    let by_id = lib.track(&id).unwrap().unwrap();
    assert_eq!(by_id.title, "Solo");
    assert!(lib.track("not-a-real-id").unwrap().is_none());
}

#[test]
fn untagged_tracks_with_same_title_never_dedup() {
    let lib = Library::open(":memory:").unwrap();

    let scan_a = lib.begin_scan(mediastore("a")).unwrap();
    let mut track_a = track("content://a/1", "Untitled", "Artist", "Album", 1);
    track_a.artist = None;
    track_a.album = None;
    lib.upsert_batch(&scan_a, vec![track_a]).unwrap();
    lib.finish_scan(scan_a).unwrap();

    let scan_b = lib
        .begin_scan(SourceDescriptor {
            kind: SourceKind::SafTree,
            root: "b".to_string(),
        })
        .unwrap();
    let mut track_b = track("content://b/1", "Untitled", "Artist", "Album", 1);
    track_b.artist = None;
    track_b.album = None;
    let summary_b = {
        lib.upsert_batch(&scan_b, vec![track_b]).unwrap();
        lib.finish_scan(scan_b).unwrap()
    };

    assert_eq!(
        summary_b,
        ScanSummary {
            added: 1,
            updated: 0,
            removed: 0,
            relinked: 0,
            doubtful: 0,
        }
    );
    assert_eq!(lib.tracks("unknown artist", None).unwrap().len(), 2);
}

#[test]
fn same_source_never_dedups_even_with_identical_tags() {
    let lib = Library::open(":memory:").unwrap();
    let scan = lib.begin_scan(mediastore("primary")).unwrap();
    lib.upsert_batch(
        &scan,
        vec![
            track("content://1", "Shared", "Artist", "Album", 1),
            track("content://2", "Shared", "Artist", "Album", 1),
        ],
    )
    .unwrap();
    let summary = lib.finish_scan(scan).unwrap();

    assert_eq!(
        summary,
        ScanSummary {
            added: 2,
            updated: 0,
            removed: 0,
            relinked: 0,
            doubtful: 0,
        }
    );
    assert_eq!(lib.tracks("Artist", Some("Album")).unwrap().len(), 2);
}

#[test]
fn cross_source_dedup_tolerates_small_duration_difference() {
    let lib = Library::open(":memory:").unwrap();

    let scan_a = lib.begin_scan(mediastore("a")).unwrap();
    let mut track_a = track("content://a/1", "Shared", "Artist", "Album", 1);
    track_a.duration_ms = Some(180_000); // 3:00
    lib.upsert_batch(&scan_a, vec![track_a]).unwrap();
    lib.finish_scan(scan_a).unwrap();

    let scan_b = lib
        .begin_scan(SourceDescriptor {
            kind: SourceKind::SafTree,
            root: "b".to_string(),
        })
        .unwrap();
    let mut track_b = track("content://b/1", "Shared", "Artist", "Album", 1);
    track_b.duration_ms = Some(181_000); // 3:01
    let summary_b = {
        lib.upsert_batch(&scan_b, vec![track_b]).unwrap();
        lib.finish_scan(scan_b).unwrap()
    };

    assert_eq!(
        summary_b,
        ScanSummary {
            added: 0,
            updated: 0,
            removed: 0,
            relinked: 0,
            doubtful: 0,
        }
    );
    let tracks = lib.tracks("Artist", Some("Album")).unwrap();
    assert_eq!(tracks.len(), 1);
    assert_eq!(lib.sources().unwrap().len(), 2);
}

#[test]
fn cross_source_dedup_rejects_large_duration_difference() {
    let lib = Library::open(":memory:").unwrap();

    let scan_a = lib.begin_scan(mediastore("a")).unwrap();
    let mut track_a = track("content://a/1", "Shared", "Artist", "Album", 1);
    track_a.duration_ms = Some(180_000); // 3:00
    lib.upsert_batch(&scan_a, vec![track_a]).unwrap();
    lib.finish_scan(scan_a).unwrap();

    let scan_b = lib
        .begin_scan(SourceDescriptor {
            kind: SourceKind::SafTree,
            root: "b".to_string(),
        })
        .unwrap();
    let mut track_b = track("content://b/1", "Shared", "Artist", "Album", 1);
    track_b.duration_ms = Some(250_000); // 4:10
    let summary_b = {
        lib.upsert_batch(&scan_b, vec![track_b]).unwrap();
        lib.finish_scan(scan_b).unwrap()
    };

    assert_eq!(
        summary_b,
        ScanSummary {
            added: 1,
            updated: 0,
            removed: 0,
            relinked: 0,
            doubtful: 0,
        }
    );
    assert_eq!(lib.tracks("Artist", Some("Album")).unwrap().len(), 2);
}

#[test]
fn cross_source_dedup_rejects_mismatched_mbid() {
    let lib = Library::open(":memory:").unwrap();

    let scan_a = lib.begin_scan(mediastore("a")).unwrap();
    let mut track_a = track("content://a/1", "Shared", "Artist", "Album", 1);
    track_a.mbid = Some("mbid-one".to_string());
    lib.upsert_batch(&scan_a, vec![track_a]).unwrap();
    lib.finish_scan(scan_a).unwrap();

    let scan_b = lib
        .begin_scan(SourceDescriptor {
            kind: SourceKind::SafTree,
            root: "b".to_string(),
        })
        .unwrap();
    let mut track_b = track("content://b/1", "Shared", "Artist", "Album", 1);
    track_b.mbid = Some("mbid-two".to_string());
    let summary_b = {
        lib.upsert_batch(&scan_b, vec![track_b]).unwrap();
        lib.finish_scan(scan_b).unwrap()
    };

    assert_eq!(
        summary_b,
        ScanSummary {
            added: 1,
            updated: 0,
            removed: 0,
            relinked: 0,
            doubtful: 0,
        }
    );
    assert_eq!(lib.tracks("Artist", Some("Album")).unwrap().len(), 2);
}

#[test]
fn track_uri_matches_its_single_location() {
    let lib = Library::open(":memory:").unwrap();
    let scan = lib.begin_scan(mediastore("primary")).unwrap();
    lib.upsert_batch(
        &scan,
        vec![track("content://1", "Solo", "Artist", "Album", 1)],
    )
    .unwrap();
    lib.finish_scan(scan).unwrap();

    let found = &lib.tracks("Artist", Some("Album")).unwrap()[0];
    assert_eq!(found.uri, "content://1");

    let locations = lib.locations(&found.id).unwrap();
    assert_eq!(locations.len(), 1);
    assert_eq!(locations[0].uri, "content://1");
    assert_eq!(locations[0].source_kind, SourceKind::MediaStore);
}

#[test]
fn uri_tie_breaks_by_source_kind_then_most_recent_scan_wins() {
    let lib = Library::open(":memory:").unwrap();

    // Both sources scan the same track once each: tied on last_seen_scan, so
    // the mediastore copy should be preferred.
    let scan_a = lib.begin_scan(mediastore("a")).unwrap();
    lib.upsert_batch(
        &scan_a,
        vec![track("content://a/1", "Shared", "Artist", "Album", 1)],
    )
    .unwrap();
    lib.finish_scan(scan_a).unwrap();

    let saf = SourceDescriptor {
        kind: SourceKind::SafTree,
        root: "b".to_string(),
    };
    let scan_b = lib.begin_scan(saf.clone()).unwrap();
    lib.upsert_batch(
        &scan_b,
        vec![track("content://b/1", "Shared", "Artist", "Album", 1)],
    )
    .unwrap();
    lib.finish_scan(scan_b).unwrap();

    let found = &lib.tracks("Artist", Some("Album")).unwrap()[0];
    assert_eq!(found.uri, "content://a/1", "tied scans prefer mediastore");

    let locations = lib.locations(&found.id).unwrap();
    assert_eq!(locations.len(), 2);
    assert_eq!(locations[0].uri, "content://a/1");
    assert_eq!(locations[1].uri, "content://b/1");

    // Rescan only the SAF source: its last_seen_scan is now higher than
    // mediastore's, so recency should outrank the kind tie-break.
    let scan_b2 = lib.begin_scan(saf).unwrap();
    lib.upsert_batch(
        &scan_b2,
        vec![track("content://b/1", "Shared", "Artist", "Album", 1)],
    )
    .unwrap();
    lib.finish_scan(scan_b2).unwrap();

    let found = lib.track(&found.id).unwrap().unwrap();
    assert_eq!(
        found.uri, "content://b/1",
        "more recently scanned location wins over the kind tie-break"
    );
    let locations = lib.locations(&found.id).unwrap();
    assert_eq!(locations[0].uri, "content://b/1");
}

#[test]
fn locations_for_unknown_recording_is_empty() {
    let lib = Library::open(":memory:").unwrap();
    assert!(lib.locations("not-a-real-id").unwrap().is_empty());
}

#[test]
#[ignore = "run with `cargo test -- --ignored --nocapture` to see timings; load test, not a correctness assertion"]
fn load_test_10k_tracks_in_batches_of_500() {
    use std::time::Instant;

    let db_path = std::env::temp_dir().join(format!(
        "ishell-library-load-test-{}.sqlite3",
        ulid::new_ulid()
    ));
    let lib = Library::open(db_path.to_str().unwrap()).unwrap();

    let scan = lib.begin_scan(mediastore("load-test")).unwrap();
    let scan_start = Instant::now();
    for batch in 0..20 {
        let tracks: Vec<ScannedTrack> = (0..500)
            .map(|i| {
                let n = batch * 500 + i;
                let mut t = track(
                    &format!("content://{n}"),
                    &format!("Track {n}"),
                    &format!("Artist {}", n % 200),
                    &format!("Album {}", n % 800),
                    (n % 20) as i64,
                );
                t.mtime = Some(n as i64);
                t
            })
            .collect();
        lib.upsert_batch(&scan, tracks).unwrap();
    }
    let summary = lib.finish_scan(scan).unwrap();
    let scan_elapsed = scan_start.elapsed();
    assert_eq!(summary.added, 10_000);

    let query_start = Instant::now();
    let artists = lib.artists().unwrap();
    let artists_elapsed = query_start.elapsed();

    let album_start = Instant::now();
    let _ = lib.albums(&artists[0].name).unwrap();
    let album_elapsed = album_start.elapsed();

    println!(
        "load test: scan of 10000 tracks (20 batches of 500) took {scan_elapsed:?}; \
         artists() over {} artists took {artists_elapsed:?}; albums() took {album_elapsed:?}",
        artists.len()
    );

    let _ = std::fs::remove_file(&db_path);
    let _ = std::fs::remove_file(db_path.with_extension("sqlite3-wal"));
    let _ = std::fs::remove_file(db_path.with_extension("sqlite3-shm"));
}

#[test]
fn removing_then_rescanning_a_source_relinks_playlist_items_to_the_new_recording() {
    let lib = Library::open(":memory:").unwrap();

    // "Gone" lives alone in its own removable source; "Stays" lives in a
    // separate source that's never touched, so the test can confirm the
    // relink doesn't disturb anything else's position/snapshot.
    let scan_a = lib.begin_scan(mediastore("removable")).unwrap();
    lib.upsert_batch(
        &scan_a,
        vec![track("content://gone", "Gone", "Artist", "Album", 1)],
    )
    .unwrap();
    lib.finish_scan(scan_a).unwrap();

    let scan_b = lib.begin_scan(mediastore("stays")).unwrap();
    lib.upsert_batch(
        &scan_b,
        vec![track("content://stays", "Stays", "Artist", "Album", 2)],
    )
    .unwrap();
    lib.finish_scan(scan_b).unwrap();

    let tracks = lib.tracks("Artist", Some("Album")).unwrap();
    let gone_recording_id = tracks
        .iter()
        .find(|t| t.title == "Gone")
        .unwrap()
        .id
        .clone();
    let stays_recording_id = tracks
        .iter()
        .find(|t| t.title == "Stays")
        .unwrap()
        .id
        .clone();

    let store = SqlitePlaylistStore::new(lib.shared_connection());
    store
        .worktree_replace(vec![gone_recording_id.clone(), stays_recording_id])
        .unwrap();
    let playlist = store
        .create_playlist("p", PlaylistSource::Worktree)
        .unwrap();

    let items_before = store.worktree().unwrap().items;
    assert_eq!(
        items_before
            .iter()
            .map(|i| i.title.as_str())
            .collect::<Vec<_>>(),
        vec!["Gone", "Stays"]
    );
    assert!(items_before.iter().all(|item| item.available));
    let gone_item_id = items_before[0].item_id.clone();

    // Remove the "removable" source: only "Gone" becomes unavailable.
    let removable_source = lib
        .sources()
        .unwrap()
        .into_iter()
        .find(|s| s.root == "removable")
        .unwrap()
        .id;
    lib.remove_source(&removable_source).unwrap();
    let items = store.worktree().unwrap().items;
    assert!(!items[0].available);
    assert!(items[1].available, "Stays was never touched");

    // Re-scan the exact same file back in under a brand new source: a
    // fresh recording_id, but identical normalized title/artist/album and
    // duration within tolerance -- finish_scan should relink the orphaned
    // item to it.
    let scan_c = lib.begin_scan(mediastore("removable-again")).unwrap();
    lib.upsert_batch(
        &scan_c,
        vec![track("content://gone-again", "Gone", "Artist", "Album", 1)],
    )
    .unwrap();
    let summary = lib.finish_scan(scan_c).unwrap();
    assert_eq!(summary.added, 1);
    assert_eq!(
        summary.relinked, 3,
        "worktree_item + playlist_commit_item + playlist_operation \
         (worktree_pending_op was already empty, consumed by create_playlist)"
    );

    let items = store.worktree().unwrap().items;
    assert_eq!(
        items.iter().map(|i| i.title.as_str()).collect::<Vec<_>>(),
        vec!["Gone", "Stays"],
        "positions unchanged"
    );
    assert!(items[0].available, "relinked");
    assert_eq!(items[0].item_id, gone_item_id, "same item, just reattached");
    assert_ne!(
        items[0].recording_id.as_deref(),
        Some(gone_recording_id.as_str()),
        "a genuinely new recording_id, not the deleted original"
    );
    assert!(items[1].available);

    assert_eq!(store.log(&playlist.id).unwrap().len(), 1, "no new commit");
}

#[test]
fn untagged_track_never_relinks() {
    let lib = Library::open(":memory:").unwrap();
    let scan = lib.begin_scan(mediastore("primary")).unwrap();
    let mut untagged = track("content://1", "Mystery", "Artist", "Album", 1);
    untagged.artist = None;
    untagged.album = None;
    lib.upsert_batch(&scan, vec![untagged]).unwrap();
    lib.finish_scan(scan).unwrap();

    let recording_id = lib.tracks("unknown artist", None).unwrap()[0].id.clone();

    let store = SqlitePlaylistStore::new(lib.shared_connection());
    store.worktree_insert(None, vec![recording_id]).unwrap();
    store
        .create_playlist("p", PlaylistSource::Worktree)
        .unwrap();

    let source_id = lib.sources().unwrap()[0].id.clone();
    lib.remove_source(&source_id).unwrap();
    assert!(!store.worktree().unwrap().items[0].available);

    // Re-add an equally untagged track under the same title: without a
    // non-empty artist/album on the item's own snapshot, there is nothing
    // concrete to match against (see relink_orphans_in's doc), so it must
    // never relink, no matter how many times the same untagged title shows
    // up again.
    let scan2 = lib.begin_scan(mediastore("primary-again")).unwrap();
    let mut untagged_again = track("content://1-again", "Mystery", "Artist", "Album", 1);
    untagged_again.artist = None;
    untagged_again.album = None;
    lib.upsert_batch(&scan2, vec![untagged_again]).unwrap();
    let summary = lib.finish_scan(scan2).unwrap();

    assert_eq!(summary.relinked, 0);
    assert!(!store.worktree().unwrap().items[0].available);
}

// --- genres -----------------------------------------------------------------------

fn only_track(lib: &Library) -> TrackRow {
    let mut tracks = lib.tracks("Lia Prado", Some("Mar Aberto")).unwrap();
    assert_eq!(tracks.len(), 1);
    assert_eq!(lib.track(&tracks[0].id).unwrap().unwrap(), tracks[0]);
    tracks.remove(0)
}

fn with_genres(uri: &str, mtime: i64, genres: Option<&[&str]>) -> ScannedTrack {
    let mut farol = track(uri, "Farol", "Lia Prado", "Mar Aberto", 3);
    farol.mtime = Some(mtime);
    farol.genres = genres.map(|genres| genres.iter().map(ToString::to_string).collect());
    farol
}

fn scan(lib: &Library, root: &str, tracks: Vec<ScannedTrack>) {
    let scan = lib.begin_scan(mediastore(root)).unwrap();
    lib.upsert_batch(&scan, tracks).unwrap();
    lib.finish_scan(scan).unwrap();
}

#[test]
fn genres_are_kept_in_order_and_clean() {
    let lib = Library::open(":memory:").unwrap();
    let genres = [" Samba ", "", "MPB", "samba", "Bossa\u{1f}Nova", "  "];
    scan(
        &lib,
        "a",
        vec![with_genres("content://1", 1, Some(&genres))],
    );
    assert_eq!(only_track(&lib).genres, ["Samba", "MPB", "Bossa Nova"]);

    // Not looked at, and then looked at and none.
    scan(&lib, "a", vec![with_genres("content://1", 2, None)]);
    assert_eq!(only_track(&lib).genres.len(), 3);
    scan(&lib, "a", vec![with_genres("content://1", 3, Some(&[]))]);
    assert!(only_track(&lib).genres.is_empty());
}

#[test]
fn genres_come_from_a_second_source_or_from_the_details() {
    let lib = Library::open(":memory:").unwrap();
    scan(&lib, "a", vec![with_genres("content://1", 1, None)]);
    scan(
        &lib,
        "b",
        vec![with_genres("content://2", 1, Some(&["MPB"]))],
    );
    assert_eq!(only_track(&lib).genres, ["MPB"]);

    let source = lib.sources().unwrap()[0].id.clone();
    let file = lib.files_needing_details(&source, 10).unwrap().remove(0);
    assert!(!file.has_details);
    let details = |genres| FileDetails {
        uri: file.uri.clone(),
        size: file.size,
        mtime: file.mtime,
        genres,
        ..FileDetails::default()
    };
    let choro = details(Some(vec!["Choro".to_string()]));
    lib.add_file_details(&source, vec![choro]).unwrap();
    assert_eq!(only_track(&lib).genres, ["Choro"]);
    lib.add_file_details(&source, vec![details(None)]).unwrap();
    assert_eq!(only_track(&lib).genres, ["Choro"]);
}

#[test]
fn genres_leave_with_their_recording() {
    let lib = Library::open(":memory:").unwrap();
    scan(
        &lib,
        "a",
        vec![with_genres("content://1", 1, Some(&["MPB"]))],
    );
    scan(&lib, "a", vec![]);
    let conn = lib.shared_connection();
    let left: i64 = conn
        .lock()
        .unwrap()
        .query_row("SELECT COUNT(*) FROM recording_genre", [], |row| row.get(0))
        .unwrap();
    assert_eq!(left, 0);
}

// --- sources, files and search ------------------------------------------------------

#[test]
fn a_source_can_be_added_without_a_scan() {
    let lib = Library::open(":memory:").unwrap();
    let added = lib.add_source(mediastore("a")).unwrap();
    let again = lib.add_source(mediastore("a")).unwrap();
    assert_eq!((&added.id, added.added_at), (&again.id, again.added_at));
    assert_eq!(lib.sources().unwrap().len(), 1);
    assert_eq!(added.kind, SourceKind::MediaStore);

    // The first scan uses it, and adding it again doesn't disturb a scan.
    let scan = lib.begin_scan(mediastore("a")).unwrap();
    assert_eq!(scan.source_id, added.id);
    lib.add_source(mediastore("a")).unwrap();
    let farol = track("content://1", "Farol", "Lia Prado", "Mar Aberto", 1);
    lib.upsert_batch(&scan, vec![farol]).unwrap();
    assert_eq!(lib.finish_scan(scan).unwrap().added, 1);
}

#[test]
fn files_are_listed_by_source() {
    let lib = Library::open(":memory:").unwrap();
    let mut farol = track("content://2", "Farol", "Lia Prado", "Mar Aberto", 1);
    farol.path = Some("Music/farol.flac".to_string());
    let cais = track("content://1", "Cais", "Lia Prado", "Mar Aberto", 2);
    scan(&lib, "a", vec![farol.clone(), cais]);
    scan(
        &lib,
        "b",
        vec![track("content://3", "Neblina", "Lia Prado", "Serra", 1)],
    );

    let source = lib.sources().unwrap()[0].id.clone();
    let files = lib.files(&source).unwrap();
    let seen: Vec<_> = files
        .iter()
        .map(|f| (f.uri.as_str(), f.title.as_str()))
        .collect();
    assert_eq!(seen, [("content://1", "Cais"), ("content://2", "Farol")]);
    let file = &files[1];
    assert_eq!(file.path, farol.path);
    assert_eq!((file.size, file.mtime), (farol.size, farol.mtime));
    assert_eq!(
        lib.track(&file.recording_id).unwrap().unwrap().title,
        "Farol"
    );
    assert!(lib.files("none").unwrap().is_empty());
}

#[test]
fn search_finds_every_word_anywhere() {
    let lib = Library::open(":memory:").unwrap();
    let mut guest = track("content://4", "Maré", "Zé da Serra", "Reunião", 1);
    guest.album_artist = Some("Vários".to_string());
    scan(
        &lib,
        "a",
        vec![
            track("content://1", "Farol", "O Cais", "Mar Aberto", 2),
            track("content://2", "Âncora", "O Cais", "Mar Aberto", 1),
            track("content://3", "Farol", "Lia Prado", "Serra", 1),
            guest,
        ],
    );
    let search = |query: &str| {
        let result = lib.search(query, 10, 0).unwrap();
        assert_eq!(result.total as usize, result.tracks.len());
        let uris = result
            .tracks
            .into_iter()
            .map(|t| t.uri.replace("content://", ""));
        uris.collect::<Vec<_>>().join(" ")
    };
    assert_eq!(search("farol"), "1 3", "by artist: cais, lia prado");
    assert_eq!(search("  ANCORA "), "2");
    assert_eq!(search("aberto far"), "1", "any order, part of a word");
    assert_eq!(search("o cais"), "2 1", "the article counts here");
    assert_eq!(search("serra"), "3 4");
    assert_eq!(search("varios mare"), "4");
    assert_eq!(search("farolo"), "", "not across two fields");
    assert_eq!(search("%"), "");
    assert_eq!(search("   "), "");

    let page = lib.search("a", 2, 1).unwrap();
    assert_eq!((page.total, page.tracks.len()), (4, 2));
    assert_eq!(page.tracks[0].uri, "content://1");
    assert!(lib.search("a", 2, 9).unwrap().tracks.is_empty());
}
