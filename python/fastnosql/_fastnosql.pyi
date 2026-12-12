"""类型存根：Rust 扩展模块 ``fastnosql._fastnosql``。

对外语义（Python 层 ``fastnosql.database`` 只做薄封装，异常契约以本文件为准）：

============================  ==========================================
异常                          触发场景
============================  ==========================================
``TypeError``                 文档不是 dict、键不是字符串、值不可 JSON 化
``ValueError``                值无法表示为 JSON（NaN/Infinity）、未知 sync/mode
``OverflowError``             整数超出 JSON 可表示范围
``MemoryError``               超过 ``max_docs`` 容量上限
``KeyError``                  表已被删除 / 不存在
``RuntimeError``              数据库已关闭、文件被其它进程锁定
``OSError``                   文件读写失败
============================  ==========================================
"""

from typing import Any, Optional

__version__: str


class Database:
    """单文件文档数据库。

    :param path: 库文件路径（不存在则创建）
    :param sync: 持久化强度：``"always"`` / ``"batch"`` / ``"off"``
    :param max_docs: 文档总数上限，``None`` 表示不限制
    :param mode: 存储模式：``"memory"``（全量驻留） / ``"disk"``（按需解码）
    """

    def __init__(
        self,
        path: str,
        sync: str = "batch",
        max_docs: Optional[int] = None,
        mode: str = "memory",
    ) -> None: ...
    @property
    def path(self) -> str: ...
    @property
    def mode(self) -> str: ...
    @property
    def max_docs(self) -> Optional[int]: ...
    def table(self, name: str) -> "Table":
        """取用或创建表（幂等）。"""

    def tables(self) -> list[str]: ...
    def drop_table(self, name: str) -> None: ...
    def flush(self) -> None:
        """把缓冲写入并 fsync（``sync="off"`` 时不 fsync）。"""

    def compact(self) -> None:
        """重写日志，只保留存活文档。"""

    def stats(self) -> dict[str, Any]:
        """``{"tables", "documents", "log_bytes", "sync"}``。"""


class Table:
    """表视图；所有方法失败时抛出的异常见模块文档。"""

    @property
    def name(self) -> str: ...
    def insert(self, doc: dict[str, Any]) -> int: ...
    def insert_multiple(self, docs: list[dict[str, Any]]) -> list[int]: ...
    def get(self, doc_id: int) -> Optional[dict[str, Any]]: ...
    def all(self) -> list[tuple[int, dict[str, Any]]]: ...
    def search(self, query: dict[str, Any]) -> list[tuple[int, dict[str, Any]]]: ...
    def search_ids(self, query: dict[str, Any]) -> list[int]: ...
    def search_json(self, query: dict[str, Any]) -> str:
        """结果集直接以 JSON 数组字符串返回（不构造 Python dict）。"""

    def all_ids(self) -> list[int]: ...
    def get_many(self, ids: list[int]) -> list[tuple[int, dict[str, Any]]]: ...
    def count(self) -> int: ...
    def update(
        self,
        patch: dict[str, Any],
        query: Optional[dict[str, Any]] = None,
        doc_ids: Optional[list[int]] = None,
    ) -> int:
        """顶层浅合并；``query`` 与 ``doc_ids`` 都为空时作用于全表。"""

    def upsert(self, doc: dict[str, Any], query: dict[str, Any]) -> tuple[int, bool]: ...
    def remove(
        self,
        query: Optional[dict[str, Any]] = None,
        doc_ids: Optional[list[int]] = None,
    ) -> list[int]:
        """返回被删除的 doc_id 列表。"""

    def truncate(self) -> None: ...
    def create_index(self, path: str) -> None: ...
    def drop_index(self, path: str) -> None: ...
    def indexes(self) -> list[str]: ...
    def info(self) -> dict[str, Any]: ...
