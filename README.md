# fastnosql

[![License: GPL v3](https://img.shields.io/badge/License-GPLv3-blue.svg)](LICENSE)
![Python 3.9+](https://img.shields.io/badge/python-3.9%2B-blue)

Rust 核心 + Python 绑定的轻量文档数据库，API 形状对齐 [TinyDB](https://tinydb.readthedocs.io/)，
但把存储、查询执行和索引放进 Rust：**Python 侧零第三方运行时依赖**。

```python
from fastnosql import Database, where

db = Database("app.db")
users = db.table("users")

users.insert({"name": "ada", "age": 36, "tags": ["math", "code"]})
users.insert_multiple([{"name": "bob", "age": 17}, {"name": "cy", "age": 55}])

users.search(where("age") > 18)      # TinyDB 风格
users.search({"age": {"$gt": 18}})   # dict / Mongo 风格
users.create_index("age")            # 之后同形状查询走索引
users.update({"active": True}, where("name") == "ada")
```

## 为什么不是"另一个 TinyDB"

| 维度 | TinyDB 4.x | fastnosql |
| --- | --- | --- |
| 存储格式 | 整库 JSON，**每次写入重写整个文件** | 追加式分帧日志（长度 + CRC32），写放大 O(1) |
| 崩溃恢复 | 文件写一半即整体损坏 | 逐帧 CRC 校验，损坏尾部截断到最后一条完整记录 |
| 查询执行 | 逐条 Python 闭包调用 | Rust 侧求值，查询期间**释放 GIL** |
| 二级索引 | 4.x 已移除（仅查询缓存） | 排序索引，定义写入日志，重启自动重建 |
| 文档对象 | 每次查询深拷贝 | `Arc` 共享，仅命中结果转成 Python 对象 |
| 并发 | 无（单线程假设） | 单写多读（`RwLock`）+ 跨进程文件锁 |

## 安装与构建

> **尚未发布到 PyPI。** 目前只能安装本地 wheel，或从源码构建。

### 安装 wheel（使用者）

```bash
pip install /path/to/fastnosql-0.1.0-cp39-abi3-win_amd64.whl
```

wheel 是 `abi3`（cp39+），一个文件覆盖 Python 3.9–3.15，**不需要 Rust 工具链**。
从源码构建一次后，这个 wheel 可以拷到任何同平台机器上安装。

在 TinkPyORM 中使用时需先装这个 wheel，再装驱动：

```bash
pip install /path/to/fastnosql-0.1.0-cp39-abi3-win_amd64.whl
pip install "tinkpyorm[fastnosql]" --no-deps    # --no-deps 跳过 PyPI 上的 fastnosql 查找
```

### 从源码构建（开发者）

需要 Rust ≥ 1.89 与 Python ≥ 3.9。

```bash
pip install maturin
maturin develop --release     # 装进当前 venv
maturin build --release       # 产出 abi3 wheel（cp39+，一个 wheel 覆盖 3.9–3.15）
```

两个 Windows 上的实测坑（本项目已绕过，换环境时需注意）：

1. **源码在非 ASCII 路径**（如 `D:\AI项目文件夹`）时，rust-mingw 的 `ld` 会把输出路径按
   ANSI 解码成乱码，报 `cannot open output file`。解决办法是在项目根建
   `.cargo/config.toml`，把构建产物固定到纯 ASCII 目录（该文件含机器专属路径，
   已在 `.gitignore` 中排除）：
   ```toml
   [build]
   target-dir = "D:/cargo-target/fastnosql"   # 换成你自己的纯 ASCII 路径
   ```
2. **`x86_64-pc-windows-gnu` 需要 `dlltool`**（binutils）来为 `python3.dll` 生成导入库，
   否则 pyo3-ffi 构建失败。本机使用 WinLibs MinGW-w64，`bin` 目录在 `PATH` 中。

测试：

```bash
cargo test -p fastnosql-core      # 引擎层（纯 Rust，不需要 Python）
python -m pytest                  # 绑定 + API + 持久化 + 并发 + 两种模式 + 与 TinyDB 对拍
python bench/benchmark.py --n 800 --repeats 3   # 与 TinyDB 对比
python bench/modes.py --n 200000                # memory / disk 两种模式对比
python examples/quickstart.py
```

## 两种存储模式

同一个引擎、同一份文件格式，区别只在"文档放在哪里"：

```python
db = Database("app.db")                    # 默认 memory：文档全量解码驻留
db = Database("app.db", mode="disk")       # disk：内存只留 id→(offset,len) + 有界缓存
```

| | memory | disk |
| --- | --- | --- |
| 每文档常驻内存 | ≈500 B | ≈60–110 B |
| 打开数据库 | 逐条解析全部文档 | 只做 CRC 校验与位移索引，**不解码** |
| 全表扫描 | Rust 侧内存遍历 | 逐条从日志解码（带 256 KiB 顺序读窗口） |
| 索引查询 | 快 | 略慢（多一次解码） |
| 适用 | 文档量能装进内存、要求扫描延迟 | 内存受限设备、以索引查询为主 |

两种模式写出的文件完全相同，可以互开：用 disk 模式写入、memory 模式读取，反之亦然。

### 实测（本机，分进程测量）

5 万文档：

| mode | RAM | B/doc | 含索引 | insert | 全表扫描 | `all()` | 重开 | 建索引 | 索引查询 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| memory | 25.1 MB | 502 | 31.2 MB | 303 ms | 11.7 ms | 241 ms | 246 ms | 29 ms | 0.14 ms |
| disk | 5.0 MB | 100 | 13.3 MB | 365 ms | 368 ms | 637 ms | **35 ms** | 413 ms | 0.66 ms |

20 万文档：

| mode | RAM | B/doc | 含索引 | insert | 全表扫描 | `all()` | 重开 | 建索引 | 索引查询 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| memory | 95.9 MB | 480 | 108.2 MB | 1277 ms | 51.6 ms | 1401 ms | 977 ms | 130 ms | 0.28 ms |
| disk | 12.4 MB | 62 | 27.7 MB | 1456 ms | 1493 ms | 2941 ms | **138 ms** | 1678 ms | 1.96 ms |

结论：disk 模式把常驻内存降到 **1/7～1/8**、冷启动快到 **7～8 倍**，代价是全表扫描慢约
30 倍、索引查询慢约 5 倍（绝对值仍是毫秒级）。低配设备上要"省内存 + 快启动"就选 disk，
要"扫描快"就选 memory。

## 低配设备建议

- 数据量与内存接近时用 `mode="disk"`；常用查询字段建索引，避免全表扫描。
- `sync="off"` + 定期 `flush()`：SD 卡上 fsync 抖动很大（本机实测 6–220 ms/次）。
- 用 `iter_docs()` 而不是 `all()`：前者只驻留一个分页，后者会把整个结果集变成 Python 对象。
- 设 `max_docs`：超限抛 `MemoryError`，而不是等 OS 杀进程。
- 大字段（图片、长文本）不要放进文档；单条大文档会以 1:1 计入常驻内存。

## 与 TinkPyORM 集成

[TinkPyORM](https://github.com/zhaozigan666/TinkPyORM) v0.14.0 起内置 `fastnosql`
驱动，可以直接把 fastnosql 当成 ORM 的文档库后端（`type="fastnosql"`）。

fastnosql 尚未发布到 PyPI，所以先装本地 wheel（见“安装与构建”）再装驱动：

```bash
pip install /path/to/fastnosql-0.1.0-cp39-abi3-win_amd64.whl
pip install "tinkpyorm[fastnosql]" --no-deps
```

```python
from tinkpyorm import Db

Db.config({
    "type": "fastnosql",
    "database": "data/app.db",
    "options": {"mode": "disk", "sync": "batch", "max_docs": 500_000},
})

users = Db.fastnosql("users")
users.insert({"name": "张三", "age": 25, "tags": ["vip"]})
users.insert_all([{"name": "李四", "age": 17}])

users.where("age", ">=", 18).order("age", "desc").limit(10).select()
users.where("tags", "contains", "vip").column("name")
users.where("_id", 1).update({"age": 26})
users.where("age", "<", 18).delete()
```

语法沿用 TinkPyORM 既有的算子词汇，执行分两路：

| 算子 | 执行位置 | 能否命中索引 |
| --- | --- | --- |
| `= != <> > >= < <= in not in between not between exists is null not null` | Rust 引擎 | 是（该字段建了索引时） |
| `like not like contains not contains` | Python 侧 | 否（全表扫描） |

集成层还做了两件与 SQL 侧对齐的事：**NULL 语义**（缺失字段不命中
`!=` / `not in` / `not between`，只有 `exists:false` / `is null` 命中）和
**错误归口**（`QueryError` / `InvalidArgumentException` / `ConnectionFailedError`，
`max_docs` 超限的 `MemoryError` 原样透出）。

差异与限制（完整清单见 TinkPyORM 的 `wiki/32-fastnosql支持.md`）：

- `_id` 由引擎分配，`insert` 不接受显式 `_id`
- `order` / `limit` 在 Python 侧执行，`order` 会先取出全部命中文档
- `update` 是浅合并（不是整文档替换）；`patch()`（RFC 7396）不支持
- 唯一索引、全文检索、事务都不支持

## API

### Database

```python
db = Database(
    path,
    sync="batch",     # "always" | "batch" | "off"
    max_docs=None,    # 文档总数上限，超限抛 MemoryError
    mode="memory",    # "memory" | "disk"
)
db.table("users")                   # 取用/创建表
db.tables(); db.drop_table("users"); db.drop_tables()
db.stats()                          # {"tables", "documents", "log_bytes", "sync"}
db.flush(); db.compact(); db.close()
```

`close()`（以及 `with` 退出）会 flush、释放跨进程文件锁并使表句柄失效。同一进程内可以
关闭后重新打开；库对象被其他进程持有时打开会直接报错而不是写坏文件。

### Table

| 方法 | 说明 |
| --- | --- |
| `insert(doc)` | 返回 `doc_id` |
| `insert_multiple(docs)` | 返回 `[doc_id, ...]`，一次批量落盘 |
| `get(cond=..., doc_id=...)` | 命中第一条，否则 `None` |
| `all()` / `search(query)` | `Document` 列表（`dict` 子类，带 `.doc_id`） |
| `search_ids(query)` | 只返回 id，不构造文档对象 |
| `all_ids()` / `get_many(ids)` | 按 id 批量取文档（`get_many` 跳过已删除的 id） |
| `update(fields, cond=None, doc_ids=None)` | 顶层浅合并，返回改动条数 |
| `upsert(doc, cond)` | 命中则合并，否则插入；返回 `doc_id` |
| `remove(cond=None, doc_ids=None)` | 返回被删除的 doc_id 列表（同 TinyDB 5） |
| `truncate()` | 清空并重置 id 序列，索引定义保留 |
| `count(cond=None)` / `len(table)` / `iter(table)` | 计数与遍历 |
| `iter_docs(cond=None, page=512)` | 分页生成器，峰值内存 O(page) 而非 O(结果数) |
| `search_json(cond=None)` | 直接返回 JSON 数组字符串，跳过 Python dict 构造 |
| `create_index(path)` / `drop_index(path)` / `indexes()` | 二级索引，`path` 支持 `"meta.score"` |

`update`/`insert` 语义与 TinyDB 一致：文档是 JSON 对象，更新为顶层浅合并；字段顺序按写入
顺序保留。

一次查询 10 万条结果时，`search()` 会额外构造 10 万个 Python dict（约 1.3 KB/条）；
`iter_docs()` 与 `search_json()` 是低内存替代：

```python
for doc in table.iter_docs(where("age") > 18, page=512):   # 一次只驻留 512 条
    handle(doc)

payload = table.search_json(where("age") > 18)              # 一个 JSON 数组字符串
```

### 查询

两种写法编译成同一份查询 IR：

```python
where("age") > 30
(where("age") > 18) & (where("name") != "bob")
~where("deleted").exists()
where("tags").one_of(["math", "art"])
where("name").matches(r"^a")          # Python 侧谓词
where("age").test(lambda v: v % 2)    # Python 侧谓词

{"age": {"$gt": 30}}
{"$or": [{"a": 1}, {"b": 2}]}
{"meta.score": {"$gte": 9}}
```

算子：`$eq $ne $gt $gte $lt $lte $in $nin $exists`，组合子 `$and $or $not`。
字段路径用 `.` 表示嵌套；缺失字段只满足 `$ne` / `$nin` / `$exists:false`。
数值比较跨 int/float（`1 == 1.0`），字符串按字典序，类型不同一律不匹配，数组/对象按结构相等。

`matches()` / `test()` 携带 Python 可调用对象，无法下推：引擎先按其余条件过滤，再由 Python
过滤；`~` 作用于这类查询时整体回到 Python 求值。`fastnosql.match_ir` 是与 Rust 同语义的
参考实现，测试用它做双向对拍。

### 索引

`create_index("age")` 建的是**排序索引**，同一结构同时服务等值与范围查询。查询规划器只在
能用索引收窄候选集时使用它，命中候选后仍逐条校验，所以索引只会让扫描变短，不会让结果变错。
索引定义写入日志，重开自动重建。

## 持久化与并发

- **文件布局**：单库单文件 `xxx.db`；`xxx.db.lock` 用于跨进程互斥。
- **记录格式**：`[len:u32][crc32:u32][payload]`，`payload` 首字节是操作码（建表/删表/
  写文档/删文档/建索引/删索引）。
- **恢复**：顺序重放，遇 CRC 失败或截断即停，把文件截到最后一条完整记录；文档终值按
  "last write wins" 决定。
- **压缩**：被覆盖/删除的记录超过阈值（4096 条且多于存活文档数）时重写文件，只写存活文档，
  原子 `rename` 替换。
- **durability**：`always` 每条写后 fsync；`batch` 每累计 8 MiB 或 flush/close 时 fsync；
  `off` 不做 fsync。
- **并发**：进程内单写多读，读不阻塞读；写事务期间读者看到的是完整旧状态。第二个进程
  打开同一文件会立即失败（`RuntimeError: database is locked`）。

## 与 TinyDB 的对比

同机同进程对比，TinyDB 4.9.0。命令：`python bench/benchmark.py --n 800 --repeats 3`
（每个阶段都从空库重建，取 3 次中位数）。

环境：Intel Xeon E5-2660 v2 / Windows 11 26100 / Python 3.13.14 / rustc 1.100.1 /
`abi3` release 构建。

| 操作（800 文档） | fastnosql | TinyDB 4.9 | 加速比 |
| --- | --- | --- | --- |
| insert（逐个） | 7.6 ms | 7707.9 ms | 1009x |
| insert_multiple | 4.4 ms | 25.5 ms | 5.8x |
| 等值扫描（全表） | 0.2 ms | 3.8 ms | 20.4x |
| 范围扫描（全表） | 0.4 ms | 4.6 ms | 10.7x |
| 等值查询（有索引） | 0.1 ms | 3.9 ms | 56.1x |
| 批量 update | 0.9 ms | 34.6 ms | 36.7x |
| `all()` 物化 | 2.7 ms | 4.3 ms | 1.6x |
| 重开 + 首次读取 | 7.0 ms | 4.2 ms | 0.6x |
| 存储体积 | 0.11 MB | 0.11 MB | 1.04x |

几点如实说明：

- **逐个插入的 1009x** 来自 TinyDB 的 O(n²) 写放大（每次 insert 重写整个 JSON 文件），
  TinyDB 侧该数字在 **7.7–39 s** 之间波动（磁盘缓存/杀软影响），所以比值只在"两个数量级"
  这个精度上稳定，不是精确倍数。
- **重开加载 0.6x**：TinyDB 用 C 的 `json` 模块一次性解析，我们逐帧 CRC 校验 + 逐条转成
  紧凑结构，首次打开更慢。换来的是一致性与崩溃恢复能力；内存受限时用
  `mode="disk"`，重开反而快 7～8 倍（见上一节）。
- `all()` 与扫描的加速比被 **Python 对象构造**拉平：结果都要变成 Python dict，两边同量级。
- TinyDB 4.x 没有二级索引（3.x 才有），"有索引"一行对它是全表扫描 + 查询缓存。

## 项目结构

```
crates/core/    纯 Rust 引擎（无 PyO3 依赖，可独立 cargo test）
crates/py/      PyO3 绑定：JSON ↔ Python 转换、GIL 释放、错误映射
python/         TinyDB 形状的薄壳（Query 编译、Document、Index）
tests/          pytest（API / 查询 / 持久化 / 并发 / 参考语义对拍 / 与 TinyDB 对拍）
bench/          基准脚本
examples/       快速上手示例
```

## 已知限制

- 文档全量驻留内存（与 TinyDB 相同的取舍）；适合单机、单库到百万级文档量级。
- 查询单线程执行，不会把一个查询拆到多核；靠的是 Rust 求值 + 释放 GIL。
- 没有事务/回滚：`insert_multiple` 是一次批量追加，崩溃时只保证"记录级"完整。
- 不支持 `$regex` 下推，正则只能走 `matches()`（Python 侧过滤，无法用索引）。
- `Index` 只是句柄，不像 TinyDB 3.x 那样能直接参与比较；请用 `where()` 或 dict 查询。
- 跨进程只做互斥，不支持多进程共享写。
- 索引不覆盖数组字段；对数组做等值比较时走全表扫描。
- **disk 模式**：全表扫描每文档一次解码（本机 ≈7 µs/文档），比 memory 模式慢约 30 倍；
  建索引要全量解码，20 万文档约 1.7 s。以索引查询为主时再选它。
- **disk 模式**的文档缓存固定在 1024 条，尚未暴露成参数。
- tiny 文档（单字段）的常驻成本被每文档固定开销主导：memory ≈200 B、disk ≈60 B 起。
- 大字段（>100 KB 的单条文档）不适合放入库；日志按帧整体读写，没有分块/溢出机制。

## 授权协议

本项目以 **GNU General Public License v3.0（GPL-3.0-only）** 发布，全文见
[LICENSE](LICENSE)。

这意味着：你可以自由使用、修改和分发本软件，但**分发衍生作品时必须同样以 GPL-3.0
开源**，并提供完整源码。若要在闭源产品中使用，需要另行取得商业授权。

Copyright (C) 2026 fastnosql contributors
