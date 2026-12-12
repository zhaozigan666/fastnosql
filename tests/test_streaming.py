import json

import pytest

from fastnosql import Database, where


@pytest.fixture
def table(tmp_path):
    database = Database(tmp_path / "stream.db")
    table = database.table("t")
    table.insert_multiple([{"n": i, "even": i % 2 == 0} for i in range(25)])
    yield table
    database.close()


@pytest.mark.parametrize("page", [1, 2, 7, 25, 1000])
def test_iter_docs_matches_search_in_any_page_size(table, page):
    expected = [dict(doc) for doc in table.search(where("n") >= 5)]
    assert [dict(doc) for doc in table.iter_docs(where("n") >= 5, page=page)] == expected


def test_iter_docs_without_condition_walks_everything(table):
    assert [doc["n"] for doc in table.iter_docs()] == list(range(25))
    assert [doc.doc_id for doc in table.iter_docs()] == list(range(1, 26))


def test_iter_docs_is_lazy(table):
    stream = table.iter_docs(page=1)
    first = next(stream)
    assert first["n"] == 0
    assert len(list(stream)) == 24


def test_iter_docs_rejects_bad_page(table):
    with pytest.raises(ValueError):
        list(table.iter_docs(page=0))


def test_search_json_equals_materialised_documents(table):
    assert json.loads(table.search_json(where("even") == True)) == [  # noqa: E712
        dict(doc) for doc in table.search(where("even") == True)  # noqa: E712
    ]
    assert json.loads(table.search_json()) == [dict(doc) for doc in table.all()]


def test_search_json_refuses_python_predicates(table):
    with pytest.raises(TypeError):
        table.search_json(where("n").test(lambda v: v > 3))


def test_search_json_is_valid_json_with_unicode(tmp_path):
    database = Database(tmp_path / "unicode.db")
    table = database.table("t")
    table.insert({"text": "汉字 \U0001f600", "tags": ["a", "b"]})
    assert json.loads(table.search_json()) == [{"text": "汉字 \U0001f600", "tags": ["a", "b"]}]
    database.close()


def test_max_docs_blocks_writes_without_partial_insert(tmp_path):
    database = Database(tmp_path / "cap.db", max_docs=4)
    table = database.table("t")
    table.insert_multiple([{"n": 1}, {"n": 2}, {"n": 3}])
    with pytest.raises(MemoryError):
        table.insert_multiple([{"n": 4}, {"n": 5}])
    assert len(table) == 3
    assert table.insert({"n": 4}) == 4
    with pytest.raises(MemoryError):
        table.insert({"n": 5})
    database.close()


def test_max_docs_counts_across_tables(tmp_path):
    database = Database(tmp_path / "cap2.db", max_docs=3)
    database.table("a").insert_multiple([{"x": 1}, {"x": 2}])
    database.table("b").insert({"x": 3})
    with pytest.raises(MemoryError):
        database.table("b").insert({"x": 4})
    database.close()


def test_unlimited_database_has_no_cap(tmp_path):
    database = Database(tmp_path / "free.db")
    table = database.table("t")
    table.insert_multiple([{"n": i} for i in range(50)])
    assert len(table) == 50
    assert database.max_docs is None
    database.close()
