import pytest

from fastnosql import Database, where

DOCS = [
    {"name": "ada", "age": 36, "tags": ["math", "code"], "meta": {"score": 9.5}},
    {"name": "bob", "age": 17, "tags": ["code"], "meta": {"score": 3.0}},
    {"name": "cy", "age": 55, "tags": [], "meta": {"score": 7.25}},
    {"name": "dee", "meta": {"score": None}},
]


@pytest.fixture
def table(tmp_path):
    database = Database(tmp_path / "q.db")
    table = database.table("people")
    table.insert_multiple(DOCS)
    yield table
    database.close()


def names(table, query):
    return [doc["name"] for doc in table.search(query) if "name" in doc]


def test_comparison_operators(table):
    assert names(table, where("age") > 18) == ["ada", "cy"]
    assert names(table, where("age") >= 36) == ["ada", "cy"]
    assert names(table, where("age") < 36) == ["bob"]
    assert names(table, where("age") <= 17) == ["bob"]
    assert names(table, where("age") == 55) == ["cy"]
    assert names(table, where("age") != 55) == ["ada", "bob", "dee"]


def test_missing_field_semantics(table):
    assert names(table, where("age") == None) == []  # noqa: E711 - not a None check
    assert names(table, where("age").exists()) == ["ada", "bob", "cy"]
    assert names(table, ~where("age").exists()) == ["dee"]


def test_nested_paths(table):
    assert names(table, where("meta.score") > 5) == ["ada", "cy"]
    assert names(table, where("meta.score") == 3.0) == ["bob"]


def test_numeric_equality_across_int_float(table):
    assert names(table, where("meta.score") == 3) == ["bob"]


def test_string_ordering_and_substring(table):
    assert [d["name"] for d in table.search(where("name") > "bob")] == ["cy", "dee"]
    assert names(table, where("name").matches(r"^a")) == ["ada"]


def test_one_of_and_not_one_of(table):
    assert names(table, where("name").one_of(["ada", "cy"])) == ["ada", "cy"]
    assert names(table, where("name").not_one_of(["ada"])) == ["bob", "cy", "dee"]


def test_boolean_composition(table):
    assert names(table, (where("age") > 18) & (where("age") < 50)) == ["ada"]
    assert names(table, (where("age") < 18) | (where("age") > 50)) == ["bob", "cy"]
    assert names(table, ~((where("age") > 18) | (where("age") < 18))) == ["dee"]


def test_combined_ops_on_same_field(table):
    query = (where("meta.score") > 3) & (where("meta.score") < 8)
    assert names(table, query) == ["cy"]


def test_python_predicates(table):
    assert names(table, where("age").test(lambda v: v % 2 == 1)) == ["bob", "cy"]
    # A Python predicate mixed with engine-side filters must still be correct.
    assert names(table, (where("age") > 18) & where("name").test(lambda v: v == "cy")) == ["cy"]


def test_negated_python_predicate(table):
    # "dee" has no name, so the predicate fails and its negation holds.
    assert names(table, ~where("name").test(lambda v: "a" in v)) == ["bob", "cy", "dee"]


def test_dict_query_style(table):
    assert names(table, {"age": {"$gt": 18}}) == ["ada", "cy"]
    assert names(table, {"age": {"$gte": 36, "$lt": 60}}) == ["ada", "cy"]
    assert names(table, {"$or": [{"age": 17}, {"name": "cy"}]}) == ["bob", "cy"]
    assert names(table, {"$and": [{"age": {"$gt": 10}}, {"name": {"$in": ["ada"]}}]}) == ["ada"]
    assert names(table, {"$not": {"age": {"$gt": 18}}}) == ["bob", "dee"]
    assert names(table, {"meta": {"score": None}}) == ["dee"]


def test_empty_query_matches_all(table):
    assert len(table.search({})) == len(DOCS)
    assert len(table.search(where("age").one_of([]))) == 0


def test_unknown_operator_is_rejected(table):
    with pytest.raises(ValueError):
        table.search({"age": {"$near": 5}})
    with pytest.raises(TypeError):
        table.search(42)


def test_array_values_compare_structurally(table):
    assert names(table, {"tags": ["code"]}) == ["bob"]
    assert names(table, {"tags": []}) == ["cy"]


def test_integers_beyond_double_precision_compare_exactly(tmp_path):
    database = Database(tmp_path / "bigint.db")
    table = database.table("ids")
    base = 2**53
    table.insert_multiple([{"id": base}, {"id": base + 1}, {"id": 2**63 - 1}])

    assert table.search_ids(where("id") == base + 1) == [2]
    assert table.search_ids(where("id") > base) == [2, 3]

    table.create_index("id")
    assert table.search_ids(where("id") == base + 1) == [2]
    assert table.search_ids(where("id") > base) == [2, 3]
    assert table.search_ids(where("id") >= 2**63 - 1) == [3]
    database.close()
