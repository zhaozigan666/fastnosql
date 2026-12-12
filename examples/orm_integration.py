"""通过 TinkPyORM 使用 fastnosql。

需要 TinkPyORM >= 0.14.0：

    pip install "tinkpyorm[fastnosql]"
    python examples/orm_integration.py

脚本自己建临时库、跑完即删，不依赖外部服务。
"""

import tempfile
from pathlib import Path


def main():
    try:
        from tinkpyorm import Db
    except ImportError:
        print("未安装 TinkPyORM：pip install \"tinkpyorm[fastnosql]\"")
        return

    workdir = Path(tempfile.mkdtemp(prefix="fastnosql-orm-"))
    path = workdir / "app.db"

    Db.config({
        "type": "fastnosql",
        "database": str(path),
        # disk 模式：常驻内存约为 memory 的 1/8，冷启动快 7-8 倍
        "options": {"mode": "memory", "sync": "batch"},
    })

    users = Db.fastnosql("users")
    users.insert_all([
        {"name": "张三", "age": 25, "city": "北京", "tags": ["vip", "beta"]},
        {"name": "李四", "age": 17, "city": "上海", "tags": ["beta"]},
        {"name": "王五", "age": 40, "city": "北京", "tags": []},
        {"name": "赵六", "city": "广州"},
    ])

    print("总数:", users.count())
    print("成年用户:", [d["name"] for d in users.where("age", ">=", 18).order("age").select()])
    print("北京的:", users.where("city", "北京").column("name"))
    print("带 vip 标签:", users.where("tags", "contains", "vip").column("name"))
    print("缺 age 的:", users.where("age", "not exists").column("name"))
    print("LIKE '张%':", users.where("name", "like", "张%").column("name"))

    users.ensure_index("age")
    print("索引:", users.indexes(), "| 范围查询:", users.where("age", "between", (18, 45)).count())

    print("按 _id 更新:", users.where("_id", 1).update({"age": 26}))
    print("更新后:", users.find(1))
    print("嵌套路径更新:", users.where("_id", 4).update_path({"city": "深圳"}))
    print("删除未成年:", users.where("age", "<", 18).delete())

    print("引擎统计:", users.stats())
    users.flush()
    Db.close()

    # 重开确认持久化
    Db.config({"type": "fastnosql", "database": str(path)})
    print("重开后总数:", Db.fastnosql("users").count())
    Db.close()

    print("库文件:", path, f"({path.stat().st_size} bytes)")


if __name__ == "__main__":
    main()
