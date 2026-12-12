import pytest

from fastnosql import Database, Document, where


@pytest.fixture
def db(tmp_path):
    database = Database(tmp_path / "test.db")
    yield database
    database.close()


@pytest.fixture
def table(db):
    return db.table("items")


def test_insert_assigns_increasing_ids(table):
    assert table.insert({"name": "a"}) == 1
    assert table.insert({"name": "b"}) == 2
    assert table.doc_ids == [1, 2]


def test_insert_multiple_returns_ids(table):
    assert table.insert_multiple([{"n": 1}, {"n": 2}, {"n": 3}]) == [1, 2, 3]
    assert len(table) == 3


def test_inserted_document_is_snapshotted(table):
    doc = {"name": "a", "tags": ["x"]}
    doc_id = table.insert(doc)
    doc["name"] = "mutated"
    doc["tags"].append("y")
    assert table.get(doc_id=doc_id) == {"name": "a", "tags": ["x"]}


def test_search_returns_independent_copies(table):
    table.insert({"name": "a"})
    hit = table.search(where("name") == "a")[0]
    hit["name"] = "changed"
    assert table.search(where("name") == "a")[0]["name"] == "a"


def test_all_and_document_type(table):
    table.insert({"n": 1})
    docs = table.all()
    assert isinstance(docs[0], Document)
    assert docs[0].doc_id == 1
    assert docs[0] == {"n": 1}


def test_get_by_condition_and_id(table):
    doc_id = table.insert({"name": "a"})
    assert table.get(where("name") == "a").doc_id == doc_id
    assert table.get(doc_id=doc_id)["name"] == "a"
    assert table.get(where("name") == "missing") is None
    assert table.get(doc_id=999) is None


def test_update_is_shallow_merge(table):
    table.insert({"name": "a", "meta": {"x": 1, "y": 2}})
    assert table.update({"meta": {"x": 9}}, where("name") == "a") == 1
    stored = table.get(where("name") == "a")
    assert stored["meta"] == {"x": 9}
    assert stored["name"] == "a"


def test_update_by_doc_ids(table):
    first = table.insert({"n": 1})
    table.insert({"n": 2})
    assert table.update({"flag": True}, doc_ids=[first]) == 1
    assert table.get(doc_id=first)["flag"] is True
    assert "flag" not in table.get(doc_id=2)


def test_update_without_condition_hits_everything(table):
    table.insert_multiple([{"n": 1}, {"n": 2}])
    assert table.update({"seen": 1}) == 2
    assert all(doc["seen"] == 1 for doc in table.all())


def test_upsert_reports_insert_then_update(table):
    doc_id = table.upsert({"name": "a", "n": 1}, where("name") == "a")
    assert doc_id == 1
    again = table.upsert({"n": 2}, where("name") == "a")
    assert again == doc_id
    assert table.get(doc_id=doc_id) == {"name": "a", "n": 2}


def test_upsert_with_python_predicate_inserts_when_nothing_matches(table):
    table.insert({"name": "a"})
    new_id = table.upsert({"name": "b"}, where("name").test(lambda v: v == "b"))
    assert new_id == 2
    assert len(table) == 2
    assert table.get(doc_id=2) == {"name": "b"}
    # and updates in place when the predicate does match
    assert table.upsert({"seen": 1}, where("name").test(lambda v: v == "b")) == 2
    assert table.get(doc_id=2) == {"name": "b", "seen": 1}
    assert len(table) == 2


def test_remove_by_condition_and_ids(table):
    table.insert_multiple([{"n": 1}, {"n": 2}, {"n": 3}])
    assert table.remove(where("n") < 2) == [1]
    assert table.remove(doc_ids=[2]) == [2]
    assert table.doc_ids == [3]


def test_truncate_resets_ids_and_keeps_index(table):
    table.create_index("n")
    table.insert_multiple([{"n": 1}, {"n": 2}])
    table.truncate()
    assert len(table) == 0
    assert table.indexes()[0].path == "n"
    assert table.insert({"n": 7}) == 1
    assert table.search(where("n") == 7)


def test_len_iter_contains(table):
    ids = table.insert_multiple([{"n": 1}, {"n": 2}])
    assert len(table) == 2
    assert [doc["n"] for doc in table] == [1, 2]
    assert ids[0] in table
    assert 999 not in table


def test_tables_and_drop(db):
    db.table("a").insert({"x": 1})
    db.table("b")
    assert db.tables() == ["a", "b"]
    assert len(db) == 2
    db.drop_table("a")
    assert db.tables() == ["b"]


def test_rejects_non_object_documents(table):
    with pytest.raises(TypeError):
        table.insert([1, 2, 3])
    with pytest.raises(TypeError):
        table.insert("text")


def test_rejects_values_json_cannot_hold(table):
    with pytest.raises(ValueError):
        table.insert({"bad": float("nan")})
    with pytest.raises(TypeError):
        table.insert({"bad": object()})


def test_roundtrip_of_json_types(table):
    payload = {
        "string": "汉字 emoji \U0001f600",
        "int": 42,
        "big": 2**63 - 1,
        "float": 1.5,
        "bool": True,
        "none": None,
        "list": [1, "two", {"three": 3}],
        "nested": {"a": {"b": [None, False]}},
    }
    doc_id = table.insert(payload)
    assert table.get(doc_id=doc_id) == payload


def test_count_and_contains(table):
    table.insert_multiple([{"n": 1}, {"n": 2}])
    assert table.count() == 2
    assert table.count(where("n") > 1) == 1
    assert table.contains(where("n") == 2)
    assert not table.contains(where("n") == 9)


def test_missing_table_after_drop_raises(db):
    handle = db.table("gone")
    db.drop_table("gone")
    with pytest.raises(KeyError):
        handle.insert({"x": 1})


def test_context_manager_flushes(tmp_path):
    path = tmp_path / "ctx.db"
    with Database(path) as database:
        database.table("t").insert({"x": 1})
    with Database(path) as database:
        assert database.table("t").all()[0]["x"] == 1
