"""快速上手：CRUD、两种查询风格、索引与持久化。

    python examples/quickstart.py
"""

import tempfile
from pathlib import Path

from fastnosql import Database, where


def main():
    workdir = Path(tempfile.mkdtemp(prefix="fastnosql-example-"))
    path = workdir / "demo.db"
    print(f"数据库文件: {path}")

    with Database(path) as db:
        users = db.table("users")

        # --- 写入 ---------------------------------------------------
        user_ids = users.insert_multiple(
            [
                {"name": "ada", "age": 36, "tags": ["math", "code"], "meta": {"score": 9.5}},
                {"name": "bob", "age": 17, "tags": ["code"], "meta": {"score": 3.0}},
                {"name": "cy", "age": 55, "tags": [], "meta": {"score": 7.25}},
            ]
        )
        print("插入的 doc_id:", user_ids)

        # --- 查询：TinyDB 风格 --------------------------------------
        print("age > 18                :", [d["name"] for d in users.search(where("age") > 18)])
        print("tags 含 code            :", [
            d["name"] for d in users.search(where("tags").test(lambda v: "code" in v))
        ])
        print("嵌套字段 meta.score > 5 :", [d["name"] for d in users.search(where("meta.score") > 5)])
        print("组合条件                :", [
            d["name"]
            for d in users.search((where("age") > 18) & (where("name") != "cy"))
        ])

        # --- 查询：dict 风格 ---------------------------------------
        print("dict 查询 age $gt 30    :", [d["name"] for d in users.search({"age": {"$gt": 30}})])
        print("dict $or                :", [
            d["name"] for d in users.search({"$or": [{"age": 17}, {"name": "cy"}]})
        ])

        # --- 索引 ---------------------------------------------------
        users.create_index("age")
        indexed = users.search(where("age") >= 36)
        print("索引后的范围查询        :", [d["name"] for d in indexed], "| 索引:", [i.path for i in users.indexes()])

        # --- 更新与删除 ---------------------------------------------
        users.update({"active": True}, where("name") == "ada")
        print("更新后 ada:", users.get(where("name") == "ada"))

        removed = users.remove(where("age") < 18)
        print("删除未成年用户 doc_id:", removed, "剩余:", len(users))

        # --- 自定义 Python 谓词 -------------------------------------
        print("偶数年龄:", [d["name"] for d in users.search(where("age").test(lambda v: v % 2 == 0))])

    # 重开数据库：文档、索引、id 序列都会恢复
    with Database(path) as db:
        users = db.table("users")
        print("重开后文档数:", len(users), "| 索引:", [i.path for i in users.indexes()])
        print("重开后下一条 id:", users.insert({"name": "dee"}))

    # 流式读取：只驻留一页，适合结果集很大的场景
    with Database(path) as db:
        users = db.table("users")
        print("流式遍历:", [doc["name"] for doc in users.iter_docs(page=2)])
        print("JSON 直出:", users.search_json())

    # 磁盘模式：常驻内存降到 1/7 左右，冷启动更快（代价是全表扫描变慢）
    disk_path = workdir / "demo-disk.db"
    with Database(disk_path, mode="disk") as db:
        table = db.table("users")
        table.insert_multiple([{"name": f"u{i}", "age": 20 + i} for i in range(100)])
        table.create_index("age")
        print("disk 模式查询:", [d["name"] for d in table.search(where("age") >= 100)[:3]],
              "| 总数:", len(table))

    print("文件大小:", path.stat().st_size, "bytes")


if __name__ == "__main__":
    main()
