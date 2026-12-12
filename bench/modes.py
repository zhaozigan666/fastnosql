"""Compare the two storage modes at one document count.

    python bench/modes.py --n 50000
    python bench/modes.py --n 200000 --mode memory

Each mode runs in its own subprocess so the resident-set numbers are not polluted
by the previous run's allocator state.
"""

from __future__ import annotations

import argparse
import ctypes
import json
import os
import subprocess
import sys
import tempfile
import time
from ctypes import wintypes

from fastnosql import Database, where

BATCH = 1000
COLUMNS = (
    "mode",
    "RAM+MB",
    "B/doc",
    "含索引MB",
    "insert",
    "全表扫描",
    "all()",
    "重开",
    "建索引",
    "索引查询",
    "磁盘MB",
)


class _ProcessMemoryCounters(ctypes.Structure):
    _fields_ = [
        ("cb", wintypes.DWORD),
        ("PageFaultCount", wintypes.DWORD),
        ("PeakWorkingSetSize", ctypes.c_size_t),
        ("WorkingSetSize", ctypes.c_size_t),
        ("QuotaPeakPagedPoolUsage", ctypes.c_size_t),
        ("QuotaPagedPoolUsage", ctypes.c_size_t),
        ("QuotaPeakNonPagedPoolUsage", ctypes.c_size_t),
        ("QuotaNonPagedPoolUsage", ctypes.c_size_t),
        ("PagefileUsage", ctypes.c_size_t),
        ("PeakPagefileUsage", ctypes.c_size_t),
    ]


def rss_mb():
    if sys.platform != "win32":
        return 0.0
    counters = _ProcessMemoryCounters()
    counters.cb = ctypes.sizeof(_ProcessMemoryCounters)
    psapi = ctypes.WinDLL("psapi.dll")
    kernel32 = ctypes.WinDLL("kernel32.dll")
    kernel32.GetCurrentProcess.restype = ctypes.c_void_p
    psapi.GetProcessMemoryInfo.argtypes = [
        ctypes.c_void_p,
        ctypes.POINTER(_ProcessMemoryCounters),
        wintypes.DWORD,
    ]
    psapi.GetProcessMemoryInfo(
        kernel32.GetCurrentProcess(), ctypes.byref(counters), counters.cb
    )
    return counters.WorkingSetSize / 1e6


def make_chunk(start, size):
    return [
        {
            "user": f"user{(start + k) % 5000}",
            "age": 18 + ((start + k) % 50),
            "score": ((start + k) % 100) / 4.0,
            "active": (start + k) % 3 == 0,
            "meta": {"region": f"r{(start + k) % 10}", "nested": {"depth": (start + k) % 5}},
        }
        for k in range(size)
    ]


def measure(mode, n):
    path = os.path.join(tempfile.mkdtemp(), f"{mode}.db")
    base = rss_mb()
    db = Database(path, mode=mode)
    table = db.table("docs")
    base = rss_mb()

    start = time.perf_counter()
    for offset in range(0, n, BATCH):
        table.insert_multiple(make_chunk(offset, min(BATCH, n - offset)))
    insert_ms = (time.perf_counter() - start) * 1000
    loaded = rss_mb()

    start = time.perf_counter()
    assert len(table.search(where("age") == 30)) == n // 50
    scan_ms = (time.perf_counter() - start) * 1000

    start = time.perf_counter()
    assert len(table.all()) == n
    all_ms = (time.perf_counter() - start) * 1000

    db.close()
    size = os.path.getsize(path)

    start = time.perf_counter()
    reopened = Database(path, mode=mode)
    assert len(reopened.table("docs")) == n
    reopen_ms = (time.perf_counter() - start) * 1000

    start = time.perf_counter()
    reopened.table("docs").create_index("user")
    index_ms = (time.perf_counter() - start) * 1000
    indexed = rss_mb()

    start = time.perf_counter()
    assert len(reopened.table("docs").search(where("user") == "user250")) == n // 5000
    query_ms = (time.perf_counter() - start) * 1000
    reopened.close()

    return {
        "RAM+MB": loaded - base,
        "B/doc": (loaded - base) * 1e6 / n,
        "含索引MB": indexed - base,
        "insert": insert_ms,
        "全表扫描": scan_ms,
        "all()": all_ms,
        "重开": reopen_ms,
        "建索引": index_ms,
        "索引查询": query_ms,
        "磁盘MB": size / 1e6,
    }


def run_child(mode, n):
    result = subprocess.run(
        [sys.executable, __file__, "--n", str(n), "--mode", mode, "--child"],
        capture_output=True,
        text=True,
    )
    if result.returncode != 0:
        raise RuntimeError(result.stderr.strip() or "child measurement failed")
    return json.loads(result.stdout)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--n", type=int, default=50000)
    parser.add_argument("--mode", choices=["memory", "disk"])
    parser.add_argument("--child", action="store_true", help=argparse.SUPPRESS)
    args = parser.parse_args()

    if args.child:
        print(json.dumps(measure(args.mode, args.n)))
        return

    modes = [args.mode] if args.mode else ["memory", "disk"]
    rows = [(mode, run_child(mode, args.n)) for mode in modes]
    print(f"{args.n} 文档\n")
    print("| " + " | ".join(COLUMNS) + " |")
    print("|" + "|".join(["---"] * len(COLUMNS)) + "|")
    for mode, data in rows:
        cells = [mode]
        for column in COLUMNS[1:]:
            value = data[column]
            digits = 3 if column == "索引查询" else (0 if column in ("B/doc", "insert", "all()", "重开", "建索引") else 1)
            cells.append(f"{value:.{digits}f}")
        print("| " + " | ".join(cells) + " |")


if __name__ == "__main__":
    main()
