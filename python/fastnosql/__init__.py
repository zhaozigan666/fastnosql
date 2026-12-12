"""fastnosql — a Rust-backed, dependency-free document store with a TinyDB-shaped API."""

from ._fastnosql import __version__
from .database import Database, Document, Index, Table
from .queries import Query, match_ir, where

__all__ = [
    "Database",
    "Table",
    "Document",
    "Index",
    "Query",
    "where",
    "match_ir",
    "__version__",
]
