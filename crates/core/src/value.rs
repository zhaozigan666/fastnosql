//! Compact document representation.
//!
//! `serde_json::Value` costs ~2.1 KB per small document: every object allocates an
//! `IndexMap` (entries vector + hash table) and every key owns a heap `String`.
//! Field names repeat across thousands of documents, so this representation:
//!
//! - shares field names through an [`Interner`] (`Arc<str>`, one allocation per
//!   distinct name for the whole database),
//! - stores objects as a flat slice of `(key, value)` pairs searched linearly —
//!   documents have a handful of fields, so this beats hashing,
//! - keeps integers as `i64`/`u64` instead of routing everything through `f64`.
//!
//! Serialization follows JSON, so the on-disk log format is unchanged.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::sync::Arc;

use serde::ser::{Serialize, SerializeMap, SerializeSeq, Serializer};
use serde_json::Value as Json;

/// Deduplicates field names. Keys are handed out as `Arc<str>`, so documents
/// share one allocation per distinct field name.
#[derive(Default)]
pub struct Interner {
    names: HashSet<Arc<str>>,
}

impl Interner {
    pub fn new() -> Interner {
        Interner::default()
    }

    pub fn intern(&mut self, name: &str) -> Arc<str> {
        if let Some(existing) = self.names.get(name) {
            return existing.clone();
        }
        let fresh: Arc<str> = Arc::from(name);
        self.names.insert(fresh.clone());
        fresh
    }

    pub fn distinct_names(&self) -> usize {
        self.names.len()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    UInt(u64),
    Float(f64),
    Str(Box<str>),
    Array(Box<[Value]>),
    Obj(Obj),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Obj {
    pairs: Box<[(Arc<str>, Value)]>,
}

impl Obj {
    pub fn from_pairs(pairs: Vec<(Arc<str>, Value)>) -> Obj {
        Obj {
            pairs: pairs.into_boxed_slice(),
        }
    }

    pub fn len(&self) -> usize {
        self.pairs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pairs.is_empty()
    }

    pub fn iter(&self) -> std::slice::Iter<'_, (Arc<str>, Value)> {
        self.pairs.iter()
    }

    pub fn keys(&self) -> impl Iterator<Item = &Arc<str>> {
        self.pairs.iter().map(|(key, _)| key)
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.pairs
            .iter()
            .find(|(name, _)| name.as_ref() == key)
            .map(|(_, value)| value)
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    /// Shallow merge used by `update`/`upsert`: existing keys keep their
    /// position, new keys append.
    pub fn merged(&self, patch: &Obj) -> Obj {
        let mut pairs: Vec<(Arc<str>, Value)> = Vec::with_capacity(self.len() + patch.len());
        for (key, value) in self.iter() {
            match patch.get(key.as_ref()) {
                Some(replacement) => pairs.push((key.clone(), replacement.clone())),
                None => pairs.push((key.clone(), value.clone())),
            }
        }
        for (key, value) in patch.iter() {
            if !self.contains_key(key.as_ref()) {
                pairs.push((key.clone(), value.clone()));
            }
        }
        Obj::from_pairs(pairs)
    }
}

impl Value {
    pub fn is_object(&self) -> bool {
        matches!(self, Value::Obj(_))
    }

    pub fn as_obj(&self) -> Option<&Obj> {
        match self {
            Value::Obj(obj) => Some(obj),
            _ => None,
        }
    }

    /// Resolve a dotted path; containers that are not objects never match.
    pub fn path(&self, segments: &[String]) -> Option<&Value> {
        let mut current = self;
        for segment in segments {
            match current {
                Value::Obj(obj) => current = obj.get(segment)?,
                _ => return None,
            }
        }
        Some(current)
    }

    /// Convert from `serde_json`, interning object keys against `vocab`.
    pub fn from_json(json: &Json, vocab: &mut Interner) -> Value {
        match json {
            Json::Null => Value::Null,
            Json::Bool(flag) => Value::Bool(*flag),
            Json::Number(number) => match (number.as_i64(), number.as_u64()) {
                (Some(int), _) => Value::Int(int),
                (None, Some(uint)) => Value::UInt(uint),
                (None, None) => Value::Float(number.as_f64().unwrap_or(f64::NAN)),
            },
            Json::String(text) => Value::Str(text.as_str().into()),
            Json::Array(items) => Value::Array(
                items
                    .iter()
                    .map(|item| Value::from_json(item, vocab))
                    .collect::<Vec<_>>()
                    .into_boxed_slice(),
            ),
            Json::Object(map) => {
                let mut pairs = Vec::with_capacity(map.len());
                for (key, value) in map {
                    let name = vocab.intern(key);
                    let value = Value::from_json(value, vocab);
                    pairs.push((name, value));
                }
                Value::Obj(Obj::from_pairs(pairs))
            }
        }
    }

    /// Convert without a shared vocabulary; used for transient values such as
    /// query arguments, where key sharing does not pay off.
    pub fn from_json_standalone(json: &Json) -> Value {
        Value::from_json(json, &mut Interner::new())
    }

    /// Escape hatch back to `serde_json` (tests, callers that need serde types).
    pub fn to_json(&self) -> Json {
        match self {
            Value::Null => Json::Null,
            Value::Bool(flag) => Json::Bool(*flag),
            Value::Int(int) => Json::from(*int),
            Value::UInt(uint) => Json::from(*uint),
            Value::Float(real) => Json::from(*real),
            Value::Str(text) => Json::String(text.to_string()),
            Value::Array(items) => Json::Array(items.iter().map(Value::to_json).collect()),
            Value::Obj(obj) => {
                let mut map = serde_json::Map::with_capacity(obj.len());
                for (key, value) in obj.iter() {
                    map.insert(key.to_string(), value.to_json());
                }
                Json::Object(map)
            }
        }
    }
}

/// Total-ordered numeric key. Used by both the matcher and the secondary index so
/// equality/range semantics cannot drift between them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NumKey {
    Integral(i128),
    /// Order-preserving bit pattern of an f64 (see [`ordered_bits`]).
    Real(u64),
}

/// Map f64 onto u64 preserving order. `-0.0` folds onto `0.0` so a stored `-0.0`
/// and a query for `0.0` land on the same key.
pub fn ordered_bits(real: f64) -> u64 {
    let real = if real == 0.0 { 0.0 } else { real };
    let bits = real.to_bits();
    if bits & (1u64 << 63) != 0 {
        !bits
    } else {
        bits | (1u64 << 63)
    }
}

pub fn bits_to_f64(bits: u64) -> f64 {
    let raw = if bits & (1u64 << 63) != 0 {
        bits & !(1u64 << 63)
    } else {
        !bits
    };
    f64::from_bits(raw)
}

impl NumKey {
    pub fn of(value: &Value) -> Option<NumKey> {
        match value {
            Value::Int(int) => Some(NumKey::Integral(*int as i128)),
            Value::UInt(uint) => Some(NumKey::Integral(*uint as i128)),
            Value::Float(real) => Some(NumKey::Real(ordered_bits(*real))),
            _ => None,
        }
    }
}

fn cmp_integral_real(integral: i128, real: f64) -> Ordering {
    if real.is_nan() {
        return Ordering::Equal;
    }
    if real == f64::INFINITY || real >= 1.0e38 {
        return Ordering::Less;
    }
    if real == f64::NEG_INFINITY || real <= -1.0e38 {
        return Ordering::Greater;
    }
    let floor = real.floor();
    match integral.cmp(&(floor as i128)) {
        Ordering::Equal if real > floor => Ordering::Less,
        Ordering::Equal if real < floor => Ordering::Greater,
        other => other,
    }
}

impl Ord for NumKey {
    fn cmp(&self, other: &Self) -> Ordering {
        match (*self, *other) {
            (NumKey::Integral(a), NumKey::Integral(b)) => a.cmp(&b),
            (NumKey::Real(a), NumKey::Real(b)) => a.cmp(&b),
            (NumKey::Integral(a), NumKey::Real(b)) => cmp_integral_real(a, bits_to_f64(b)),
            (NumKey::Real(a), NumKey::Integral(b)) => {
                cmp_integral_real(b, bits_to_f64(a)).reverse()
            }
        }
    }
}

impl PartialOrd for NumKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Exact numeric comparison. Integers beyond 2^53 (snowflake ids, nanosecond
/// timestamps) must not collapse onto the same f64.
pub fn cmp_numeric(left: &Value, right: &Value) -> Option<Ordering> {
    Some(NumKey::of(left)?.cmp(&NumKey::of(right)?))
}

/// Ordering across JSON types, using the same rules as the reference matcher:
/// numbers with numbers, strings with strings, booleans with booleans, null equal
/// to null. Anything else is not comparable.
pub fn cmp_values(left: &Value, right: &Value) -> Option<Ordering> {
    match (left, right) {
        (Value::Int(_) | Value::UInt(_) | Value::Float(_), _) => cmp_numeric(left, right),
        (Value::Str(a), Value::Str(b)) => Some(a.cmp(b)),
        (Value::Bool(a), Value::Bool(b)) => Some(a.cmp(b)),
        (Value::Null, Value::Null) => Some(Ordering::Equal),
        _ => None,
    }
}

pub fn eq_values(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Int(_) | Value::UInt(_) | Value::Float(_), _) => {
            cmp_numeric(left, right) == Some(Ordering::Equal)
        }
        _ => left == right,
    }
}

impl Serialize for Value {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Value::Null => serializer.serialize_unit(),
            Value::Bool(flag) => serializer.serialize_bool(*flag),
            Value::Int(int) => serializer.serialize_i64(*int),
            Value::UInt(uint) => serializer.serialize_u64(*uint),
            Value::Float(real) => serializer.serialize_f64(*real),
            Value::Str(text) => serializer.serialize_str(text),
            Value::Array(items) => {
                let mut seq = serializer.serialize_seq(Some(items.len()))?;
                for item in items.iter() {
                    seq.serialize_element(item)?;
                }
                seq.end()
            }
            Value::Obj(obj) => {
                let mut map = serializer.serialize_map(Some(obj.len()))?;
                for (key, value) in obj.iter() {
                    map.serialize_entry(key.as_ref(), value)?;
                }
                map.end()
            }
        }
    }
}
