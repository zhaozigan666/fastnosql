"""Behaviour parity with TinyDB on the operations both libraries support."""

import pytest

from fastnosql import Database, where

tinydb = pytest.importorskip("tinydb")

SEED_DOCS = [
    {"name": "ada", "age": 36, "tags": ["math"]},
    {"name": "bob", "age": 17, "tags": ["code"]},
    {"name": "cy", "age": 55, "tags": []},
]


def plain(rows):
    return [dict(row) for row in rows]


@pytest.fixture
def stores(tmp_path):
    ours = Database(tmp_path / "ours.db")
    theirs = tinydb.TinyDB(tmp_path / "theirs.json")
    yield ours.table("t"), theirs.table("t")
    ours.close()
    theirs.close()


def test_insert_and_all_match(stores):
    ours, theirs = stores
    for doc in SEED_DOCS:
        ours.insert(dict(doc))
        theirs.insert(dict(doc))
    assert plain(ours.all()) == plain(theirs.all())
    assert ours.doc_ids == [doc.doc_id for doc in theirs.all()]


def test_update_semantics_match(stores):
    ours, theirs = stores
    for doc in SEED_DOCS:
        ours.insert(dict(doc))
        theirs.insert(dict(doc))
    ours.update({"age": 40, "note": "x"}, where("name") == "ada")
    theirs.update({"age": 40, "note": "x"}, tinydb.where("name") == "ada")
    assert plain(ours.all()) == plain(theirs.all())


def test_upsert_semantics_match(stores):
    ours, theirs = stores
    for doc in SEED_DOCS[:1]:
        ours.insert(dict(doc))
        theirs.insert(dict(doc))
    ours.upsert({"age": 99}, where("name") == "ada")
    theirs.upsert({"age": 99}, tinydb.where("name") == "ada")
    ours.upsert({"name": "new", "age": 1}, where("name") == "new")
    theirs.upsert({"name": "new", "age": 1}, tinydb.where("name") == "new")
    assert plain(ours.all()) == plain(theirs.all())


def test_remove_semantics_match(stores):
    ours, theirs = stores
    for doc in SEED_DOCS:
        ours.insert(dict(doc))
        theirs.insert(dict(doc))
    assert ours.remove(where("age") < 18) == theirs.remove(tinydb.where("age") < 18)
    assert plain(ours.all()) == plain(theirs.all())


@pytest.mark.parametrize(
    "build",
    [
        lambda q, w: w("age") > 18,
        lambda q, w: w("age") >= 36,
        lambda q, w: w("age") < 55,
        lambda q, w: w("name") == "bob",
        lambda q, w: w("name") != "bob",
        lambda q, w: w("age").exists(),
        lambda q, w: ~w("age").exists(),
        lambda q, w: w("name").one_of(["ada", "cy"]),
        lambda q, w: (w("age") > 10) & (w("age") < 40),
        lambda q, w: (w("age") < 18) | (w("age") > 50),
        lambda q, w: w("tags").exists(),
    ],
)
def test_search_results_match_tinydb(stores, build):
    ours, theirs = stores
    for doc in SEED_DOCS:
        ours.insert(dict(doc))
        theirs.insert(dict(doc))
    ours_result = plain(ours.search(build(ours, where)))
    theirs_result = plain(theirs.search(build(theirs, tinydb.where)))
    assert ours_result == theirs_result


def test_len_and_contains_match(stores):
    ours, theirs = stores
    for doc in SEED_DOCS:
        ours.insert(dict(doc))
        theirs.insert(dict(doc))
    assert len(ours) == len(theirs) == 3
    assert ours.count(where("age") > 18) == len(theirs.search(tinydb.where("age") > 18))
