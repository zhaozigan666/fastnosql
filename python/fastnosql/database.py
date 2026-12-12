"""TinyDB-shaped façade over the Rust engine."""

from __future__ import annotations

from . import _fastnosql
from .queries import compile_query


class Document(dict):
    """A stored document. Behaves as a plain dict, plus ``doc_id``."""

    __slots__ = ("doc_id",)

    def __init__(self, doc_id, data):
        super().__init__(data)
        self.doc_id = doc_id

    def __repr__(self):
        return f"Document({self.doc_id}, {dict.__repr__(self)})"

    def __reduce__(self):
        return (Document, (self.doc_id, dict(self)))


class Index:
    """Handle for an index that exists on a table.

    Unlike TinyDB, an ``Index`` is not directly comparable — write queries with
    ``where("field")`` or a dict instead, e.g. ``table.search(where("age") > 30)``.
    """

    __slots__ = ("table", "path")

    def __init__(self, table, path):
        self.table = table
        self.path = path

    def drop(self):
        self.table.drop_index(self.path)

    def __repr__(self):
        return f"Index({self.table.name!r}, {self.path!r})"


class Table:
    def __init__(self, database, name):
        self._database = database
        self._name = name
        self._core = database._table_core(name)

    # -- metadata -------------------------------------------------------
    @property
    def name(self):
        return self._name

    @property
    def doc_ids(self):
        return [doc_id for doc_id, _ in self._require_core().all()]

    def info(self):
        return self._require_core().info()

    # -- writing --------------------------------------------------------
    def insert(self, document):
        if not isinstance(document, dict):
            raise TypeError("insert() expects a dict")
        return self._require_core().insert(document)

    def insert_multiple(self, documents):
        return self._require_core().insert_multiple(list(documents))

    def update(self, fields, cond=None, doc_ids=None):
        if not isinstance(fields, dict):
            raise TypeError("update() expects a dict of fields")
        core = self._require_core()
        ir, py = compile_query(cond)
        if py is not None:
            target = doc_ids if doc_ids is not None else self.search_ids(cond)
            return core.update(fields, None, list(target))
        return core.update(fields, ir if cond is not None else None, doc_ids)

    def upsert(self, document, cond):
        if not isinstance(document, dict):
            raise TypeError("upsert() expects a dict")
        core = self._require_core()
        ir, py = compile_query(cond)
        if py is not None:
            matches = self.search(cond)
            if matches:
                self.update(document, doc_ids=[matches[0].doc_id])
                return matches[0].doc_id
            # The predicate matched nothing: insert. Routing this through
            # core.upsert with an empty query would patch the first document.
            return core.insert(document)
        return core.upsert(document, ir)[0]

    def remove(self, cond=None, doc_ids=None):
        core = self._require_core()
        ir, py = compile_query(cond)
        if py is not None:
            target = doc_ids if doc_ids is not None else self.search_ids(cond)
            return core.remove(None, list(target))
        return core.remove(ir if cond is not None else None, doc_ids)

    def truncate(self):
        self._require_core().truncate()

    # -- reading --------------------------------------------------------
    def all(self):
        return [Document(doc_id, doc) for doc_id, doc in self._require_core().all()]

    def search(self, cond):
        ir, py = compile_query(cond)
        rows = self._require_core().search(ir)
        if py is None:
            return [Document(doc_id, doc) for doc_id, doc in rows]
        return [Document(doc_id, doc) for doc_id, doc in rows if py(doc)]

    def search_ids(self, cond):
        ir, py = compile_query(cond)
        core = self._require_core()
        if py is None:
            return core.search_ids(ir)
        return [doc_id for doc_id, doc in core.search(ir) if py(doc)]

    def all_ids(self):
        """All document ids in ascending order, without loading documents."""
        return self._require_core().all_ids()

    def get_many(self, ids):
        """Fetch several documents by id; ids that no longer exist are skipped.

        Ids are unsigned 64-bit on the engine side, so anything below 1 cannot
        name a document: it is filtered here instead of reaching Rust, where the
        conversion would raise ``OverflowError`` rather than simply miss.
        """
        core = self._require_core()
        wanted = []
        for doc_id in ids:
            if isinstance(doc_id, int) and not isinstance(doc_id, bool) and doc_id >= 1:
                wanted.append(doc_id)
        if not wanted:
            return []
        return [Document(doc_id, doc) for doc_id, doc in core.get_many(wanted)]

    def iter_docs(self, cond=None, page=512, ids=None):
        """Yield matching documents in id order, holding only `page` of them at a time.

        Unlike `search()`/`all()` this never builds the whole result set, so peak
        memory stays at O(page) instead of O(matches).
        """
        if page < 1:
            raise ValueError("page must be >= 1")
        core = self._require_core()
        doc_ids = ids if ids is not None else (
            core.all_ids() if cond is None else self.search_ids(cond)
        )
        for start in range(0, len(doc_ids), page):
            chunk = doc_ids[start : start + page]
            for doc_id, doc in core.get_many(chunk):
                yield Document(doc_id, doc)

    def search_json(self, cond=None):
        """Matching documents as a JSON array string, skipping Python object creation."""
        core = self._require_core()
        ir, py = compile_query(cond)
        if py is not None:
            raise TypeError(
                "search_json() cannot run Python predicates (matches/test); use search() instead"
            )
        return core.search_json(ir)

    def get(self, cond=None, doc_id=None):
        core = self._require_core()
        if doc_id is not None:
            doc = core.get(doc_id)
            return None if doc is None else Document(doc_id, doc)
        if cond is None:
            raise ValueError("get() needs either cond= or doc_id=")
        matches = self.search(cond)
        return matches[0] if matches else None

    def contains(self, cond):
        return bool(self.search_ids(cond))

    def count(self, cond=None):
        if cond is None:
            return self._require_core().count()
        return len(self.search_ids(cond))

    # -- indexes --------------------------------------------------------
    def create_index(self, path):
        if not isinstance(path, str) or not path:
            raise TypeError("index paths are field names such as 'age' or 'meta.score'")
        self._require_core().create_index(path)
        return Index(self, path)

    def drop_index(self, path):
        self._require_core().drop_index(path)

    def indexes(self):
        return [Index(self, path) for path in self._require_core().indexes()]

    def flush(self):
        self._database.flush()

    # -- internals ------------------------------------------------------
    def _require_core(self):
        if self._core is None:
            raise RuntimeError("database is closed")
        return self._core

    def _detach(self):
        self._core = None

    # -- protocol -------------------------------------------------------
    def __len__(self):
        return self._require_core().count()

    def __iter__(self):
        return iter(self.all())

    def __contains__(self, doc_id):
        return self._require_core().get(doc_id) is not None

    def __repr__(self):
        if self._core is None:
            return f"Table({self._name!r}, closed)"
        return f"Table({self._name!r}, {self._core.count()} documents)"


class Database:
    """A document database stored in a single append-only file.

    ``sync`` trades durability for throughput:

    * ``"always"`` — fsync after every write, survives OS crash
    * ``"batch"``  — fsync on flush/close (default)
    * ``"off"``    — leave durability to the OS

    ``close()`` (also run by the context manager) flushes, releases the
    cross-process file lock and invalidates table handles.
    """

    def __init__(self, path, sync="batch", max_docs=None, mode="memory"):
        self.path = str(path)
        self.sync = sync
        self.max_docs = max_docs
        self.mode = mode
        self._core = _fastnosql.Database(self.path, sync, max_docs, mode)
        self._tables = {}

    def table(self, name, **kwargs):
        if kwargs:
            raise TypeError(f"unsupported table options: {', '.join(kwargs)}")
        table = self._tables.get(name)
        if table is None:
            table = Table(self, name)
            self._tables[name] = table
        return table

    def tables(self):
        return self._core.tables()

    def drop_table(self, name):
        self._core.drop_table(name)
        self._tables.pop(name, None)

    def drop_tables(self):
        for name in self.tables():
            self.drop_table(name)

    def stats(self):
        return self._core.stats()

    def flush(self):
        self._core.flush()

    def compact(self):
        self._core.compact()

    def close(self):
        if self._core is None:
            return
        self._core.flush()
        for table in self._tables.values():
            table._detach()
        self._tables.clear()
        self._core = None

    def _table_core(self, name):
        if self._core is None:
            raise RuntimeError("database is closed")
        return self._core.table(name)

    @property
    def closed(self):
        return self._core is None

    def __len__(self):
        return len(self.tables())

    def __contains__(self, name):
        return name in self.tables()

    def __enter__(self):
        return self

    def __exit__(self, exc_type, exc, tb):
        self.close()
        return False

    def __repr__(self):
        state = "closed" if self._core is None else f"sync={self.sync!r}"
        return f"Database({self.path!r}, {state})"
