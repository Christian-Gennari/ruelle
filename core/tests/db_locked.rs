use ruelle_core::store::RuelleStore;
use std::time::Duration;

#[test]
fn briefly_locked_database_is_waited_for_instead_of_failing_startup() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("ruelle.db");
    {
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE placeholder(x INTEGER); INSERT INTO placeholder VALUES (1);",
        )
        .unwrap();
    }

    let locker = rusqlite::Connection::open(&db).unwrap();
    locker.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let releaser = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(250));
        locker.execute_batch("ROLLBACK").unwrap();
    });

    let store = RuelleStore::open(&db);
    releaser.join().unwrap();
    let store = store.expect("opening must wait for a short database lock");
    store.set_kv("ok", "1").unwrap();
    assert_eq!(store.get_kv("ok").unwrap().as_deref(), Some("1"));
}
