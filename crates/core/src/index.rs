//! Sorted secondary index.
//!
//! One structure serves both equality and range lookups: keys are ordered
//! (`Null < Bool < Num < Str`), so `eq` is a point lookup and `range` is a
//! `BTreeMap` slice. A separate hash index would only duplicate this with no
//! gain at the document counts this engine targets.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;
use std::sync::Arc;

use crate::value::{NumKey, Value};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum IndexKey {
    Null,
    Bool(bool),
    Num(NumKey),
    Str(String),
}

/// `None` for arrays/objects: containers are not indexable, queries touching
/// them always fall back to a scan (the planner verifies every candidate anyway).
pub fn key_of(value: &Value) -> Option<IndexKey> {
    match value {
        Value::Null => Some(IndexKey::Null),
        Value::Bool(flag) => Some(IndexKey::Bool(*flag)),
        Value::Int(_) | Value::UInt(_) | Value::Float(_) => NumKey::of(value).map(IndexKey::Num),
        Value::Str(text) => Some(IndexKey::Str(text.to_string())),
        Value::Array(_) | Value::Obj(_) => None,
    }
}

pub fn split_path(path: &str) -> Vec<String> {
    path.split('.').map(|s| s.to_string()).collect()
}

#[derive(Clone, Debug)]
pub struct SortedIndex {
    pub path: String,
    pub segments: Vec<String>,
    map: BTreeMap<IndexKey, BTreeSet<u64>>,
}

impl SortedIndex {
    pub fn new(path: &str) -> SortedIndex {
        SortedIndex {
            path: path.to_string(),
            segments: split_path(path),
            map: BTreeMap::new(),
        }
    }

    pub fn rebuild(&mut self, docs: &BTreeMap<u64, Arc<Value>>) {
        self.map.clear();
        for (id, doc) in docs {
            if let Some(key) = doc.path(&self.segments).and_then(key_of) {
                self.map.entry(key).or_default().insert(*id);
            }
        }
    }

    pub fn insert(&mut self, id: u64, doc: &Value) {
        if let Some(key) = doc.path(&self.segments).and_then(key_of) {
            self.map.entry(key).or_default().insert(id);
        }
    }

    pub fn remove(&mut self, id: u64, doc: &Value) {
        if let Some(key) = doc.path(&self.segments).and_then(key_of) {
            if let Some(ids) = self.map.get_mut(&key) {
                ids.remove(&id);
                if ids.is_empty() {
                    self.map.remove(&key);
                }
            }
        }
    }

    pub fn clear(&mut self) {
        self.map.clear();
    }

    pub fn distinct_keys(&self) -> usize {
        self.map.len()
    }

    pub fn eq(&self, key: &IndexKey) -> Option<&BTreeSet<u64>> {
        self.map.get(key)
    }

    pub fn range(&self, lo: Bound<IndexKey>, hi: Bound<IndexKey>) -> BTreeSet<u64> {
        if bounds_are_empty(&lo, &hi) {
            return BTreeSet::new();
        }
        let mut out = BTreeSet::new();
        for ids in self.map.range((lo, hi)).map(|(_, ids)| ids) {
            out.extend(ids);
        }
        out
    }
}

fn bounds_are_empty(lo: &Bound<IndexKey>, hi: &Bound<IndexKey>) -> bool {
    let (Bound::Included(a) | Bound::Excluded(a)) = lo else {
        return false;
    };
    match hi {
        Bound::Included(b) => a > b,
        Bound::Excluded(b) => a >= b,
        Bound::Unbounded => false,
    }
}
