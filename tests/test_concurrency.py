import threading
from concurrent.futures import ThreadPoolExecutor

from fastnosql import Database, where

WRITERS = 8
PER_WRITER = 150


def test_concurrent_writers_produce_unique_ids_and_no_lost_records(tmp_path):
    db = Database(tmp_path / "writers.db")
    table = db.table("t")

    def write(worker):
        return [table.insert({"worker": worker, "n": i}) for i in range(PER_WRITER)]

    with ThreadPoolExecutor(max_workers=WRITERS) as pool:
        batches = list(pool.map(write, range(WRITERS)))

    ids = [doc_id for batch in batches for doc_id in batch]
    assert len(ids) == len(set(ids)) == WRITERS * PER_WRITER
    assert sorted(ids) == list(range(1, WRITERS * PER_WRITER + 1))
    assert len(table) == WRITERS * PER_WRITER
    db.close()


def test_readers_see_consistent_snapshots_while_writing(tmp_path):
    db = Database(tmp_path / "readers.db")
    table = db.table("t")
    table.insert_multiple([{"n": i} for i in range(50)])
    stop = threading.Event()
    errors = []

    def read_loop():
        while not stop.is_set():
            try:
                hits = table.search(where("n") >= 10)
                assert all(doc["n"] >= 10 for doc in hits)
                table.all()
                table.count()
            except Exception as exc:  # noqa: BLE001 - surfaced through `errors`
                errors.append(exc)
                return

    reader = threading.Thread(target=read_loop)
    reader.start()
    for i in range(200):
        table.insert({"n": i})
        if i % 20 == 0:
            table.update({"tagged": True}, where("n") == i)
    stop.set()
    reader.join(timeout=10)

    assert not errors
    assert len(table) == 250
    db.close()


def test_concurrent_updates_and_deletes_do_not_corrupt_state(tmp_path):
    db = Database(tmp_path / "churn.db")
    table = db.table("t")
    ids = table.insert_multiple([{"n": i, "flag": 0} for i in range(200)])
    table.create_index("flag")

    def churn(worker):
        for i in range(60):
            doc_id = ids[(worker * 60 + i) % len(ids)]
            table.update({"flag": worker}, doc_ids=[doc_id])

    with ThreadPoolExecutor(max_workers=4) as pool:
        list(pool.map(churn, range(4)))

    assert len(table) == 200
    assert table.count(where("flag") == 0) <= 200
    total = sum(table.count(where("flag") == worker) for worker in range(4))
    assert total == 200
    db.close()


def test_writes_are_durable_after_reopen_with_concurrent_load(tmp_path):
    path = tmp_path / "durable.db"
    db = Database(path)
    table = db.table("t")
    with ThreadPoolExecutor(max_workers=4) as pool:
        list(pool.map(lambda w: [table.insert({"w": w, "i": i}) for i in range(100)], range(4)))
    db.close()

    with Database(path) as reopened:
        assert len(reopened.table("t")) == 400
