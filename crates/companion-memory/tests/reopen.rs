//! Exercise the public open path against real SQLite files and another connection.
use companion_memory::{Change, Error, Scope, Store};
use rusqlite::Connection;
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;

fn with_file(name: &str, run: impl FnOnce(&Path)) {
    let dir = std::env::temp_dir().join(format!("eva-reopen-{name}-{}", std::process::id()));
    std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let path = dir.join("memory.sqlite");
    let mut store = Store::open(&path).unwrap();
    store.set_paused(true).unwrap();
    drop(store);
    run(&path);
    std::fs::remove_dir_all(dir).unwrap();
}

fn mode(db: &Connection) -> String {
    db.query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn an_unsupported_schema_keeps_its_journal_mode() {
    with_file("future", |path| {
        let db = Connection::open(path).unwrap();
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             UPDATE settings SET value=99 WHERE key='schema';",
        )
        .unwrap();
        assert_eq!(mode(&db), "wal");
        drop(db);
        assert!(matches!(
            Store::open(path),
            Err(Error::Invalid("unsupported memory schema"))
        ));
        assert_eq!(mode(&Connection::open(path).unwrap()), "wal");
    });
}

#[test]
fn blocked_wal_conversion_defers_index_creation_until_retry() {
    with_file("busy", |path| {
        let indexed = |db: &Connection| {
            db.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='entries_scope_expiry')",
                [],
                |row| row.get::<_, bool>(0),
            )
            .unwrap()
        };
        let reader = Connection::open(path).unwrap();
        reader
            .execute_batch(
                "PRAGMA journal_mode=WAL;
             DROP INDEX entries_scope_expiry;
             BEGIN;",
            )
            .unwrap();
        assert!(!indexed(&reader));
        assert!(Store::open(path).is_err());
        reader.execute_batch("COMMIT;").unwrap();
        assert!(!indexed(&reader));
        assert_eq!(mode(&reader), "wal");
        drop(reader);
        assert!(Store::open(path).unwrap().paused());
        let db = Connection::open(path).unwrap();
        assert!(indexed(&db));
        assert_eq!(mode(&db), "delete");
    });
}

#[test]
fn metadata_rechecks_each_persisted_field_including_nullable_expiry() {
    with_file("metadata", |path| {
        let mut store = Store::open(path).unwrap();
        store.set_paused(false).unwrap();
        let review = store
            .propose(Change::Put {
                scope: Scope::Global,
                key: "tone".into(),
                value: "short replies".into(),
                source_event_id: "first".into(),
                expected_revision: None,
                expires_at: None,
            })
            .unwrap();
        let permission = store.approve(review.id, &review.digest).unwrap();
        store.commit(permission, 10).unwrap();
        let writer = Connection::open(path).unwrap();
        for update in [
            "key='style'",
            "source='later'",
            "value='Short replies'",
            "created=11",
            "expires=50",
            "expires=NULL",
        ] {
            let entry = store.get(1).unwrap().unwrap();
            assert!(store.entry_metadata(&entry).unwrap().is_some());
            writer
                .execute(&format!("UPDATE entries SET {update} WHERE id=1"), [])
                .unwrap();
            assert!(store.entry_metadata(&entry).unwrap().is_none(), "{update}");
        }
    });
}
