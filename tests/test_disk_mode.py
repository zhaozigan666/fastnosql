"""Disk mode: same API, documents decoded on demand instead of held resident."""

import json

import pytest

from fastnosql import Database, where

DOCS = [{"n": i, "group": i % 5, "nested": {"k": i % 3}} for i in range(300)]


def open_disk(path, **kwargs):
    return Database(path, mode="disk", **kwargs)


def test_mode_is_exposed_and_default_is_memory(tmp_path):
    with Database(tmp_path / "mem.db") as db:
        assert db.mode == "memory"
    with open_disk(tmp_path / "disk.db") as db:
        assert db.mode == "disk"


def test_full_api_works_in_disk_mode(tmp_path):
    with open_disk(tmp_path / "api.db") as db:
        table = db.table("t")
        ids = table.insert_multiple(DOCS)
        assert ids == list(range(1, 301))
        assert len(table) == 300

        assert table.get(doc_id=7)["n"] == 6
        assert [doc["n"] for doc in table.search(where("n") < 3)] == [0, 1, 2]
        assert table.count({"group": 2}) == 60
        assert len(json.loads(table.search_json(where("group") == 4))) == 60

        table.update({"seen": True}, where("group") == 0)
        assert table.count(where("seen") == True) == 60  # noqa: E712

        assert table.remove(where("n") < 10) == list(range(1, 11))
        assert len(table) == 290

        table.truncate()
        assert len(table) == 0
        assert table.insert({"n": 1}) == 1


def test_indexes_work_in_disk_mode(tmp_path):
    with open_disk(tmp_path / "idx.db") as db:
        table = db.table("t")
        table.insert_multiple(DOCS)
        table.create_index("group")
        assert [i.path for i in table.indexes()] == ["group"]
        assert table.count(where("group") == 3) == 60
        assert len(table.search({"group": {"$gte": 3}})) == 120
        table.drop_index("group")
        assert table.indexes() == []


def test_disk_mode_survives_reopen_and_compaction(tmp_path):
    path = tmp_path / "reopen.db"
    with open_disk(path) as db:
        table = db.table("t")
        table.insert_multiple(DOCS)
        table.create_index("n")
        table.update({"flag": 1}, where("n") < 50)
    with open_disk(path) as db:
        table = db.table("t")
        assert len(table) == 300
        assert table.count(where("flag") == 1) == 50
        assert table.indexes()[0].path == "n"
        db.compact()
        assert len(table) == 300
        assert table.count(where("flag") == 1) == 50
        assert table.insert({"n": 999}) == 301


def test_modes_share_the_same_file_format(tmp_path):
    path = tmp_path / "shared.db"
    with open_disk(path) as db:
        db.table("t").insert_multiple(DOCS[:20])
    with Database(path) as db:
        assert len(db.table("t")) == 20
        db.table("t").insert({"n": 100})
    with open_disk(path) as db:
        assert len(db.table("t")) == 21
        assert db.table("t").search(where("n") == 100)


def test_streaming_and_capacity_in_disk_mode(tmp_path):
    with open_disk(tmp_path / "stream.db", max_docs=50) as db:
        table = db.table("t")
        table.insert_multiple(DOCS[:40])
        assert [doc["n"] for doc in table.iter_docs(page=7)] == list(range(40))
        with pytest.raises(MemoryError):
            table.insert_multiple(DOCS[40:60])
        assert len(table) == 40


def test_python_predicates_work_in_disk_mode(tmp_path):
    with open_disk(tmp_path / "py.db") as db:
        table = db.table("t")
        table.insert_multiple(DOCS[:30])
        assert table.count(where("n").test(lambda v: v % 2 == 0)) == 15
        assert table.count(~where("nested.k").exists()) == 0


def test_cache_miss_still_reads_every_document(tmp_path):
    # The document cache holds ~1024 entries; anything beyond it must be decoded
    # from the log rather than silently dropped.
    with open_disk(tmp_path / "miss.db") as db:
        table = db.table("t")
        docs = [{"n": i} for i in range(2000)]
        table.insert_multiple(docs)
        assert len(table.all()) == 2000
        assert [table.get(doc_id=i)["n"] for i in (1, 500, 1024, 1025, 1999, 2000)] == [
            0,
            499,
            1023,
            1024,
            1998,
            1999,
        ]
        assert table.search_ids(where("n") == 1500) == [1501]
        assert table.count(where("n") < 10) == 10


def test_disk_and_memory_agree_on_a_large_table(tmp_path):
    docs = [{"n": i, "g": i % 7} for i in range(1500)]
    with Database(tmp_path / "mem.db") as memory:
        memory.table("t").insert_multiple(docs)
        expected_all = [dict(d) for d in memory.table("t").all()]
        expected_hits = memory.table("t").search_ids(where("g") == 3)

    with open_disk(tmp_path / "disk.db") as disk:
        table = disk.table("t")
        table.insert_multiple(docs)
        assert [dict(d) for d in table.all()] == expected_all
        assert table.search_ids(where("g") == 3) == expected_hits


def test_unknown_mode_is_rejected(tmp_path):
    with pytest.raises(ValueError):
        Database(tmp_path / "bad.db", mode="mmap")
