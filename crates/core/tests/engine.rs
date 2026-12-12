use std::fs::{self, OpenOptions};
use std::io::Write;
use std::sync::Arc;

use fastnosql_core::value::Value;
use fastnosql_core::{crc32::crc32, Database, Error, StorageMode, SyncMode, UpdateTarget};
use serde_json::{json, Value as Json};

fn temp_db(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join("fastnosql-core-tests");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{name}.db"));
    let _ = fs::remove_file(&path);
    let _ = fs::remove_file(dir.join(format!("{name}.db.lock")));
    path
}

fn as_json(document: &Arc<Value>) -> Json {
    document.as_ref().to_json()
}

fn count_with(db: &Database, table: &str, query: Json) -> usize {
    db.search(table, &query).unwrap().len()
}

#[test]
fn crc32_matches_reference_vector() {
    assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    assert_eq!(crc32(b""), 0);
}

#[test]
fn insert_search_update_remove() {
    let path = temp_db("crud");
    let db = Database::open(&path, SyncMode::Batch).unwrap();
    db.create_table("t").unwrap();

    let id = db.insert_json("t", &json!({"name": "ada", "age": 36})).unwrap();
    assert_eq!(id, 1);
    assert_eq!(db.count("t").unwrap(), 1);

    let hits = db.search("t", &json!({"age": {"$gt": 10}})).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(as_json(&hits[0].1)["name"], "ada");

    assert_eq!(
        db.update_json("t", &json!({"age": 37}), &UpdateTarget::Ids(vec![id]))
            .unwrap(),
        1
    );
    assert_eq!(as_json(&db.get("t", id).unwrap().unwrap())["age"], 37);

    assert_eq!(db.remove("t", &UpdateTarget::All).unwrap(), vec![id]);
    assert_eq!(db.count("t").unwrap(), 0);
}

#[test]
fn documents_are_rejected_unless_objects() {
    let path = temp_db("bad-doc");
    let db = Database::open(&path, SyncMode::Off).unwrap();
    db.create_table("t").unwrap();
    assert!(matches!(
        db.insert_json("t", &json!([1, 2])),
        Err(Error::BadDoc(_))
    ));
}

#[test]
fn reopen_restores_documents_indexes_and_ids() {
    let path = temp_db("reopen");
    {
        let db = Database::open(&path, SyncMode::Batch).unwrap();
        db.create_table("t").unwrap();
        db.insert_many_json("t", &[json!({"n": 1}), json!({"n": 2})])
            .unwrap();
        db.create_index("t", "n").unwrap();
        db.remove("t", &UpdateTarget::Ids(vec![1])).unwrap();
    }
    {
        let db = Database::open(&path, SyncMode::Batch).unwrap();
        assert_eq!(db.table_names(), vec!["t".to_string()]);
        assert_eq!(db.index_names("t").unwrap(), vec!["n".to_string()]);
        assert_eq!(db.count("t").unwrap(), 1);
        assert_eq!(count_with(&db, "t", json!({"n": 2})), 1);
        assert_eq!(db.insert_json("t", &json!({"n": 3})).unwrap(), 3);
    }
}

#[test]
fn truncated_tail_is_repaired_and_data_survives() {
    let path = temp_db("torn-tail");
    {
        let db = Database::open(&path, SyncMode::Always).unwrap();
        db.create_table("t").unwrap();
        db.insert_json("t", &json!({"n": 1})).unwrap();
        db.insert_json("t", &json!({"n": 2})).unwrap();
    }
    let intact = fs::metadata(&path).unwrap().len();
    {
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        // Half of a header, as a torn write would leave it.
        file.write_all(&[9u8, 0, 0, 0]).unwrap();
    }
    assert!(fs::metadata(&path).unwrap().len() > intact);

    let db = Database::open(&path, SyncMode::Batch).unwrap();
    assert_eq!(db.count("t").unwrap(), 2);
    assert_eq!(fs::metadata(&path).unwrap().len(), intact);
    db.insert_json("t", &json!({"n": 3})).unwrap();
    drop(db);

    let db = Database::open(&path, SyncMode::Batch).unwrap();
    assert_eq!(db.count("t").unwrap(), 3);
}

#[test]
fn corrupted_crc_stops_replay_at_last_good_record() {
    let path = temp_db("bad-crc");
    {
        let db = Database::open(&path, SyncMode::Always).unwrap();
        db.create_table("t").unwrap();
        db.insert_json("t", &json!({"n": 1})).unwrap();
    }
    let good = fs::metadata(&path).unwrap().len();
    {
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        // Well-formed header with a payload whose CRC cannot match.
        file.write_all(&5u32.to_le_bytes()).unwrap();
        file.write_all(&0xDEAD_BEEFu32.to_le_bytes()).unwrap();
        file.write_all(&[3u8, 1, 0, 9, 9]).unwrap();
    }
    let db = Database::open(&path, SyncMode::Batch).unwrap();
    assert_eq!(db.count("t").unwrap(), 1);
    assert_eq!(fs::metadata(&path).unwrap().len(), good);
}

#[test]
fn compaction_reclaims_space_and_preserves_state() {
    let path = temp_db("compact");
    let db = Database::open(&path, SyncMode::Batch).unwrap();
    db.create_table("t").unwrap();
    let id = db.insert_json("t", &json!({"n": 0})).unwrap();
    for n in 1..=200 {
        db.update_json("t", &json!({"n": n}), &UpdateTarget::Ids(vec![id]))
            .unwrap();
    }
    let before = db.stats().log_bytes;
    db.compact().unwrap();
    let after = db.stats().log_bytes;
    assert!(after * 10 < before, "log should shrink: {before} -> {after}");
    assert_eq!(as_json(&db.get("t", id).unwrap().unwrap())["n"], 200);
    drop(db);

    let db = Database::open(&path, SyncMode::Batch).unwrap();
    assert_eq!(as_json(&db.get("t", id).unwrap().unwrap())["n"], 200);
}

#[test]
fn index_keeps_results_correct_after_updates() {
    let path = temp_db("index-updates");
    let db = Database::open(&path, SyncMode::Batch).unwrap();
    db.create_table("t").unwrap();
    let docs: Vec<Json> = (0..50).map(|n| json!({"n": n, "parity": n % 2})).collect();
    let ids = db.insert_many_json("t", &docs).unwrap();
    db.create_index("t", "n").unwrap();
    for id in &ids {
        db.update_json("t", &json!({"n": 1000}), &UpdateTarget::Ids(vec![*id]))
            .unwrap();
    }
    assert_eq!(db.search("t", &json!({"n": {"$lt": 10}})).unwrap().len(), 0);
    assert_eq!(
        db.search("t", &json!({"n": 1000})).unwrap().len(),
        50,
        "index must follow every update"
    );

    db.drop_index("t", "n").unwrap();
    assert!(db.index_names("t").unwrap().is_empty());
}

#[test]
fn second_handle_on_same_file_is_rejected() {
    let path = temp_db("locked");
    let _db = Database::open(&path, SyncMode::Off).unwrap();
    match Database::open(&path, SyncMode::Off) {
        Err(Error::Locked(_)) => {}
        Err(other) => panic!("expected Locked, got {other:?}"),
        Ok(_) => panic!("expected Locked, got a second handle"),
    }
}

#[test]
fn queries_reject_malformed_input() {
    let path = temp_db("bad-query");
    let db = Database::open(&path, SyncMode::Off).unwrap();
    db.create_table("t").unwrap();
    assert!(matches!(
        db.search("t", &json!({"a": {"$near": 1}})),
        Err(Error::BadQuery(_))
    ));
    assert!(matches!(db.search("t", &json!(42)), Err(Error::BadQuery(_))));
    assert!(matches!(
        db.search("t", &json!({"$and": 1})),
        Err(Error::BadQuery(_))
    ));
}

#[test]
fn query_semantics_cover_missing_and_mixed_types() {
    let path = temp_db("semantics");
    let db = Database::open(&path, SyncMode::Off).unwrap();
    db.create_table("t").unwrap();
    db.insert_many_json(
        "t",
        &[
            json!({"a": 1}),
            json!({"a": "1"}),
            json!({"a": null}),
            json!({"b": true}),
            json!({"a": {"nested": 1}}),
        ],
    )
    .unwrap();

    assert_eq!(count_with(&db, "t", json!({"a": 1})), 1);
    assert_eq!(count_with(&db, "t", json!({"a": {"$ne": 1}})), 4);
    assert_eq!(count_with(&db, "t", json!({"a": {"$exists": false}})), 1);
    assert_eq!(
        count_with(&db, "t", json!({"a": {"$gt": 0}})),
        1,
        "strings must not order against numbers"
    );
    assert_eq!(count_with(&db, "t", json!({"a": {"$in": [1, "1"]}})), 2);
    assert_eq!(count_with(&db, "t", json!({"a": {"nested": 1}})), 1);
    assert_eq!(
        count_with(&db, "t", json!({"$or": [{"b": true}, {"a": null}]})),
        2
    );
    assert_eq!(
        count_with(&db, "t", json!({"$not": {"a": {"$exists": true}}})),
        1
    );
}

#[test]
fn truncate_resets_ids_and_keeps_index_definitions() {
    let path = temp_db("truncate");
    let db = Database::open(&path, SyncMode::Batch).unwrap();
    db.create_table("t").unwrap();
    db.create_index("t", "n").unwrap();
    db.insert_many_json("t", &[json!({"n": 1}), json!({"n": 2})])
        .unwrap();
    db.truncate("t").unwrap();
    assert_eq!(db.count("t").unwrap(), 0);
    assert_eq!(db.index_names("t").unwrap(), vec!["n".to_string()]);
    assert_eq!(db.insert_json("t", &json!({"n": 9})).unwrap(), 1);
    assert_eq!(count_with(&db, "t", json!({"n": 9})), 1);
}

#[test]
fn drop_table_removes_it_from_disk() {
    let path = temp_db("drop-table");
    {
        let db = Database::open(&path, SyncMode::Batch).unwrap();
        db.create_table("a").unwrap();
        db.create_table("b").unwrap();
        db.insert_json("a", &json!({"n": 1})).unwrap();
        db.drop_table("a").unwrap();
    }
    let db = Database::open(&path, SyncMode::Batch).unwrap();
    assert_eq!(db.table_names(), vec!["b".to_string()]);
}

#[test]
fn integers_beyond_f64_precision_compare_exactly() {
    let path = temp_db("big-ints");
    let db = Database::open(&path, SyncMode::Off).unwrap();
    db.create_table("t").unwrap();
    // Consecutive ids above 2^53 collapse to the same f64; they must not compare equal.
    let a = 9_007_199_254_740_992i64; // 2^53
    let b = a + 1;
    let c = i64::MAX;
    db.insert_many_json("t", &[json!({"id": a}), json!({"id": b}), json!({"id": c})])
        .unwrap();

    assert_eq!(count_with(&db, "t", json!({"id": b})), 1);
    assert_eq!(count_with(&db, "t", json!({"id": {"$gt": a}})), 2);
    assert_eq!(count_with(&db, "t", json!({"id": {"$gte": c}})), 1);

    db.create_index("t", "id").unwrap();
    assert_eq!(count_with(&db, "t", json!({"id": b})), 1);
    assert_eq!(count_with(&db, "t", json!({"id": {"$gt": a}})), 2);
    assert_eq!(count_with(&db, "t", json!({"id": {"$gte": c}})), 1);
    assert_eq!(count_with(&db, "t", json!({"id": {"$lt": b}})), 1);
}

#[test]
fn upsert_reports_insert_then_update() {
    let path = temp_db("upsert");
    let db = Database::open(&path, SyncMode::Off).unwrap();
    db.create_table("t").unwrap();
    let (id, inserted) = db
        .upsert_json("t", &json!({"k": 1}), &json!({"k": 1}))
        .unwrap();
    assert!(inserted);
    let (same_id, inserted) = db
        .upsert_json("t", &json!({"k": 2}), &json!({"k": 1}))
        .unwrap();
    assert_eq!(same_id, id);
    assert!(!inserted);
    assert_eq!(as_json(&db.get("t", id).unwrap().unwrap())["k"], 2);
}

#[test]
fn field_names_are_shared_between_documents() {
    let path = temp_db("interning");
    let db = Database::open(&path, SyncMode::Off).unwrap();
    db.create_table("t").unwrap();
    db.insert_many_json(
        "t",
        &[
            json!({"shared": 1, "other": 2}),
            json!({"shared": 3, "other": 4}),
        ],
    )
    .unwrap();
    // Only field names are interned, and only once each — not per document.
    let distinct = db.interner().read().map(|v| v.distinct_names()).unwrap_or(0);
    assert_eq!(distinct, 2, "two distinct field names for two documents");
}

#[test]
fn capacity_limit_rejects_writes_atomically() {    let path = temp_db("capacity");
    let db = Database::open_with(&path, SyncMode::Off, Some(3)).unwrap();
    db.create_table("t").unwrap();
    db.insert_many_json("t", &[json!({"n": 1}), json!({"n": 2})])
        .unwrap();
    match db.insert_many_json("t", &[json!({"n": 3}), json!({"n": 4})]) {
        Err(Error::Capacity(_)) => {}
        other => panic!("expected Capacity, got {other:?}"),
    }
    assert_eq!(
        db.count("t").unwrap(),
        2,
        "rejected batch must not partially apply"
    );
    assert_eq!(db.insert_json("t", &json!({"n": 3})).unwrap(), 3);
}

#[test]
fn disk_mode_serves_queries_and_survives_rewrite() {
    let path = temp_db("disk-mode");
    {
        let db = Database::open_mode(&path, SyncMode::Batch, None, StorageMode::Disk).unwrap();
        db.create_table("t").unwrap();
        db.insert_many_json("t", &[json!({"n": 1}), json!({"n": 2}), json!({"n": 3})])
            .unwrap();
        assert_eq!(db.count("t").unwrap(), 3);
        assert_eq!(as_json(&db.get("t", 2).unwrap().unwrap())["n"], 2);
        assert_eq!(count_with(&db, "t", json!({"n": {"$gt": 1}})), 2);

        db.create_index("t", "n").unwrap();
        assert_eq!(count_with(&db, "t", json!({"n": 3})), 1);

        db.update_json("t", &json!({"flag": true}), &UpdateTarget::Ids(vec![1]))
            .unwrap();
        assert_eq!(as_json(&db.get("t", 1).unwrap().unwrap())["flag"], true);
        assert_eq!(db.remove("t", &UpdateTarget::Ids(vec![2])).unwrap(), vec![2]);
        assert_eq!(db.count("t").unwrap(), 2);
        assert_eq!(db.mode(), StorageMode::Disk);
    }
    {
        // Reopen: locations are rebuilt from the log, no documents decoded at open.
        let db = Database::open_mode(&path, SyncMode::Batch, None, StorageMode::Disk).unwrap();
        assert_eq!(db.count("t").unwrap(), 2);
        assert_eq!(count_with(&db, "t", json!({"n": 3})), 1);
        assert_eq!(db.index_names("t").unwrap(), vec!["n".to_string()]);

        // Compaction renumbers offsets; queries must keep working afterwards.
        db.compact().unwrap();
        assert_eq!(count_with(&db, "t", json!({"n": 3})), 1);
        assert_eq!(db.insert_json("t", &json!({"n": 9})).unwrap(), 4);
        assert_eq!(count_with(&db, "t", json!({"n": 9})), 1);
    }
    // Same on-disk format: a memory-mode handle reads what disk mode wrote.
    let db = Database::open(&path, SyncMode::Batch).unwrap();
    assert_eq!(db.count("t").unwrap(), 3);
}
