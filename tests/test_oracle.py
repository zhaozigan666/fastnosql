"""The Rust matcher and the Python reference implementation must agree.

`match_ir` is an independent implementation of the query grammar; any divergence
between the two shows up here as a mismatch on generated documents.
"""

import random

import pytest

from fastnosql import Database, match_ir, where
from fastnosql.queries import compile_query

FIELDS = ["a", "b", "c", "flag", "nested.x"]


def make_documents(rng, count):
    docs = []
    for i in range(count):
        doc = {"row": i}
        if rng.random() < 0.8:
            doc["a"] = rng.randint(-5, 5)
        if rng.random() < 0.6:
            doc["b"] = rng.choice(["alpha", "beta", "gamma"])
        if rng.random() < 0.5:
            doc["c"] = rng.choice([0.5, 1.5, 2.0, None])
        if rng.random() < 0.4:
            doc["flag"] = rng.choice([True, False])
        if rng.random() < 0.5:
            doc["nested"] = {"x": rng.choice([1, 2, "1", None])}
        docs.append(doc)
    return docs


def make_queries():
    return [
        {},
        {"a": 1},
        {"a": {"$ne": 1}},
        {"a": {"$gt": 0}},
        {"a": {"$gte": 0, "$lt": 3}},
        {"a": {"$lt": -2}},
        {"a": {"$in": [1, 2, 3]}},
        {"a": {"$nin": [1, 2]}},
        {"a": {"$exists": True}},
        {"a": {"$exists": False}},
        {"b": "alpha"},
        {"b": {"$gt": "beta"}},
        {"c": 0.5},
        {"c": None},
        {"c": {"$gte": 1.0}},
        {"flag": True},
        {"flag": {"$ne": True}},
        {"nested.x": 1},
        {"nested.x": "1"},
        {"nested.x": {"$exists": False}},
        {"$and": [{"a": {"$gt": 0}}, {"flag": True}]},
        {"$or": [{"a": 1}, {"b": "beta"}]},
        {"$or": [{"a": {"$lt": 0}}, {"$and": [{"b": "gamma"}, {"flag": False}]}]},
        {"$not": {"a": {"$gt": 0}}},
        {"$not": {"$or": [{"a": 1}, {"b": "alpha"}]}},
        {"$and": [{"a": {"$exists": True}}, {"$not": {"a": {"$in": [0]}}}]},
    ]


@pytest.fixture(scope="module")
def populated(tmp_path_factory):
    path = tmp_path_factory.mktemp("oracle") / "oracle.db"
    db = Database(path)
    rng = random.Random(20261212)
    docs = make_documents(rng, 120)
    db.table("t").insert_multiple(docs)
    yield db, docs
    db.close()


@pytest.mark.parametrize("query", make_queries())
def test_engine_agrees_with_reference_matcher(populated, query):
    db, docs = populated
    table = db.table("t")
    expected = [doc.doc_id for doc in table.all() if match_ir(query, doc)]
    assert table.search_ids(query) == expected


@pytest.mark.parametrize("query", make_queries())
def test_engine_agrees_with_reference_matcher_when_indexed(populated, query):
    db, docs = populated
    table = db.table("t")
    table.create_index("a")
    table.create_index("nested.x")
    try:
        expected = [doc.doc_id for doc in table.all() if match_ir(query, doc)]
        assert table.search_ids(query) == expected
    finally:
        table.drop_index("a")
        table.drop_index("nested.x")


@pytest.mark.parametrize(
    "expression",
    [
        where("a") == 1,
        where("a") > 0,
        where("a").exists(),
        ~where("a").exists(),
        where("b").one_of(["alpha", "gamma"]),
        (where("a") > 0) & (where("flag") == True),  # noqa: E712 - not a None check
        (where("a") == 1) | (where("b") == "beta"),
        where("nested.x") >= 1,
    ],
)
def test_builder_expressions_compile_to_reference_semantics(populated, expression):
    db, docs = populated
    table = db.table("t")
    ir, py = compile_query(expression)
    assert py is None
    expected = [doc.doc_id for doc in table.all() if match_ir(ir, doc)]
    assert table.search_ids(expression) == expected
