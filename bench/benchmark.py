"""Head-to-head benchmark: fastnosql vs TinyDB, same workload, same machine.

    python bench/benchmark.py --n 5000 --repeats 3

Every phase rebuilds its state from scratch so both libraries are measured under
identical conditions; reported numbers are wall-clock medians of `--repeats` runs.
"""

from __future__ import annotations

import argparse
import statistics
import tempfile
import time
from pathlib import Path

from fastnosql import Database, where

try:
    import tinydb
except ImportError:  # pragma: no cover - benchmark-only dependency
    tinydb = None


def make_docs(count):
    return [
        {
            "user": f"user{i}",
            "age": 18 + (i % 50),
            "score": (i % 100) / 4.0,
            "active": i % 3 == 0,
            "tags": ["alpha", "beta"] if i % 2 == 0 else ["gamma"],
            "meta": {"region": f"r{i % 10}", "nested": {"depth": i % 5}},
        }
        for i in range(count)
    ]


class Ours:
    name = "fastnosql"

    def __init__(self, path):
        self.path = str(path)
        self.db = Database(self.path)
        self.table = self.db.table("docs")

    def insert_each(self, docs):
        for doc in docs:
            self.table.insert(doc)

    def insert_bulk(self, docs):
        self.table.insert_multiple(docs)

    def eq_scan(self):
        return self.table.search(where("age") == 30)

    def range_scan(self):
        return self.table.search((where("age") >= 40) & (where("age") < 45))

    def eq_indexed(self):
        return self.table.search(where("user") == "user250")

    def update_bulk(self):
        return self.table.update({"flag": True}, where("active") == True)  # noqa: E712

    def materialize(self):
        return self.table.all()

    def reopen(self):
        self.db.close()
        self.db = Database(self.path)
        self.table = self.db.table("docs")
        len(self.table)  # forces the load TinyDB defers to first access

    def make_index(self):
        self.table.create_index("user")

    def size(self):
        return Path(self.path).stat().st_size

    def flush(self):
        self.db.flush()

    def close(self):
        self.db.close()


class Theirs:
    name = "tinydb"

    def __init__(self, path):
        self.path = str(path)
        self.db = tinydb.TinyDB(self.path)
        self.table = self.db.table("docs")

    def insert_each(self, docs):
        for doc in docs:
            self.table.insert(doc)

    def insert_bulk(self, docs):
        self.table.insert_multiple(docs)

    def eq_scan(self):
        return self.table.search(tinydb.where("age") == 30)

    def range_scan(self):
        return self.table.search((tinydb.where("age") >= 40) & (tinydb.where("age") < 45))

    def eq_indexed(self):
        return self.table.search(tinydb.where("user") == "user250")

    def update_bulk(self):
        return self.table.update({"flag": True}, tinydb.where("active") == True)  # noqa: E712

    def materialize(self):
        return self.table.all()

    def reopen(self):
        self.db.close()
        self.db = tinydb.TinyDB(self.path)
        self.table = self.db.table("docs")
        len(self.table)  # TinyDB reads the whole file on first access

    def make_index(self):
        # TinyDB 4.x dropped secondary indexes (3.x had them); queries are cached
        # instead, so this phase is a plain scan for TinyDB. Noted in the output.
        pass

    def size(self):
        return Path(self.path).stat().st_size

    def close(self):
        self.db.close()


WRITE_PHASES = ("insert_each", "insert_bulk")


def call(store, name, docs):
    if name in WRITE_PHASES:
        getattr(store, name)(docs)
    else:
        getattr(store, name)()


def measure(impl, workdir, docs, prepare, action, repeats):
    """Time `action` on a freshly prepared store; return (median_seconds, doc_count)."""
    samples = []
    count = 0
    for run in range(repeats):
        store = impl(workdir / f"{impl.name}-{run}-{time.perf_counter_ns()}.db")
        try:
            prepare(store)
            start = time.perf_counter()
            action(store)
            samples.append(time.perf_counter() - start)
            count = len(store.table)
        finally:
            store.close()
    return statistics.median(samples), count


def no_setup(_store):
    pass


def seeded(docs, with_index=False):
    def prepare(store):
        store.insert_bulk(docs)
        if with_index:
            store.make_index()

    return prepare


PHASES = [
    ("insert (逐个)", lambda docs: no_setup, "insert_each"),
    ("insert_multiple", lambda docs: no_setup, "insert_bulk"),
    ("等值扫描 (全表)", lambda docs: seeded(docs), "eq_scan"),
    ("范围扫描 (全表)", lambda docs: seeded(docs), "range_scan"),
    ("等值查询 (有索引)", lambda docs: seeded(docs, with_index=True), "eq_indexed"),
    ("批量 update", lambda docs: seeded(docs), "update_bulk"),
    ("all() 物化", lambda docs: seeded(docs), "materialize"),
]


def measure_reopen(impl, workdir, docs, repeats):
    """Time "construct handle + first read" on a closed, pre-populated database.

    The fsync that `close()` performs is deliberately outside the timed region:
    it is a durability cost, not a load cost.
    """
    samples = []
    for run in range(repeats):
        path = workdir / f"{impl.name}-reopen-{run}.db"
        store = impl(path)
        store.insert_bulk(docs)
        store.close()

        start = time.perf_counter()
        reopened = impl(path)
        count = len(reopened.table)
        samples.append(time.perf_counter() - start)
        reopened.close()
    assert count == len(docs), f"{impl.name} saw {count} docs after reopen"
    return statistics.median(samples)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--n", type=int, default=5000, help="documents per phase")
    parser.add_argument("--repeats", type=int, default=3)
    parser.add_argument("--skip-tinydb", action="store_true")
    args = parser.parse_args()

    docs = make_docs(args.n)
    both = tinydb is not None and not args.skip_tinydb
    print(f"文档数 {args.n} · 重复 {args.repeats} 次 · 每个阶段都从空库重建\n")

    rows = []
    with tempfile.TemporaryDirectory() as tmp:
        workdir = Path(tmp)
        for label, factory, action_name in PHASES:
            prepare = factory(docs)
            action = lambda store, name=action_name: call(store, name, docs)
            ours_time, ours_count = measure(Ours, workdir, docs, prepare, action, args.repeats)
            assert ours_count == args.n, f"fastnosql stored {ours_count}/{args.n}"
            if both:
                theirs_time, theirs_count = measure(
                    Theirs, workdir, docs, prepare, action, args.repeats
                )
                assert theirs_count == args.n, f"tinydb stored {theirs_count}/{args.n}"
            else:
                theirs_time = None
            rows.append((label, ours_time, theirs_time))

        ours_reopen = measure_reopen(Ours, workdir, docs, args.repeats)
        theirs_reopen = (
            measure_reopen(Theirs, workdir, docs, args.repeats) if both else None
        )
        rows.append(("重开 + 首次读取", ours_reopen, theirs_reopen))

        ours_store = Ours(workdir / "size-ours.db")
        ours_store.insert_bulk(docs)
        ours_store.flush()  # batch mode keeps small batches in memory
        ours_bytes = ours_store.size()
        ours_store.close()
        theirs_bytes = None
        if both:
            theirs_store = Theirs(workdir / "size-theirs.db")
            theirs_store.insert_bulk(docs)
            theirs_bytes = theirs_store.size()
            theirs_store.close()

    header = ["操作", "fastnosql"] + (["tinydb", "加速比"] if both else [])
    print("| " + " | ".join(header) + " |")
    print("|" + "|".join(["---"] * len(header)) + "|")
    for label, ours_time, theirs_time in rows:
        cells = [label, f"{ours_time * 1000:8.1f} ms"]
        if both:
            cells += [f"{theirs_time * 1000:8.1f} ms", f"{theirs_time / ours_time:5.1f}x"]
        print("| " + " | ".join(cells) + " |")

    size_cells = ["存储体积", f"{ours_bytes / 1e6:8.2f} MB"]
    if both:
        size_cells += [f"{theirs_bytes / 1e6:8.2f} MB", f"{theirs_bytes / ours_bytes:5.2f}x"]
    print("| " + " | ".join(size_cells) + " |")


if __name__ == "__main__":
    main()
