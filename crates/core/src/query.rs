//! Query tree: parsing, matching, and index-assisted candidate planning.
//!
//! There is exactly one accepted grammar (the "normalized" form below); the
//! Python layer translates both TinyDB-style expressions and Mongo-style dicts
//! into it, so query semantics live in one place.
//!
//! ```text
//! query     := {}                       // match all
//!            | {"$and": [query, ...]}
//!            | {"$or":  [query, ...]}
//!            | {"$not": query}
//!            | {"$field": {"path": ["a","b"], <op>: value, ...}}
//!            | {"a.b": value_or_op_object, ...}   // sugar for $and of $field
//! op        := $eq $ne $gt $gte $lt $lte $in $nin $exists
//! ```

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap};

use serde_json::{Map as JsonMap, Value as Json};

use crate::error::{Error, Result};
use crate::index::{key_of, split_path, IndexKey, SortedIndex};
use crate::value::{cmp_values, eq_values, Value};

#[derive(Debug, Clone)]
pub enum Pred {
    Eq(Value),
    Ne(Value),
    Gt(Value),
    Gte(Value),
    Lt(Value),
    Lte(Value),
    Any(Vec<Value>),
    NoneOf(Vec<Value>),
    Exists(bool),
}

#[derive(Debug)]
pub enum Node {
    All,
    Field { segments: Vec<String>, preds: Vec<Pred> },
    And(Vec<Node>),
    Or(Vec<Node>),
    Not(Box<Node>),
}

pub fn path_key(segments: &[String]) -> String {
    segments.join(".")
}

/* -------------------------------- parsing ------------------------------- */

pub fn parse(json: &Json) -> Result<Node> {
    let Json::Object(map) = json else {
        return Err(Error::BadQuery("query must be a JSON object".into()));
    };
    if map.is_empty() {
        return Ok(Node::All);
    }
    if map.len() == 1 {
        if let Some(inner) = map.get("$and") {
            let children = parse_list(inner)?;
            return Ok(if children.is_empty() {
                Node::All
            } else {
                Node::And(children)
            });
        }
        if let Some(inner) = map.get("$or") {
            let children = parse_list(inner)?;
            return Ok(if children.is_empty() {
                Node::And(Vec::new())
            } else {
                Node::Or(children)
            });
        }
        if let Some(inner) = map.get("$not") {
            return Ok(Node::Not(Box::new(parse(inner)?)));
        }
        if let Some(inner) = map.get("$field") {
            return parse_field_node(inner);
        }
    }
    let mut nodes = Vec::with_capacity(map.len());
    for (key, val) in map {
        if key.starts_with('$') {
            return Err(Error::BadQuery(format!(
                "operator {key:?} cannot be combined with other keys"
            )));
        }
        nodes.push(parse_field_value(&split_path(key), val)?);
    }
    if nodes.len() == 1 {
        Ok(nodes.pop().expect("non-empty"))
    } else {
        Ok(Node::And(nodes))
    }
}

fn parse_list(json: &Json) -> Result<Vec<Node>> {
    let Json::Array(items) = json else {
        return Err(Error::BadQuery("$and/$or expect an array".into()));
    };
    items.iter().map(parse).collect()
}

fn parse_field_value(segments: &[String], json: &Json) -> Result<Node> {
    let preds = match json {
        Json::Object(map) if map.keys().any(|k| k.starts_with('$')) => parse_preds(map)?,
        other => vec![Pred::Eq(Value::from_json_standalone(other))],
    };
    Ok(Node::Field {
        segments: segments.to_vec(),
        preds,
    })
}

fn parse_field_node(json: &Json) -> Result<Node> {
    let Json::Object(map) = json else {
        return Err(Error::BadQuery("$field expects an object".into()));
    };
    let segments = match map.get("path") {
        Some(Json::String(text)) => split_path(text),
        Some(Json::Array(parts)) => parts
            .iter()
            .map(|part| part.as_str().map(|text| text.to_string()))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| Error::BadQuery("$field.path must hold strings".into()))?,
        _ => {
            return Err(Error::BadQuery(
                "$field requires \"path\": string or array of strings".into(),
            ))
        }
    };
    let preds = parse_preds(map)?;
    if preds.is_empty() {
        return Err(Error::BadQuery("$field needs at least one operator".into()));
    }
    Ok(Node::Field { segments, preds })
}

fn predicate_arg(json: &Json) -> Value {
    Value::from_json_standalone(json)
}

fn parse_preds(map: &JsonMap<String, Json>) -> Result<Vec<Pred>> {
    let mut preds = Vec::new();
    for (op, arg) in map {
        let pred = match op.as_str() {
            "path" => continue,
            "$eq" => Pred::Eq(predicate_arg(arg)),
            "$ne" => Pred::Ne(predicate_arg(arg)),
            "$gt" => Pred::Gt(predicate_arg(arg)),
            "$gte" => Pred::Gte(predicate_arg(arg)),
            "$lt" => Pred::Lt(predicate_arg(arg)),
            "$lte" => Pred::Lte(predicate_arg(arg)),
            "$in" | "$nin" => {
                let Json::Array(items) = arg else {
                    return Err(Error::BadQuery(format!("{op} expects an array")));
                };
                let values: Vec<Value> = items.iter().map(predicate_arg).collect();
                if op == "$in" {
                    Pred::Any(values)
                } else {
                    Pred::NoneOf(values)
                }
            }
            "$exists" => Pred::Exists(
                arg.as_bool()
                    .ok_or_else(|| Error::BadQuery("$exists expects a boolean".into()))?,
            ),
            other => {
                return Err(Error::BadQuery(format!("unsupported operator {other:?}")));
            }
        };
        preds.push(pred);
    }
    Ok(preds)
}

/* ------------------------------- matching ------------------------------- */

fn pred_matches(pred: &Pred, actual: &Value) -> bool {
    match pred {
        Pred::Eq(want) => eq_values(actual, want),
        Pred::Ne(want) => !eq_values(actual, want),
        Pred::Gt(want) => cmp_values(actual, want) == Some(Ordering::Greater),
        Pred::Gte(want) => matches!(
            cmp_values(actual, want),
            Some(Ordering::Greater | Ordering::Equal)
        ),
        Pred::Lt(want) => cmp_values(actual, want) == Some(Ordering::Less),
        Pred::Lte(want) => matches!(
            cmp_values(actual, want),
            Some(Ordering::Less | Ordering::Equal)
        ),
        Pred::Any(values) => values.iter().any(|want| eq_values(actual, want)),
        Pred::NoneOf(values) => !values.iter().any(|want| eq_values(actual, want)),
        Pred::Exists(flag) => *flag,
    }
}

/// Predicates that a missing field satisfies. Everything else fails closed.
fn matches_missing(pred: &Pred) -> bool {
    matches!(pred, Pred::Ne(_) | Pred::NoneOf(_) | Pred::Exists(false))
}

pub fn matches(node: &Node, doc: &Value) -> bool {
    match node {
        Node::All => true,
        Node::Field { segments, preds } => match doc.path(segments) {
            None => preds.iter().all(matches_missing),
            Some(actual) => preds.iter().all(|pred| pred_matches(pred, actual)),
        },
        Node::And(nodes) => nodes.iter().all(|child| matches(child, doc)),
        Node::Or(nodes) => nodes.iter().any(|child| matches(child, doc)),
        Node::Not(inner) => !matches(inner, doc),
    }
}

/* -------------------------------- planning ------------------------------ */

/// Candidate document ids from a secondary index, or `None` when a scan is the
/// only option. The result is always a *superset* of the true match set, so the
/// caller still runs [`matches`] on every candidate.
pub fn plan(node: &Node, indexes: &HashMap<String, SortedIndex>) -> Option<BTreeSet<u64>> {
    match node {
        Node::All | Node::Not(_) => None,
        Node::Field { segments, preds } => {
            let idx = indexes.get(&path_key(segments))?;
            let mut acc: Option<BTreeSet<u64>> = None;
            for pred in preds {
                if let Some(set) = index_set(idx, pred) {
                    acc = Some(match acc {
                        None => set,
                        Some(prev) => prev.intersection(&set).copied().collect(),
                    });
                }
            }
            acc
        }
        Node::And(nodes) => {
            let mut acc: Option<BTreeSet<u64>> = None;
            for child in nodes {
                if let Some(set) = plan(child, indexes) {
                    acc = Some(match acc {
                        None => set,
                        Some(prev) => prev.intersection(&set).copied().collect(),
                    });
                }
            }
            acc
        }
        Node::Or(nodes) => {
            let mut acc = BTreeSet::new();
            for child in nodes {
                acc.extend(plan(child, indexes)?);
            }
            Some(acc)
        }
    }
}

fn index_set(idx: &SortedIndex, pred: &Pred) -> Option<BTreeSet<u64>> {
    match pred {
        Pred::Eq(want) => {
            let key = key_of(want)?;
            Some(idx.eq(&key).cloned().unwrap_or_default())
        }
        Pred::Any(values) => {
            if values.is_empty() {
                return Some(BTreeSet::new());
            }
            let mut out = BTreeSet::new();
            let mut hit = false;
            for want in values {
                if let Some(key) = key_of(want) {
                    hit = true;
                    if let Some(ids) = idx.eq(&key) {
                        out.extend(ids);
                    }
                }
            }
            hit.then_some(out)
        }
        Pred::Gt(want) | Pred::Gte(want) | Pred::Lt(want) | Pred::Lte(want) => {
            let key: IndexKey = key_of(want)?;
            use std::ops::Bound;
            let (lo, hi) = match pred {
                Pred::Gt(_) => (Bound::Excluded(key), Bound::Unbounded),
                Pred::Gte(_) => (Bound::Included(key), Bound::Unbounded),
                Pred::Lt(_) => (Bound::Unbounded, Bound::Excluded(key)),
                _ => (Bound::Unbounded, Bound::Included(key)),
            };
            Some(idx.range(lo, hi))
        }
        Pred::Ne(_) | Pred::NoneOf(_) | Pred::Exists(_) => None,
    }
}
