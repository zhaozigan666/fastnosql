import os
import subprocess
import sys

import pytest

from fastnosql import Database, where


def test_reopen_keeps_documents_and_id_sequence(tmp_path):
    path = tmp_path / "keep.db"
    with Database(path) as db:
        table = db.table("t")
        table.insert_multiple([{"n": 1}, {"n": 2}])
        table.remove(where("n") == 1)

    with Database(path) as db:
        table = db.table("t")
        assert table.all() == [{"n": 2}]
        assert table.insert({"n": 3}) == 3


def test_index_survives_reopen(tmp_path):
    path = tmp_path / "index.db"
    with Database(path) as db:
        table = db.table("t")
        table.insert_multiple([{"n": 1}, {"n": 2}, {"n": 3}])
        table.create_index("n")

    with Database(path) as db:
        table = db.table("t")
        assert [index.path for index in table.indexes()] == ["n"]
        assert [doc["n"] for doc in table.search(where("n") >= 2)] == [2, 3]


def test_torn_tail_is_repaired_and_truncated(tmp_path):
    path = tmp_path / "torn.db"
    with Database(path, sync="always") as db:
        db.table("t").insert_multiple([{"n": 1}, {"n": 2}])

    intact = path.stat().st_size
    with open(path, "ab") as handle:
        handle.write(b"\x09\x00\x00\x00")  # half a frame header

    with Database(path) as db:
        assert len(db.table("t")) == 2
    assert path.stat().st_size == intact


def test_garbage_tail_does_not_lose_committed_records(tmp_path):
    path = tmp_path / "garbage.db"
    with Database(path, sync="always") as db:
        db.table("t").insert({"n": 1})
    with open(path, "ab") as handle:
        handle.write(b"\xff" * 64)

    with Database(path) as db:
        assert db.table("t").all() == [{"n": 1}]
        db.table("t").insert({"n": 2})
    with Database(path) as db:
        assert [doc["n"] for doc in db.table("t")] == [1, 2]


def test_compaction_shrinks_file_and_keeps_data(tmp_path):
    path = tmp_path / "compact.db"
    with Database(path) as db:
        table = db.table("t")
        doc_id = table.insert({"n": 0})
        for n in range(1, 301):
            table.update({"n": n}, doc_ids=[doc_id])
        before = db.stats()["log_bytes"]
        db.compact()
        after = db.stats()["log_bytes"]

    assert after * 10 < before
    assert path.stat().st_size == after
    with Database(path) as db:
        assert db.table("t").get(doc_id=doc_id)["n"] == 300


@pytest.mark.parametrize("sync", ["always", "batch", "off"])
def test_all_sync_modes_persist_on_close(tmp_path, sync):
    path = tmp_path / f"{sync}.db"
    with Database(path, sync=sync) as db:
        db.table("t").insert({"n": 1})
    with Database(path) as db:
        assert len(db.table("t")) == 1


def test_close_releases_the_file_lock(tmp_path):
    path = tmp_path / "reopen.db"
    db = Database(path)
    db.table("t").insert({"n": 1})
    db.close()
    assert db.closed
    with Database(path) as again:
        assert len(again.table("t")) == 1


def test_operations_after_close_raise(tmp_path):
    path = tmp_path / "closed.db"
    db = Database(path)
    table = db.table("t")
    db.close()
    with pytest.raises(RuntimeError):
        table.insert({"n": 1})
    with pytest.raises(RuntimeError):
        db.table("t")


def test_second_process_cannot_open_a_locked_database(tmp_path):
    path = tmp_path / "cross.db"
    with Database(path) as db:
        db.table("t").insert({"n": 1})
        script = (
            "import sys\n"
            "from fastnosql import Database\n"
            "try:\n"
            "    Database(sys.argv[1])\n"
            "except RuntimeError as exc:\n"
            "    print('LOCKED' if 'locked' in str(exc) else f'OTHER: {exc}')\n"
            "    raise SystemExit(0)\n"
            "print('OPENED')\n"
            "raise SystemExit(1)\n"
        )
        result = subprocess.run(
            [sys.executable, "-c", script, str(path)],
            capture_output=True,
            text=True,
            cwd=str(tmp_path),
        )
    assert result.returncode == 0, result.stderr
    assert result.stdout.strip() == "LOCKED"


def test_parent_process_can_open_after_child_exits(tmp_path):
    path = tmp_path / "handoff.db"
    script = (
        "import sys\n"
        "from fastnosql import Database\n"
        "with Database(sys.argv[1]) as db:\n"
        "    db.table('t').insert({'writer': 'child'})\n"
    )
    subprocess.run([sys.executable, "-c", script, str(path)], check=True, cwd=str(tmp_path))
    with Database(path) as db:
        assert db.table("t").all() == [{"writer": "child"}]


def test_lock_file_sits_next_to_database(tmp_path):
    path = tmp_path / "sibling.db"
    with Database(path):
        pass
    assert os.path.exists(str(path) + ".lock")
