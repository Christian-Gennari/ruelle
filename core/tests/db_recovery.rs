use ruelle_core::store::RuelleStore;
use ruelle_core::AppState;

fn backup_files(dir: &std::path::Path, db_name: &str) -> Vec<std::path::PathBuf> {
    std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                n != db_name
                    && n.starts_with(db_name)
                    && !n.ends_with("-wal")
                    && !n.ends_with("-shm")
                    && !n.ends_with(".recovery-lock")
            })
        })
        .collect()
}

#[test]
fn damaged_sqlite_file_is_kept_beside_a_fresh_database() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ruelle.db");
    let original = b"this is not a sqlite database at all".to_vec();
    std::fs::write(&db, &original).unwrap();

    let state = AppState::open(&db, 1072, 1448).expect("damaged database must not stop startup");
    assert_eq!(state.books.len(), 0);

    let backups = backup_files(dir.path(), "ruelle.db");
    assert!(!backups.is_empty(), "the damaged database must be kept");
    assert!(
        backups
            .iter()
            .any(|p| std::fs::read(p).unwrap() == original),
        "the original damaged bytes must remain beside the new database"
    );
    state.store.set_kv("fresh", "1").unwrap();
    assert_eq!(
        RuelleStore::open(&db).unwrap().get_kv("fresh").unwrap(),
        Some("1".into())
    );
}

#[test]
fn sqlite_file_with_a_corrupt_page_is_kept_beside_a_fresh_database() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ruelle.db");
    {
        let store = RuelleStore::open(&db).unwrap();
        store.set_kv("saved", "note").unwrap();
    }
    let mut damaged = std::fs::read(&db).unwrap();
    assert!(damaged.len() > 4096);
    for b in damaged.iter_mut().skip(4096) {
        *b = 0xAA;
    }
    std::fs::write(&db, &damaged).unwrap();

    let store = RuelleStore::open(&db).expect("corrupt database must be replaced");
    assert_eq!(store.get_kv("saved").unwrap(), None);
    let backups = backup_files(dir.path(), "ruelle.db");
    assert!(!backups.is_empty());
    assert!(backups.iter().any(|p| std::fs::read(p).unwrap() == damaged));
}

#[test]
fn shell_and_daemon_recovering_together_move_the_damaged_file_once() {
    for _ in 0..10 {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("ruelle.db");
        std::fs::write(&db, b"this is not a sqlite database at all").unwrap();
        let start = std::sync::Barrier::new(4);
        std::thread::scope(|s| {
            for i in 0..4 {
                let (db, start) = (&db, &start);
                s.spawn(move || {
                    start.wait();
                    let store = RuelleStore::open(db).unwrap();
                    store.set_kv(&format!("k{i}"), "1").unwrap();
                });
            }
        });
        assert_eq!(backup_files(dir.path(), "ruelle.db").len(), 1);
        let store = RuelleStore::open(&db).unwrap();
        for i in 0..4 {
            assert_eq!(store.get_kv(&format!("k{i}")).unwrap(), Some("1".into()));
        }
    }
}

#[test]
fn shell_and_daemon_can_upgrade_an_old_database_together() {
    for _ in 0..10 {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("ruelle.db");
        drop(RuelleStore::open(&db).unwrap());
        {
            let conn = rusqlite::Connection::open(&db).unwrap();
            conn.execute_batch(
                "ALTER TABLE books DROP COLUMN work_id;
                 ALTER TABLE books DROP COLUMN has_file;
                 PRAGMA user_version = 1;",
            )
            .unwrap();
        }
        let start = std::sync::Barrier::new(4);
        std::thread::scope(|s| {
            for i in 0..4 {
                let (db, start) = (&db, &start);
                s.spawn(move || {
                    start.wait();
                    let store = RuelleStore::open(db).unwrap();
                    store.set_kv(&format!("k{i}"), "1").unwrap();
                });
            }
        });
        let store = RuelleStore::open(&db).unwrap();
        for i in 0..4 {
            assert_eq!(store.get_kv(&format!("k{i}")).unwrap(), Some("1".into()));
        }
        assert!(backup_files(dir.path(), "ruelle.db").is_empty());
    }
}
