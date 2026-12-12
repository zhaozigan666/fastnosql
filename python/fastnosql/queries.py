"""Query expressions.

Two presentation styles map onto one normalized IR that the Rust engine executes:

* TinyDB style:  ``where("age") > 30`` / ``(where("a") == 1) & ~where("b").exists()``
* dict style:    ``{"age": {"$gt": 30}}`` / ``{"$or": [{"a": 1}, {"b": 2}]}``

The IR grammar is documented in ``crates/core/src/query.rs``; ``match_ir`` below is
an independent Python implementation of the same semantics, used as a reference
oracle in tests and to evaluate ``~`` over queries that carry a Python predicate.
"""

from __future__ import annotations

import re

_MISSING = object()


def split_path(path):
    return path.split(".") if isinstance(path, str) else list(path)


def resolve(doc, path):
    current = doc
    for segment in path:
        if not isinstance(current, dict) or segment not in current:
            return _MISSING
        current = current[segment]
    return current


def _eq(a, b):
    if isinstance(a, bool) or isinstance(b, bool):
        return a is b
    if isinstance(a, (int, float)) and isinstance(b, (int, float)):
        return a == b
    return type(a) is type(b) and a == b


def _ordered(value, other):
    """Comparable pairs only: numbers with numbers, strings with strings."""
    if isinstance(value, bool) or isinstance(other, bool):
        return False
    if isinstance(value, (int, float)) and isinstance(other, (int, float)):
        return True
    return isinstance(value, str) and isinstance(other, str)


def _pred_matches(op, value, arg):
    if op == "$eq":
        return _eq(value, arg)
    if op == "$ne":
        return not _eq(value, arg)
    if op in ("$gt", "$gte", "$lt", "$lte"):
        if not _ordered(value, arg):
            return False
        if op == "$gt":
            return value > arg
        if op == "$gte":
            return value >= arg
        if op == "$lt":
            return value < arg
        return value <= arg
    if op == "$in":
        return any(_eq(value, item) for item in arg)
    if op == "$nin":
        return not any(_eq(value, item) for item in arg)
    if op == "$exists":
        return bool(arg)
    raise ValueError(f"unsupported operator {op!r}")


def _ops_match(ops, value):
    if value is _MISSING:
        return all(
            (op == "$ne") or (op == "$nin") or (op == "$exists" and arg is False)
            for op, arg in ops.items()
        )
    return all(_pred_matches(op, value, arg) for op, arg in ops.items())


def match_ir(node, doc):
    """Evaluate a normalized query against one document (reference implementation)."""
    if not node:
        return True
    if "$and" in node:
        return all(match_ir(child, doc) for child in node["$and"])
    if "$or" in node:
        return any(match_ir(child, doc) for child in node["$or"])
    if "$not" in node:
        return not match_ir(node["$not"], doc)
    if "$field" in node:
        spec = node["$field"]
        ops = {k: v for k, v in spec.items() if k != "path"}
        return _ops_match(ops, resolve(doc, spec["path"]))
    matched = True
    for key, spec in node.items():
        if key.startswith("$"):
            raise ValueError(f"unexpected operator {key!r} at field level")
        path = split_path(key)
        if isinstance(spec, dict) and any(k.startswith("$") for k in spec):
            matched = matched and _ops_match(spec, resolve(doc, path))
        else:
            matched = matched and _eq(resolve(doc, path), spec)
    return matched


def _chain_and(first, second):
    if first is None:
        return second
    if second is None:
        return first
    return lambda doc: first(doc) and second(doc)


def _chain_or(first, second):
    if first is None or second is None:
        return None
    return lambda doc: first(doc) or second(doc)


def _merge_and(left, right):
    if left is None:
        return right
    if right is None:
        return left
    if "$field" in left and "$field" in right:
        a, b = left["$field"], right["$field"]
        if a["path"] == b["path"]:
            merged = dict(a)
            merged.update({k: v for k, v in b.items() if k != "path"})
            return {"$field": merged}
    children = list(left.get("$and", [left])) + list(right.get("$and", [right]))
    return {"$and": children}


class Query:
    """A composable query. Field queries are built from :func:`where`."""

    __slots__ = ("_impl", "_path", "_py")

    def __init__(self, impl=None, path=None, py=None):
        self._impl = impl
        self._path = path
        self._py = py

    # -- construction ---------------------------------------------------
    @classmethod
    def path(cls, *segments):
        if not segments:
            raise TypeError("where() requires at least one field name")
        return cls(None, [s for segment in segments for s in split_path(segment)], None)

    def _field(self, op, value):
        if self._path is None:
            raise TypeError("comparison operators require a field query (use where())")
        return Query({"$field": {"path": self._path, op: value}}, self._path, self._py)

    def exists(self):
        return self._field("$exists", True)

    def one_of(self, values):
        return self._field("$in", list(values))

    def not_one_of(self, values):
        return self._field("$nin", list(values))

    def matches(self, pattern):
        compiled = re.compile(pattern)
        path = self._path
        if path is None:
            raise TypeError("matches() requires a field query (use where())")

        def predicate(doc, _compiled=compiled, _path=path):
            value = resolve(doc, _path)
            return value is not _MISSING and bool(_compiled.match(str(value)))

        return Query(self._impl, path, _chain_and(self._py, predicate))

    def test(self, func):
        path = self._path
        if path is None:
            raise TypeError("test() requires a field query (use where())")

        def predicate(doc, _func=func, _path=path):
            value = resolve(doc, _path)
            return value is not _MISSING and bool(_func(value))

        return Query(self._impl, path, _chain_and(self._py, predicate))

    # -- operators ------------------------------------------------------
    def __eq__(self, other):
        return self._field("$eq", other)

    def __ne__(self, other):
        return self._field("$ne", other)

    def __lt__(self, other):
        return self._field("$lt", other)

    def __le__(self, other):
        return self._field("$lte", other)

    def __gt__(self, other):
        return self._field("$gt", other)

    def __ge__(self, other):
        return self._field("$gte", other)

    __hash__ = None

    def __and__(self, other):
        other = as_query(other)
        return Query(
            _merge_and(self._impl, other._impl),
            None,
            _chain_and(self._py, other._py),
        )

    def __or__(self, other):
        other = as_query(other)
        if self._impl is None or other._impl is None:
            return Query(None, None, None)
        return Query({"$or": [self._impl, other._impl]}, None, _chain_or(self._py, other._py))

    def __invert__(self):
        if self._impl is None and self._py is None:
            return Query({"$or": []}, None, None)
        if self._py is None:
            return Query({"$not": self._impl}, None, None)
        # A Python predicate cannot be pushed into the engine, so the whole
        # negation is evaluated in Python against the same reference semantics.
        impl = self._impl
        predicate = self._py

        def negated(doc, _impl=impl, _predicate=predicate):
            return not (match_ir(_impl, doc) and _predicate(doc))

        return Query(None, None, negated)

    def __repr__(self):
        return f"Query({self._impl!r})"


def where(*segments):
    """Entry point for TinyDB-style expressions: ``where('age') > 30``."""
    return Query.path(*segments)


def as_query(value):
    if isinstance(value, Query):
        return value
    if isinstance(value, dict):
        return Query(value or None)
    raise TypeError(f"expected a Query or a dict query, got {type(value).__name__}")


def compile_query(value):
    """Return ``(ir, python_predicate)`` for a user-supplied query or ``None``."""
    if value is None:
        return {}, None
    query = as_query(value)
    return (query._impl or {}), query._py
