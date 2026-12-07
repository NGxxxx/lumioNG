//! `$group` form codec. Port of `group.ts`.

use serde_json::{Map, Value};

use super::field_path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupOp {
    Count,
    Sum,
    Avg,
    Min,
    Max,
    First,
    Last,
    Push,
    AddToSet,
}

impl GroupOp {
    pub fn as_str(self) -> &'static str {
        match self {
            GroupOp::Count => "count",
            GroupOp::Sum => "sum",
            GroupOp::Avg => "avg",
            GroupOp::Min => "min",
            GroupOp::Max => "max",
            GroupOp::First => "first",
            GroupOp::Last => "last",
            GroupOp::Push => "push",
            GroupOp::AddToSet => "addToSet",
        }
    }
    fn from_operator(op: &str) -> Option<Self> {
        Some(match op {
            "$sum" => GroupOp::Sum,
            "$avg" => GroupOp::Avg,
            "$min" => GroupOp::Min,
            "$max" => GroupOp::Max,
            "$first" => GroupOp::First,
            "$last" => GroupOp::Last,
            "$push" => GroupOp::Push,
            "$addToSet" => GroupOp::AddToSet,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Accumulator {
    pub name: String,
    pub op: GroupOp,
    /// `None` for `Count`.
    pub field: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupModel {
    /// `None` = `_id: null` (all documents).
    pub by: Option<Vec<String>>,
    pub accumulators: Vec<Accumulator>,
}

fn last_segment(f: &str) -> &str {
    f.rsplit('.').next().unwrap_or(f)
}

/// `Some(None)` = `_id: null`; `None` = unsupported.
fn parse_by(id: &Value) -> Option<Option<Vec<String>>> {
    if id.is_null() {
        return Some(None);
    }
    if let Some(single) = field_path(id) {
        return Some(Some(vec![single]));
    }
    let o = id.as_object()?;
    // a single-key object would rebuild as "$f" (not identical) → unsupported
    if o.len() < 2 {
        return None;
    }
    o.iter()
        .map(|(k, v)| field_path(v).filter(|f| last_segment(f) == k))
        .collect::<Option<Vec<_>>>()
        .map(Some)
}

pub fn parse_group(body: &Value) -> Option<GroupModel> {
    let o = body.as_object()?;
    // `_id` must be the first key: build always emits it first (key order is part of the law)
    let mut it = o.iter();
    let (k0, id) = it.next()?;
    if k0 != "_id" {
        return None;
    }
    let by = parse_by(id)?;
    let mut accumulators = Vec::new();
    for (name, acc) in it {
        let a = acc.as_object()?;
        if a.len() != 1 {
            return None;
        }
        let (op_name, operand) = a.iter().next()?;
        if op_name == "$sum" && operand.as_f64() == Some(1.0) {
            accumulators.push(Accumulator { name: name.clone(), op: GroupOp::Count, field: None });
            continue;
        }
        let op = GroupOp::from_operator(op_name)?;
        let f = field_path(operand)?;
        accumulators.push(Accumulator { name: name.clone(), op, field: Some(f) });
    }
    Some(GroupModel { by, accumulators })
}

pub fn build_group(m: &GroupModel) -> Value {
    let mut out = Map::new();
    let id = match m.by.as_deref() {
        None | Some([]) => Value::Null,
        Some([one]) => Value::from(format!("${one}")),
        Some(many) => {
            Value::Object(many.iter().map(|f| (last_segment(f).to_string(), Value::from(format!("${f}")))).collect())
        }
    };
    out.insert("_id".into(), id);
    for a in &m.accumulators {
        let mut acc = Map::new();
        if a.op == GroupOp::Count {
            acc.insert("$sum".into(), Value::from(1));
        } else {
            acc.insert(format!("${}", a.op.as_str()), Value::from(format!("${}", a.field.as_deref().unwrap_or(""))));
        }
        out.insert(a.name.clone(), Value::Object(acc));
    }
    Value::Object(out)
}

pub fn summarize_group(m: &GroupModel) -> String {
    let by = match m.by.as_deref() {
        Some(b) if !b.is_empty() => format!("by {}", b.join(", ")),
        _ => "all documents".into(),
    };
    if m.accumulators.is_empty() {
        return by;
    }
    let accs: Vec<String> = m
        .accumulators
        .iter()
        .map(|a| match a.op {
            GroupOp::Count => "count".into(),
            op => format!("{}({})", op.as_str(), a.field.as_deref().unwrap_or("")),
        })
        .collect();
    format!("{by} · {}", accs.join(", "))
}
