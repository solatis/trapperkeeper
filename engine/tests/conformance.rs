//! Runs the fixtures of `conformance/` against the engine. Each field of an
//! entry runs in every column form that can hold its values, as one batch and
//! as single records, and every record must get the outcome that the entry
//! expects (ADR-0006). A column form is a column type, layout and marking, as
//! `conformance/AGENTS.md` explains. `batches` pairs the forms of two fields
//! by their index, so not every pair of forms meets.

// The runner builds half-precision columns (ADR-0036).
#![feature(f16)]

mod batch;
mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::PathBuf;

use proptest::collection::vec;
use proptest::prelude::*;
use serde::Deserialize;
use serde_json::{Map, Value as JsonValue, json};
use trapperkeeper_engine::exec::{BindError, Fault, Outcome, Outcomes};
use trapperkeeper_engine::plan::{Unsupported, plan};
use trapperkeeper_engine::{Expr, Rule, Segment, validate};
use uuid::Uuid;

use batch::{
    Elements, Field, ListLayout, ListValues, Mark, Table, Value, Values, Width, float_as, int_as,
    texts_elements,
};
use common::{OffsetType, TextBuffers, TextLayout, column_text, observing, packed};

/// The directory of the fixture files, beside the engine's directory.
const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../conformance");

/// The name of a fault in a fixture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum FaultName {
    Incompatible,
    Unordered,
    NotBoolean,
}

impl From<Fault> for FaultName {
    fn from(f: Fault) -> Self {
        // The match names every variant of `Fault`, so it stops compiling when
        // the engine adds a fault and the names of the fixtures fall behind.
        match f {
            Fault::Incompatible => Self::Incompatible,
            Fault::Unordered => Self::Unordered,
            Fault::NotBoolean => Self::NotBoolean,
        }
    }
}

/// The outcome of a record as a fixture writes it in JSON: `"matched"`,
/// `"not matched"` or `{"fault": "unordered"}`. The runner converts the
/// outcome that the engine gave into this type to compare the two.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
enum FixtureOutcome {
    #[serde(rename = "matched")]
    Matched,
    #[serde(rename = "not matched")]
    NotMatched,
    #[serde(rename = "fault")]
    Fault(FaultName),
}

impl From<Outcome> for FixtureOutcome {
    fn from(o: Outcome) -> Self {
        match o {
            Outcome::Matched => Self::Matched,
            Outcome::NotMatched => Self::NotMatched,
            Outcome::NotEvaluated(f) => Self::Fault(f.into()),
        }
    }
}

/// A record of an entry: its fields and the outcome it expects.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    values: Map<String, JsonValue>,
    outcome: FixtureOutcome,
}

/// One entry of a fixture file: a note on what it checks, the rule, and its
/// records.
#[derive(Debug, Deserialize)]
// A misspelled property fails the file and is not read as absent (ADR-0006).
#[serde(deny_unknown_fields)]
struct Entry {
    note: String,
    rule: Rule,
    records: Vec<Record>,
}

/// The type of the values of a field. A column holds values of one type.
// The order lets a set of types print the same way in every message of
// `Refusal::Mixed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ValueType {
    Int,
    Float,
    Bool,
    Text,
    List,
}

impl ValueType {
    /// Returns the type of `v`, or `None` for a null.
    fn of(v: &Value) -> Option<Self> {
        match v {
            Value::Int(_) => Some(Self::Int),
            Value::Float(..) => Some(Self::Float),
            Value::Bool(_) => Some(Self::Bool),
            Value::Text(_) => Some(Self::Text),
            Value::List(_) => Some(Self::List),
            Value::Null => None,
        }
    }
}

/// Why the runner refused an entry or a field, with the value that caused it
/// where there is one. A refused entry fails the suite, because a fixture
/// that does not run specifies nothing.
#[derive(Debug)]
enum Refusal {
    NoRecords,
    Invalid(trapperkeeper_engine::Error),
    // A sample rate and a scope decide whether a sensor applies a rule to a
    // record at all, so the outcome of a record would depend on more than
    // the rule (ADR-0033).
    Sampled(f64),
    Scoped(BTreeMap<String, String>),
    Unplanned(Unsupported),
    Unbound(BindError),
    IndexPath(Vec<Segment>),
    ScalarOnPath {
        field: Vec<Segment>,
        value: JsonValue,
    },
    ObjectValue {
        field: Vec<Segment>,
        value: JsonValue,
    },
    NestedList {
        field: Vec<Segment>,
        value: JsonValue,
    },
    Mixed {
        field: Vec<Segment>,
        types: Vec<ValueType>,
    },
    NoIntType {
        field: Vec<Segment>,
        smallest: i128,
        largest: i128,
    },
    ElementOutsideI64 {
        field: Vec<Segment>,
        element: i128,
    },
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoRecords => write!(f, "the entry has no records"),
            Self::Invalid(e) => write!(f, "validation refuses the rule: {e:?}"),
            Self::Sampled(rate) => write!(f, "the rule has the sample rate {rate}, below 1"),
            Self::Scoped(tags) => write!(f, "the rule has the scope tags {tags:?}"),
            Self::Unplanned(e) => write!(f, "the planner refuses the rule: {e}"),
            Self::Unbound(e) => write!(f, "bind refuses the rule: {e}"),
            Self::IndexPath(p) => write!(f, "the path {p:?} holds an index"),
            Self::ScalarOnPath { field, value } => {
                write!(f, "the path {field:?} meets {value}, which is no object")
            }
            Self::ObjectValue { field, value } => {
                write!(f, "the field {field:?} holds the object {value}")
            }
            Self::NestedList { field, value } => {
                write!(
                    f,
                    "the field {field:?} holds a list of lists or objects: {value}"
                )
            }
            Self::Mixed { field, types } => {
                write!(f, "the field {field:?} holds values of the types {types:?}")
            }
            Self::NoIntType {
                field,
                smallest,
                largest,
            } => write!(
                f,
                "no int type holds the ints of {field:?}, from {smallest} to {largest}"
            ),
            Self::ElementOutsideI64 { field, element } => write!(
                f,
                "the field {field:?} holds the element {element}, which the `i64` element column cannot hold"
            ),
        }
    }
}

/// Returns the value at `path` in `record`, or `None` when the record leaves
/// out a key of the path. When the path meets `null` before its last key, the
/// value is `null`. Returns a refusal for a path with an index, and for a path
/// that meets a number, a text, a boolean or a list before its last key.
fn value_at<'a>(
    record: &'a Map<String, JsonValue>,
    path: &[Segment],
) -> Result<Option<&'a JsonValue>, Refusal> {
    // An adapter is the code that reads the fields of a source, such as a
    // DataFrame. No adapter defines yet how an index reads a source, so the
    // runner refuses the path.
    if path.iter().any(|s| matches!(s, Segment::Index(_))) {
        return Err(Refusal::IndexPath(path.to_vec()));
    }
    let mut object = record;
    for (k, segment) in path.iter().enumerate() {
        let Segment::Key(key) = segment else {
            unreachable!("the guard above refuses every index")
        };
        let Some(value) = object.get(key) else {
            return Ok(None);
        };
        if k + 1 == path.len() {
            return Ok(Some(value));
        }
        object = match value {
            JsonValue::Object(o) => o,
            JsonValue::Null => return Ok(Some(value)),
            // `a.b` over `{"a": 5}` reads a field of a number, and no adapter
            // defines yet what that gives.
            _ => {
                return Err(Refusal::ScalarOnPath {
                    field: path.to_vec(),
                    value: value.clone(),
                });
            }
        };
    }
    unreachable!("a planned field has a path of at least one key")
}

/// Converts a JSON value of a record into the value of a field. Returns a
/// refusal for an object and for a list that holds a list or an object.
fn parse_value(json: &JsonValue, field: &[Segment]) -> Result<Value, Refusal> {
    Ok(match json {
        JsonValue::Null => Value::Null,
        JsonValue::Bool(b) => Value::Bool(*b),
        // serde_json keeps `5` an int and `5.0` a float, and an int above
        // `i64::MAX` arrives as a `u64`. A JSON float is an `f64`, so a parsed
        // float has the width `F64`.
        JsonValue::Number(n) => match (n.as_i64(), n.as_u64()) {
            (Some(i), _) => Value::Int(i.into()),
            (None, Some(u)) => Value::Int(u.into()),
            (None, None) => Value::Float(n.as_f64().expect("a JSON number"), Width::F64),
        },
        JsonValue::String(t) => Value::Text(t.clone()),
        // The column of a list's elements holds scalars only, so a list whose
        // element is a list or an object is refused.
        JsonValue::Array(items) => Value::List(
            items
                .iter()
                .map(|item| match item {
                    JsonValue::Array(_) | JsonValue::Object(_) => Err(Refusal::NestedList {
                        field: field.to_vec(),
                        value: json.clone(),
                    }),
                    scalar => parse_value(scalar, field),
                })
                .collect::<Result<_, _>>()?,
        ),
        JsonValue::Object(_) => {
            return Err(Refusal::ObjectValue {
                field: field.to_vec(),
                value: json.clone(),
            });
        }
    })
}

/// Returns the values of the field at `path` in each record, or `None` when
/// no record holds the field, which gives it no column.
fn field_values(records: &[Record], path: &[Segment]) -> Result<Option<Vec<Value>>, Refusal> {
    let found = records
        .iter()
        .map(|r| value_at(&r.values, path))
        .collect::<Result<Vec<_>, _>>()?;
    // A field that every record leaves out has no column, and a field that
    // some record holds as `null` gets a column of nulls. Once some record
    // holds the field, a record that leaves it out reads as a null, because
    // a missing value is a null (ADR-0005).
    if found.iter().all(Option::is_none) {
        return Ok(None);
    }
    found
        .into_iter()
        .map(|v| v.map_or(Ok(Value::Null), |v| parse_value(v, path)))
        .collect::<Result<_, _>>()
        .map(Some)
}

/// Returns the one type of `values`, or `None` when every value is a null.
/// Returns a refusal when two types occur, as `1` and `"a"` do, or `1` and
/// `2.5`, because a column holds either ints or floats.
fn one_type<'v>(
    values: impl IntoIterator<Item = &'v Value>,
    field: &[Segment],
) -> Result<Option<ValueType>, Refusal> {
    let types: BTreeSet<ValueType> = values.into_iter().filter_map(ValueType::of).collect();
    if types.len() > 1 {
        return Err(Refusal::Mixed {
            field: field.to_vec(),
            types: types.into_iter().collect(),
        });
    }
    Ok(types.first().copied())
}

/// Returns every marking that can say which records have a value. `Never`
/// is among them only when every record has one.
fn markings(present: &[bool]) -> Vec<Mark> {
    let never = present.iter().all(|&p| p).then_some(Mark::Never);
    // One bitmap starts at a byte and one in the middle of it, as a slice of
    // an Arrow array does.
    never
        .into_iter()
        .chain([Mark::Bitmap(0), Mark::Bitmap(3), Mark::ByteMask])
        .collect()
}

/// Converts `ints` to the int type `T`, with 0 for a record without a value,
/// or returns `None` when a value does not fit `T`.
fn ints_as<T: TryFrom<i128> + Default>(ints: &[Option<i128>]) -> Option<Vec<T>> {
    ints.iter()
        .map(|i| i.map_or(Some(T::default()), |i| T::try_from(i).ok()))
        .collect()
}

/// Returns the int columns of `ints`, one for each int type that holds
/// every value. A record without a value takes 0.
fn int_columns(ints: &[Option<i128>]) -> Vec<Values> {
    // A type that cannot hold a value drops out, so `300` keeps only the types
    // from `i16` and `u16` up, and `-1` drops every unsigned type.
    [
        ints_as(ints).map(Values::I8),
        ints_as(ints).map(Values::I16),
        ints_as(ints).map(Values::I32),
        ints_as(ints).map(Values::I64),
        ints_as(ints).map(Values::U8),
        ints_as(ints).map(Values::U16),
        ints_as(ints).map(Values::U32),
        ints_as(ints).map(Values::U64),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// Returns the number literals of the expression `e`, its `Int` and `Float`
/// nodes.
fn number_literals(e: &Expr) -> Vec<Expr> {
    // The match names every kind of node without a wildcard, so a new kind
    // stops the runner from compiling until the runner reads its literals.
    match e {
        Expr::Int(_) | Expr::Float(_) => vec![e.clone()],
        // `Element` names the element of a quantifier by a path and holds no
        // expression.
        Expr::None | Expr::Bool(_) | Expr::Text(_) | Expr::Field(_) | Expr::Element { .. } => {
            Vec::new()
        }
        // The pattern of a regular expression is a text and holds no number.
        Expr::ReSearch { text, .. }
        | Expr::ReMatch { text, .. }
        | Expr::ReFullmatch { text, .. } => number_literals(text),
        Expr::Not(x)
        | Expr::IsNone(x)
        | Expr::IsNotNone(x)
        | Expr::Neg(x)
        | Expr::Len(x)
        | Expr::Upper(x)
        | Expr::Lower(x)
        | Expr::Strip(x)
        | Expr::LStrip(x)
        | Expr::RStrip(x)
        | Expr::IsDigit(x)
        | Expr::IsAlpha(x)
        | Expr::IsAlnum(x)
        | Expr::IsSpace(x)
        | Expr::IsUpper(x)
        | Expr::IsLower(x)
        | Expr::IsAscii(x)
        // `IsInstance` also holds type names, which are no numbers.
        | Expr::IsInstance { value: x, .. } => number_literals(x),
        Expr::And(items) | Expr::Or(items) | Expr::List(items) => {
            items.iter().flat_map(number_literals).collect()
        }
        Expr::Eq(l, r)
        | Expr::Ne(l, r)
        | Expr::Lt(l, r)
        | Expr::Le(l, r)
        | Expr::Gt(l, r)
        | Expr::Ge(l, r)
        | Expr::In(l, r)
        | Expr::NotIn(l, r)
        | Expr::Add(l, r)
        | Expr::Sub(l, r)
        | Expr::Mul(l, r)
        | Expr::Div(l, r)
        | Expr::Mod(l, r)
        | Expr::StartsWith(l, r)
        | Expr::EndsWith(l, r)
        // A quantifier also holds the name of its element, which is a text.
        | Expr::Any {
            list: l, test: r, ..
        }
        | Expr::All {
            list: l, test: r, ..
        } => [number_literals(l), number_literals(r)].concat(),
        Expr::If {
            test,
            then,
            otherwise,
        } => [
            number_literals(test),
            number_literals(then),
            number_literals(otherwise),
        ]
        .concat(),
    }
}

/// Returns the float columns of `floats`: `f64`, and `f16` and `f32` where
/// every value converts to that width and back to itself, and every literal
/// in `literals` rounds to that width as it rounds to `f64`. `literals` holds
/// `Int` and `Float` nodes only, as `number_literals` gives them.
#[expect(
    clippy::cast_possible_truncation,
    reason = "a width is built only where its values convert back exactly"
)]
fn float_columns(floats: &[Option<f64>], literals: &[Expr]) -> Vec<Values> {
    // A round trip is exact when it gives back the same bits, the sign of a
    // zero included.
    let same = |a: f64, b: f64| a.to_bits() == b.to_bits();
    let fits = |w| {
        floats.iter().flatten().all(|&x| same(float_as(x, w), x))
            // A literal rounds to the width of the column it meets, so
            // `x < 0.1` over 0.0999755859375 matches on `f64` and not on
            // `f16`. `float_as` and `int_as` round as the executor does. The
            // runner checks every literal of the rule, also one that meets
            // another field, which can leave out a width that would hold.
            && literals.iter().all(|l| match l {
                Expr::Int(i) => same(int_as(*i, w), int_as(*i, Width::F64)),
                Expr::Float(x) => same(float_as(*x, w), *x),
                _ => unreachable!("`number_literals` gives numbers only"),
            })
    };
    let f64s: Vec<f64> = floats.iter().map(|x| x.unwrap_or(0.0)).collect();
    // `2.5` builds all three widths, and `0.1` builds `f64` only, because 0.1
    // rounds in `f16` and `f32`.
    let mut columns = Vec::new();
    if fits(Width::F16) {
        columns.push(Values::F16(f64s.iter().map(|&x| x as f16).collect()));
    }
    if fits(Width::F32) {
        columns.push(Values::F32(f64s.iter().map(|&x| x as f32).collect()));
    }
    columns.push(Values::F64(f64s));
    columns
}

/// Returns the boolean columns of `bools`, as bytes and as bits.
fn bool_columns(bools: &[Option<bool>]) -> Vec<Values> {
    let filled: Vec<bool> = bools.iter().map(|b| b.unwrap_or(false)).collect();
    vec![
        Values::BoolBytes(filled.iter().map(|&b| u8::from(b)).collect()),
        // The bits of the values start at bit 0. The marking, which `markings`
        // varies, says which records have a value.
        Values::BoolBits(filled.clone(), packed(&filled, 0)),
    ]
}

/// The text layouts that the runner builds, one setting each. A lead of 1
/// puts a byte before the first text, a step of 2 puts a filler between two
/// rows, a slack of 0 lets the longest text fill its cell, and a slack of 1
/// leaves a zero after it. The property tests of `evaluation.rs` draw the
/// other settings.
const TEXT_LAYOUTS: [TextLayout; 8] = [
    TextLayout::Offsets {
        lead: 1,
        offset: OffsetType::I32,
    },
    TextLayout::Offsets {
        lead: 1,
        offset: OffsetType::I64,
    },
    TextLayout::Offsets {
        lead: 1,
        offset: OffsetType::U32,
    },
    TextLayout::Offsets {
        lead: 1,
        offset: OffsetType::U64,
    },
    TextLayout::Views,
    TextLayout::Pieces { step: 2 },
    TextLayout::Bytes { slack: 0, step: 2 },
    TextLayout::Utf32 { slack: 1, step: 1 },
];

/// Returns the text columns of `texts`, one per layout in `TEXT_LAYOUTS`. The
/// fixed-width cells of numpy `S` and `U` arrays are left out where a text
/// ends in U+0000.
fn text_columns(texts: &[Option<String>]) -> Vec<Values> {
    let filled: Vec<String> = texts
        .iter()
        .map(|t| t.clone().unwrap_or_default())
        .collect();
    // A cell pads a text with zeros, so a U+0000 at its end would read as
    // padding. A U+0000 inside a text stays.
    let cells_hold = !filled.iter().any(|t| t.ends_with('\0'));
    TEXT_LAYOUTS
        .into_iter()
        .filter(|l| cells_hold || !matches!(l, TextLayout::Bytes { .. } | TextLayout::Utf32 { .. }))
        .map(|l| Values::Text(filled.clone(), l, TextBuffers::new(&filled, l)))
        .collect()
}

/// The list layouts that the runner builds, apart from the fixed layout.
const LIST_LAYOUTS: [ListLayout; 9] = [
    ListLayout::Offsets(OffsetType::I32),
    ListLayout::Offsets(OffsetType::I64),
    ListLayout::Offsets(OffsetType::U32),
    ListLayout::Offsets(OffsetType::U64),
    ListLayout::Sized(OffsetType::I32),
    ListLayout::Sized(OffsetType::I64),
    ListLayout::Sized(OffsetType::U32),
    ListLayout::Sized(OffsetType::U64),
    ListLayout::PerRecord,
];

/// Returns the list columns of `lists`, one per list layout, with the fixed
/// layout only where every record holds the same number of elements. An
/// empty list, or one whose elements are all null, gives elements of every
/// type. Returns a refusal when the elements have two types or an int
/// element does not fit `i64`.
fn list_columns(lists: &[Option<Vec<Value>>], field: &[Segment]) -> Result<Vec<Values>, Refusal> {
    // A record without a list gets no elements, and the marking that `forms`
    // builds says that it has no value.
    let sizes: Vec<usize> = lists
        .iter()
        .map(|l| l.as_ref().map_or(0, Vec::len))
        .collect();
    // The first `flatten` skips the records without a list, and the second
    // takes the elements of each list.
    let items: Vec<&Value> = lists.iter().flatten().flatten().collect();
    let present: Vec<bool> = items.iter().map(|v| **v != Value::Null).collect();
    let element_sets = match one_type(items.iter().copied(), field)? {
        Some(ValueType::Int) => {
            // A null element takes 0, which the mask byte of the element
            // column hides.
            let ints = items.iter().map(|v| match v {
                Value::Int(i) => *i,
                _ => 0,
            });
            let mut elements = Vec::new();
            for i in ints {
                // The element column of `ListValues` holds `i64`, so an
                // element outside the range of `i64` refuses the field. The
                // entries of int fields in `numbers.json` run the other int
                // types.
                let element = i64::try_from(i).map_err(|_| Refusal::ElementOutsideI64 {
                    field: field.to_vec(),
                    element: i,
                })?;
                elements.push(element);
            }
            vec![Elements::Ints(elements)]
        }
        Some(ValueType::Float) => vec![Elements::Floats(
            items
                .iter()
                .map(|v| match v {
                    Value::Float(x, _) => *x,
                    _ => 0.0,
                })
                .collect(),
        )],
        Some(ValueType::Bool) => vec![Elements::Bools(
            items
                .iter()
                .map(|v| u8::from(matches!(v, Value::Bool(true))))
                .collect(),
        )],
        Some(ValueType::Text) => vec![texts_elements(items.iter().map(|v| match v {
            Value::Text(t) => t.clone(),
            _ => String::new(),
        }))],
        Some(ValueType::List) => unreachable!("`parse_value` refuses a list of lists"),
        // No element has a value, so every element type holds them.
        None => vec![
            Elements::Ints(vec![0; items.len()]),
            Elements::Floats(vec![0.0; items.len()]),
            Elements::Bools(vec![0; items.len()]),
            texts_elements(vec![String::new(); items.len()]),
        ],
    };
    let fixed = sizes
        .windows(2)
        .all(|w| w[0] == w[1])
        .then_some(ListLayout::Fixed);
    let layouts: Vec<ListLayout> = LIST_LAYOUTS.into_iter().chain(fixed).collect();
    Ok(element_sets
        .iter()
        .flat_map(|e| {
            layouts
                .iter()
                .map(|&layout| Values::List(Box::new(ListValues::new(e, &present, &sizes, layout))))
        })
        .collect())
}

/// The stride of every column that the runner builds, the `step` of
/// `Field::new`: one value per record. The property tests of `evaluation.rs`
/// draw strides of 1 and 2.
const STRIDE: usize = 1;

/// Returns every form of a field whose records hold `values`: each column
/// type and layout that holds them, with each marking that can express its
/// nulls. `literals` are the number literals of the rule, which decide the
/// float widths. Returns a refusal when no column holds the values.
fn forms(values: &[Value], field: &[Segment], literals: &[Expr]) -> Result<Vec<Field>, Refusal> {
    // The function finds the one type of the field, builds a column of that
    // type in each form, and pairs each column with each marking.
    //
    // 1. It finds the type of the values that are not null, and refuses the
    //    field when two types occur.
    // 2. It builds the columns of that type, or of every scalar type when
    //    every value is a null. A null record takes a filler value, which the
    //    marking hides. A field of nulls gets no list column, so that bind,
    //    which refuses `==` of two list fields and a search for a list,
    //    never refuses an entry because of a field that holds only nulls.
    // 3. It pairs each column with each marking, so that every column form
    //    of the field runs.

    // 1. find the type
    let value_type = one_type(values, field)?;

    // 2. build the columns
    let ints = || -> Vec<Option<i128>> {
        values
            .iter()
            .map(|v| match v {
                Value::Int(i) => Some(*i),
                _ => None,
            })
            .collect()
    };
    let floats = || -> Vec<Option<f64>> {
        values
            .iter()
            // A JSON float has the width `F64`, so the width carries nothing
            // here.
            .map(|v| match v {
                Value::Float(x, _) => Some(*x),
                _ => None,
            })
            .collect()
    };
    let bools = || -> Vec<Option<bool>> {
        values
            .iter()
            .map(|v| match v {
                Value::Bool(b) => Some(*b),
                _ => None,
            })
            .collect()
    };
    let texts = || -> Vec<Option<String>> {
        values
            .iter()
            .map(|v| match v {
                Value::Text(t) => Some(t.clone()),
                _ => None,
            })
            .collect()
    };
    let columns = match value_type {
        Some(ValueType::Int) => int_columns(&ints()),
        Some(ValueType::Float) => float_columns(&floats(), literals),
        Some(ValueType::Bool) => bool_columns(&bools()),
        Some(ValueType::Text) => text_columns(&texts()),
        Some(ValueType::List) => {
            let lists: Vec<Option<Vec<Value>>> = values
                .iter()
                .map(|v| match v {
                    Value::List(items) => Some(items.clone()),
                    _ => None,
                })
                .collect();
            list_columns(&lists, field)?
        }
        None => [
            int_columns(&ints()),
            float_columns(&floats(), literals),
            bool_columns(&bools()),
            text_columns(&texts()),
        ]
        .concat(),
    };
    // Only a field of ints can get no column, when a negative int and an int
    // above `i64::MAX` fit no int type. Every other builder builds at least
    // one column, so the ints below are not empty.
    if columns.is_empty() {
        let ints: Vec<i128> = ints().into_iter().flatten().collect();
        return Err(Refusal::NoIntType {
            field: field.to_vec(),
            smallest: ints.iter().copied().min().expect("a field of ints"),
            largest: ints.iter().copied().max().expect("a field of ints"),
        });
    }

    // 3. pair with the markings
    let present: Vec<bool> = values.iter().map(|v| *v != Value::Null).collect();
    Ok(columns
        .iter()
        .flat_map(|c| {
            markings(&present)
                .into_iter()
                .map(|m| Field::new(c.clone(), STRIDE, m, present.clone()))
        })
        .collect())
}

/// Builds the batches that run an entry: batch `i` gives each field its form
/// `i`, modulo the number of its forms. A field that no record holds stays
/// without a column. There is at least one batch.
fn batches(fields: &[Option<Vec<Field>>], rows: usize) -> Vec<Table> {
    // The count is at least one, so a rule that reads no field, such as
    // `True`, or whose fields no record holds, still runs.
    let count = fields.iter().flatten().map(Vec::len).max().unwrap_or(1);
    (0..count)
        .map(|i| Table {
            rows,
            // Each form of each field runs at least once, and the count of
            // batches is that of the field with the most forms. `forms`
            // never returns an empty list, so the modulo never divides by 0.
            fields: fields
                .iter()
                .map(|f| f.as_ref().map(|forms| forms[i % forms.len()].clone()))
                .collect(),
        })
        .collect()
}

/// How a record ran: in the batch with the other records, or alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Run {
    Batch,
    Alone,
}

/// A record whose outcome differs from the one its entry expects: how it ran,
/// the first form that showed it, and how many forms showed it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Mismatch {
    record: usize,
    run: Run,
    expected: FixtureOutcome,
    got: FixtureOutcome,
    form: String,
    form_count: usize,
}

impl fmt::Display for Mismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let run = match self.run {
            Run::Batch => "in the batch",
            Run::Alone => "alone",
        };
        write!(
            f,
            "record {} {run}: expected {:?}, got {:?}, first in the form [{}], in {} forms",
            self.record, self.expected, self.got, self.form, self.form_count
        )
    }
}

/// Returns the name of an offset type, such as `u32`.
fn offset_name(t: OffsetType) -> &'static str {
    match t {
        OffsetType::I32 => "i32",
        OffsetType::I64 => "i64",
        OffsetType::U32 => "u32",
        OffsetType::U64 => "u64",
    }
}

/// Returns a short name of a field's form, such as `u8, bitmap at 3` or
/// `text views, byte mask`.
fn form_name(f: &Field) -> String {
    // The matches name every variant of `Values`, `TextLayout`, `ListLayout`,
    // `OffsetType` and `Mark` without a wildcard, so a new variant stops the
    // runner from compiling until the runner names it. The builders above
    // still have to build it.
    let values = match &f.values {
        Values::I8(_) => "i8".to_owned(),
        Values::I16(_) => "i16".to_owned(),
        Values::I32(_) => "i32".to_owned(),
        Values::I64(_) => "i64".to_owned(),
        Values::U8(_) => "u8".to_owned(),
        Values::U16(_) => "u16".to_owned(),
        Values::U32(_) => "u32".to_owned(),
        Values::U64(_) => "u64".to_owned(),
        Values::F16(_) => "f16".to_owned(),
        Values::F32(_) => "f32".to_owned(),
        Values::F64(_) => "f64".to_owned(),
        Values::BoolBytes(_) => "boolean bytes".to_owned(),
        Values::BoolBits(..) => "boolean bits".to_owned(),
        Values::Text(_, layout, _) => match layout {
            TextLayout::Offsets { lead, offset } => {
                format!("text offsets {} after {lead} bytes", offset_name(*offset))
            }
            TextLayout::Views => "text views".to_owned(),
            TextLayout::Pieces { step } => format!("text pieces {step} apart"),
            TextLayout::Bytes { slack, step } => {
                format!("text byte cells {step} apart with slack {slack}")
            }
            TextLayout::Utf32 { slack, step } => {
                format!("text UTF-32 cells {step} apart with slack {slack}")
            }
        },
        Values::List(l) => match l.layout() {
            ListLayout::Offsets(t) => {
                format!("list {:?} with {} offsets", l.scalar(), offset_name(t))
            }
            ListLayout::Sized(t) => format!("list {:?} with {} sizes", l.scalar(), offset_name(t)),
            ListLayout::Fixed => format!("list {:?}, fixed", l.scalar()),
            ListLayout::PerRecord => format!("list {:?}, column per record", l.scalar()),
        },
    };
    let mark = match f.mark {
        Mark::Never => "no marking".to_owned(),
        Mark::Bitmap(offset) => format!("bitmap at {offset}"),
        Mark::ByteMask => "byte mask".to_owned(),
    };
    format!("{values}, {mark}")
}

/// Returns why the runner refuses entry `e` before it runs it: no records, a
/// rule that validation refuses, a sample rate below 1 or a scope tag.
/// Returns `None` for an entry that can run.
fn refusal_of(e: &Entry) -> Option<Refusal> {
    if e.records.is_empty() {
        return Some(Refusal::NoRecords);
    }
    if let Err(error) = validate(&e.rule) {
        return Some(Refusal::Invalid(error));
    }
    // A sensor decides with the sample rate and the scope whether it
    // evaluates a rule on a record at all (ADR-0033), so with either one the
    // outcome of a record would not follow from the rule alone. Validation
    // above refuses a rate outside (0, 1].
    if e.rule.sample_rate < 1.0 {
        return Some(Refusal::Sampled(e.rule.sample_rate));
    }
    (!e.rule.scope.is_empty()).then(|| Refusal::Scoped(e.rule.scope.clone()))
}

/// Compares the outcome of each record with the outcome it expects, once in
/// the batch `whole` and once in `alone[r]`, which ran record `r` by itself.
/// Returns a mismatch with the name `form` for each comparison that
/// differs.
fn mismatches_of(
    records: &[Record],
    whole: &Outcomes,
    alone: &[Outcomes],
    form: &str,
) -> Vec<Mismatch> {
    records
        .iter()
        .enumerate()
        .flat_map(|(r, record)| {
            // The program holds the entry's one rule, so its outcomes are at
            // index 0. The batch answers for record `r` at its row, and a
            // batch of one record answers at row 0.
            [
                (Run::Batch, whole.rules()[0].outcome(r)),
                (Run::Alone, alone[r].rules()[0].outcome(0)),
            ]
            .into_iter()
            .map(move |(run, outcome)| (r, run, FixtureOutcome::from(outcome), record.outcome))
        })
        .filter(|(_, _, got, expected)| got != expected)
        .map(|(record, run, got, expected)| Mismatch {
            record,
            run,
            expected,
            got,
            form: form.to_owned(),
            form_count: 1,
        })
        .collect()
}

/// Merges `raw`, one mismatch per record, run and form, into one mismatch per
/// record and run, in the order of the records. Each keeps the first form
/// that showed it and counts the forms.
fn merge_mismatches(raw: Vec<Mismatch>) -> Vec<Mismatch> {
    let mut merged: Vec<Mismatch> = Vec::new();
    for m in raw {
        // A record alone and the same record in the batch are two mismatches,
        // because ADR-0037 asks both to agree with the fixture. `raw` arrives
        // in the order of the batches, so the mismatch kept names the first
        // form that showed it.
        match merged
            .iter_mut()
            .find(|k| k.record == m.record && k.run == m.run)
        {
            Some(k) => k.form_count += 1,
            None => merged.push(m),
        }
    }
    merged.sort_by_key(|m| (m.record, m.run));
    merged
}

/// Runs the entry in every form and returns each record whose outcome
/// differs from the expected one. Returns a refusal when `refusal_of` refuses
/// the entry, when the rule does not plan or bind, or when a field fits no
/// column.
fn check_entry(e: &Entry) -> Result<Vec<Mismatch>, Refusal> {
    // The function checks that the entry can run, plans its rule once, and
    // runs each batch of forms as one batch and as single records.
    //
    // 1. It refuses the entry where `refusal_of` finds a reason, before any
    //    work.
    // 2. It plans the rule once, because the program depends on the rule
    //    alone and not on the column types.
    // 3. It builds the forms of each field the program reads, in the
    //    program's order. The rule's number literals decide which float
    //    widths it builds.
    // 4. It binds each batch that `batches` builds, in which each field takes
    //    one of its forms, runs it whole and each record alone, and keeps each record whose outcome
    //    differs, once per batch.
    // 5. It merges the mismatches of a record per run, so a record is
    //    reported at most once in the batch and once alone, with the count
    //    of the batches that showed it.

    // 1. refuse what cannot be checked
    if let Some(r) = refusal_of(e) {
        return Err(r);
    }

    // 2. plan the rule
    let program = plan(std::slice::from_ref(&e.rule)).map_err(Refusal::Unplanned)?;

    // 3. build the forms
    let literals = number_literals(&e.rule.expression);
    let fields = program
        .fields()
        .paths()
        .iter()
        .map(|p| match field_values(&e.records, p)? {
            // A field that no record holds gets no column, and the rule reads
            // it as a null on every record.
            None => Ok(None),
            Some(values) => forms(&values, p, &literals).map(Some),
        })
        .collect::<Result<Vec<_>, _>>()?;

    // 4. run each batch
    // `order[k]` is the index in the batch of the program's field `k`, and the
    // batch holds the fields in the program's order.
    let order: Vec<usize> = (0..fields.len()).collect();
    let mut raw = Vec::new();
    for t in batches(&fields, e.records.len()) {
        // Bind refuses only `==` of two list fields and a search for a list,
        // and a list field is a list in every batch, so a refusal concerns
        // the entry and no single form.
        let bound = t.bind(&program, &order).map_err(Refusal::Unbound)?;
        let names: Vec<String> = t.fields.iter().flatten().map(form_name).collect();
        let form = if names.is_empty() {
            "no column".to_owned()
        } else {
            names.join("; ")
        };
        let whole = t
            .outcomes(&bound, &order)
            .expect("a batch fits its own bind");
        let alone: Vec<Outcomes> = (0..e.records.len())
            .map(|r| {
                t.outcomes_alone(&bound, &order, r)
                    .expect("a record alone fits the bind of its batch")
            })
            .collect();
        raw.extend(mismatches_of(&e.records, &whole, &alone, &form));
    }

    // 5. merge the mismatches
    Ok(merge_mismatches(raw))
}

/// Parses the text of the fixture file `name` and checks each entry. Returns
/// one line for each refusal and each mismatch, and none when every record
/// passes. A text that does not parse, or that holds no entry, gives one
/// line.
fn check_text(name: &str, text: &str) -> Vec<String> {
    let entries: Vec<Entry> = match serde_json::from_str(text) {
        Ok(entries) => entries,
        Err(e) => return vec![format!("{name}: the file does not parse: {e}")],
    };
    // A file without entries specifies nothing, so it fails as an empty
    // directory does.
    if entries.is_empty() {
        return vec![format!("{name}: the file holds no entry")];
    }
    entries
        .iter()
        .enumerate()
        .flat_map(|(i, e)| {
            let at = format!("{name}: entry {i} ({})", e.note);
            match check_entry(e) {
                Err(r) => vec![format!("{at}: {r}")],
                Ok(mismatches) => mismatches.iter().map(|m| format!("{at}: {m}")).collect(),
            }
        })
        .collect()
}

/// Reads the JSON files in `FIXTURES`, sorted by name, and returns the name
/// and the text of each.
fn read_fixtures() -> Vec<(String, String)> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(FIXTURES)
        .expect("the fixture directory exists")
        .map(|entry| entry.expect("a readable directory entry").path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    // A directory lists its files in no fixed order, and a sorted list gives
    // the same report on every machine.
    files.sort();
    files
        .iter()
        .map(|path| {
            let name = path.file_name().expect("a file has a name");
            let text = std::fs::read_to_string(path).expect("a readable fixture file");
            (name.to_string_lossy().into_owned(), text)
        })
        .collect()
}

/// Checks the text of every fixture file in `files`, given as pairs of name
/// and text, and returns one line per refusal and mismatch. An empty list
/// gives one line, because a suite without fixtures checks nothing.
fn check_suite(files: &[(String, String)]) -> Vec<String> {
    if files.is_empty() {
        return vec![format!("no fixture file in {FIXTURES}")];
    }
    files
        .iter()
        .flat_map(|(name, text)| check_text(name, text))
        .collect()
}

/// The id of the rules that the tests below build: the version digit 7, the
/// variant bits 10, and zeros elsewhere. Every fixture file writes the same
/// id, and no test depends on that.
const RULE_ID: Uuid = Uuid::from_u128(0x0000_0000_0000_7000_8000_0000_0000_0000);

/// Builds the path of the one key `name`.
fn path_of(name: &str) -> Vec<Segment> {
    vec![Segment::Key(name.into())]
}

/// Builds the entry `rule` over records that each hold `x` with one of
/// `xs`, and expect `outcome`.
fn entry_over_x(rule: Rule, xs: &[JsonValue], outcome: FixtureOutcome) -> Entry {
    Entry {
        note: String::new(),
        rule,
        records: xs
            .iter()
            .map(|x| Record {
                values: Map::from_iter([("x".to_owned(), x.clone())]),
                outcome,
            })
            .collect(),
    }
}

/// Generates a float. Half of the floats are multiples of 0.5 between -32 and
/// 32, which `f16` holds exactly, so the runner also builds the narrow widths
/// for them.
fn float_value() -> impl Strategy<Value = Value> {
    prop_oneof![(-64i32..64).prop_map(|h| f64::from(h) / 2.0), -1e6..1e6f64]
        .prop_map(|x| Value::Float(x, Width::F64))
}

/// Generates a value of the scalar type `t`.
fn scalar_value(t: ValueType) -> BoxedStrategy<Value> {
    match t {
        // This builds list elements, which are `i64` in every form, so a small
        // range serves. The int fields draw from the whole range.
        ValueType::Int => (-1000i64..1000).prop_map(|i| Value::Int(i.into())).boxed(),
        ValueType::Float => float_value().boxed(),
        ValueType::Bool => any::<bool>().prop_map(Value::Bool).boxed(),
        // `column_text` holds no U+0000, so the fixed-width cells are built
        // too.
        ValueType::Text => column_text().prop_map(Value::Text).boxed(),
        ValueType::List => unreachable!("a list holds scalars"),
    }
}

/// Generates `v` or, one time in five, a null.
fn nullable(v: impl Strategy<Value = Value> + 'static) -> BoxedStrategy<Value> {
    prop_oneof![4 => v, 1 => Just(Value::Null)].boxed()
}

/// Generates the values of a field of 0 to 40 records: all ints, floats,
/// booleans, texts or lists with elements of one type, with some nulls.
fn field_of_one_type() -> impl Strategy<Value = Vec<Value>> {
    // Ints come from the whole `i64` range and from near the edges of the
    // narrower types, so every int type is built for some fields and dropped
    // for others.
    let int = prop_oneof![
        any::<i64>().prop_map(i128::from),
        (-300i128..300),
        Just(i128::from(u64::MAX)),
    ]
    .prop_map(Value::Int);
    // The lists of a field share one element type, which the field draws
    // once.
    let element_type = proptest::sample::select(vec![
        ValueType::Int,
        ValueType::Float,
        ValueType::Bool,
        ValueType::Text,
    ]);
    let lists = element_type.prop_flat_map(|t| {
        let list = vec(nullable(scalar_value(t)), 0..4).prop_map(Value::List);
        vec(nullable(list), 0..40)
    });
    prop_oneof![
        vec(nullable(int), 0..40),
        vec(nullable(float_value()), 0..40),
        vec(nullable(scalar_value(ValueType::Bool)), 0..40),
        vec(nullable(scalar_value(ValueType::Text)), 0..40),
        lists,
    ]
    // A field that holds -1 and `u64::MAX` fits no int type, which the
    // property below does not test.
    .prop_filter("one int type holds the field", |values| {
        let ints = || {
            values.iter().filter_map(|v| match v {
                Value::Int(i) => Some(*i),
                _ => None,
            })
        };
        !(ints().any(|i| i < 0) && ints().any(|i| i > i128::from(i64::MAX)))
    })
}

/// Returns `v` with the width of each float set to `F64`, so that two values
/// compare by their numbers alone.
fn without_width(v: Value) -> Value {
    match v {
        Value::Float(x, _) => Value::Float(x, Width::F64),
        Value::List(items) => Value::List(items.into_iter().map(without_width).collect()),
        other => other,
    }
}

proptest! {
    // `failure_persistence: None` turns off proptest's regression file, so a
    // failing run writes no untracked file into the working tree.
    #![proptest_config(ProptestConfig {
        failure_persistence: None,
        .. ProptestConfig::default()
    })]

    /// Each form that the runner builds for a field gives back, through
    /// `Field::value`, the value or the null of every record.
    #[test]
    fn every_form_keeps_the_values_of_its_field(values in field_of_one_type()) {
        // Without literals the float widths depend on the values alone. Entries
        // of `numbers.json` have literals that rule out a width.
        let built = forms(&values, &path_of("x"), &[]).expect("one type per field");
        for form in &built {
            for (r, v) in values.iter().enumerate() {
                // A form of width `f16` reports its values with that width,
                // and the drawn value has `f64`.
                prop_assert_eq!(
                    without_width(form.value(r)),
                    v.clone(),
                    "record {} in {}", r, form_name(form)
                );
            }
        }
    }

    /// The batches of an entry hold every form of every field, and there is
    /// at least one.
    #[test]
    fn the_batches_hold_every_form_of_every_field(
        counts in vec(proptest::option::of(1usize..40), 0..4)
    ) {
        // Form `k` of a field holds the int `k`, so a batch shows which form
        // of each field it took.
        let fields: Vec<Option<Vec<Field>>> = counts
            .iter()
            .map(|c| c.map(|n| {
                (0..n)
                    .map(|k| {
                        let k = i64::try_from(k).expect("a small count");
                        Field::new(Values::I64(vec![k]), STRIDE, Mark::Never, vec![true])
                    })
                    .collect()
            }))
            .collect();
        let tables = batches(&fields, 1);
        prop_assert!(!tables.is_empty());
        for (f, count) in counts.iter().enumerate() {
            let taken: Vec<Value> = tables
                .iter()
                .filter_map(|t| t.fields[f].as_ref().map(|field| field.value(0)))
                .collect();
            match count {
                None => prop_assert!(taken.is_empty()),
                Some(n) => {
                    for k in 0..*n {
                        let k = i128::try_from(k).expect("a small count");
                        prop_assert!(taken.contains(&Value::Int(k)), "form {} of field {}", k, f);
                    }
                }
            }
        }
    }
}

/// A case of a refused field: its name, the path the rule reads, the
/// records, and the test of the refusal it expects.
type FieldRow<'a> = (&'a str, &'a [Segment], Vec<JsonValue>, fn(&Refusal) -> bool);

/// A case of a refused entry: its name, the entry, and the test of the
/// refusal it expects.
type EntryRow = (&'static str, Entry, fn(&Refusal) -> bool);

#[test]
fn a_field_that_the_runner_cannot_build_is_refused() {
    let x = path_of("x");
    let ab = vec![Segment::Key("a".into()), Segment::Key("b".into())];
    let indexed = vec![Segment::Key("x".into()), Segment::Index(0)];
    let rows: [FieldRow<'_>; 9] = [
        (
            "an int and a text",
            &x,
            vec![json!({"x": 1}), json!({"x": "a"})],
            |r| matches!(r, Refusal::Mixed { .. }),
        ),
        (
            "an int and a float",
            &x,
            vec![json!({"x": 1}), json!({"x": 2.5})],
            |r| matches!(r, Refusal::Mixed { .. }),
        ),
        (
            "-1 and 2^63",
            &x,
            vec![json!({"x": -1}), json!({"x": 9_223_372_036_854_775_808u64})],
            |r| matches!(r, Refusal::NoIntType { .. }),
        ),
        ("an object", &x, vec![json!({"x": {"a": 1}})], |r| {
            matches!(r, Refusal::ObjectValue { .. })
        }),
        ("a list of lists", &x, vec![json!({"x": [[1]]})], |r| {
            matches!(r, Refusal::NestedList { .. })
        }),
        (
            "a list element above i64::MAX",
            &x,
            vec![json!({"x": [9_223_372_036_854_775_808u64]})],
            |r| matches!(r, Refusal::ElementOutsideI64 { .. }),
        ),
        (
            "elements of two types",
            &x,
            vec![json!({"x": [1]}), json!({"x": ["a"]})],
            |r| matches!(r, Refusal::Mixed { .. }),
        ),
        ("a scalar on the path", &ab, vec![json!({"a": 5})], |r| {
            matches!(r, Refusal::ScalarOnPath { .. })
        }),
        (
            "an index in the path",
            &indexed,
            vec![json!({"x": [1]})],
            |r| matches!(r, Refusal::IndexPath(_)),
        ),
    ];
    for (name, path, records, expected) in rows {
        let records: Vec<Record> = records
            .into_iter()
            .map(|v| Record {
                values: v.as_object().expect("a record is an object").clone(),
                // The outcome plays no part in a refusal.
                outcome: FixtureOutcome::NotMatched,
            })
            .collect();
        // The rows of a path with an index or through a number refuse in
        // `field_values` and the rest in `forms`, so
        // every row that reaches `forms` holds the field. No row holds a
        // float, so the literals change nothing.
        let refusal = field_values(&records, path)
            .and_then(|values| forms(&values.expect("a record holds the field"), path, &[]))
            .err()
            .unwrap_or_else(|| panic!("{name}: no refusal"));
        assert!(expected(&refusal), "{name}: {refusal}");
    }
}

#[test]
fn an_entry_that_cannot_be_checked_is_refused() {
    let rule = || observing(RULE_ID, Expr::Bool(true));
    // An entry of one record that the rule `True` matches, so that only the
    // rule decides the refusal.
    let one = |rule: Rule| entry_over_x(rule, &[json!(1)], FixtureOutcome::Matched);
    let sampled = Rule {
        sample_rate: 0.5,
        ..rule()
    };
    let scoped = Rule {
        scope: [("team".to_owned(), "a".to_owned())].into(),
        ..rule()
    };
    // The nil UUID is no version 7 UUID, which validation refuses.
    let invalid = observing(Uuid::nil(), Expr::Bool(true));
    let rows: [EntryRow; 4] = [
        (
            "no records",
            entry_over_x(rule(), &[], FixtureOutcome::Matched),
            |r| matches!(r, Refusal::NoRecords),
        ),
        ("a sample rate of 0.5", one(sampled), |r| {
            matches!(r, Refusal::Sampled(_))
        }),
        ("one scope tag", one(scoped), |r| {
            matches!(r, Refusal::Scoped(_))
        }),
        ("a nil rule id", one(invalid), |r| {
            matches!(r, Refusal::Invalid(_))
        }),
    ];
    for (name, entry, expected) in rows {
        let refusal = refusal_of(&entry).unwrap_or_else(|| panic!("{name}: no refusal"));
        assert!(expected(&refusal), "{name}: {refusal}");
    }
}

#[test]
fn a_file_that_cannot_be_checked_fails() {
    // Each row is a name and the text of a file. Each file gives one line,
    // which fails the suite. The sampled rule stands for every refusal of an
    // entry, which `an_entry_that_cannot_be_checked_is_refused` lists.
    let sampled = json!([{
        "note": "",
        "rule": {"rule_id": RULE_ID, "action": "observe", "sample_rate": 0.5, "expression": {"bool": true}},
        "records": [{"values": {}, "outcome": "matched"}]
    }]);
    let rows = [
        ("no entry", "[]".to_owned()),
        ("a sampled rule", sampled.to_string()),
    ];
    for (name, text) in rows {
        assert_eq!(check_text(name, &text).len(), 1, "{name}");
    }
}

#[test]
fn a_null_on_the_path_is_a_value_and_a_missing_key_is_none() {
    let ab = [Segment::Key("a".into()), Segment::Key("b".into())];
    // Each row is a name, the record, and the value that `value_at` gives.
    // A `null` on the way is the value of the field, so the field gets a
    // column of nulls. A key missing on the way means that the record does
    // not hold the field.
    let null = JsonValue::Null;
    let rows = [
        ("a null on the way", json!({"a": null}), Some(&null)),
        ("a missing key on the way", json!({"a": {}}), None),
    ];
    for (name, record, expected) in rows {
        let record = record.as_object().expect("a record is an object").clone();
        assert_eq!(value_at(&record, &ab).ok(), Some(expected), "{name}");
    }
}

#[test]
fn only_a_text_that_ends_in_u0000_drops_the_cell_layouts() {
    // `TEXT_LAYOUTS` holds 8 layouts, of which the byte cells and the UTF-32
    // cells are the 2 that a trailing U+0000 rules out.
    let rows = [
        ("an inner U+0000", "a\0b", 8),
        ("a trailing U+0000", "ab\0", 6),
    ];
    for (name, text, layouts) in rows {
        assert_eq!(
            text_columns(&[Some(text.to_owned())]).len(),
            layouts,
            "{name}"
        );
    }
}

#[test]
fn an_empty_list_of_fixture_files_fails() {
    assert_eq!(check_suite(&[]).len(), 1);
}

#[test]
fn the_mismatches_of_a_record_merge_into_one_per_run() {
    let raw = |record, run, form: &str| Mismatch {
        record,
        run,
        expected: FixtureOutcome::Matched,
        got: FixtureOutcome::NotMatched,
        form: form.to_owned(),
        form_count: 1,
    };
    let merged = merge_mismatches(vec![
        raw(0, Run::Alone, "A"),
        raw(2, Run::Alone, "C"),
        raw(0, Run::Alone, "B"),
        raw(0, Run::Batch, "B"),
    ]);
    // Sets the count of the forms of a merged mismatch.
    let counted = |m: Mismatch, form_count| Mismatch { form_count, ..m };
    // The merge sorts by record and then by run, batch before alone. Record
    // 0 alone showed first in form A and again in form B.
    assert_eq!(
        merged,
        [
            raw(0, Run::Batch, "B"),
            counted(raw(0, Run::Alone, "A"), 2),
            raw(2, Run::Alone, "C"),
        ]
    );
}

#[test]
fn a_wrong_expected_outcome_is_reported() {
    // The entry `x > 5` over the ints 1 and 7 expects "matched" for both, so
    // only record 0 is wrong.
    let rule = observing(
        RULE_ID,
        Expr::Gt(Box::new(Expr::Field(path_of("x"))), Box::new(Expr::Int(5))),
    );
    let entry = entry_over_x(rule, &[json!(1), json!(7)], FixtureOutcome::Matched);
    let mismatches = check_entry(&entry).expect("the entry runs");
    let runs: Vec<(usize, Run, usize)> = mismatches
        .iter()
        .map(|m| (m.record, m.run, m.form_count))
        .collect();
    // Both values fit every int type, and no record lacks a value, so the
    // field has 8 int types and 4 markings: none, a bitmap from bit 0, one
    // from bit 3, and a byte mask. 32 forms show the mismatch, and the batch
    // comes before alone.
    assert_eq!(runs, [(0, Run::Batch, 32), (0, Run::Alone, 32)]);
}

/// Every record of every fixture entry gets its expected outcome from the
/// engine, in every form, alone and in a batch.
#[test]
fn every_fixture_gives_its_expected_outcomes() {
    let lines = check_suite(&read_fixtures());
    // The message holds every line of every file, so one run shows every
    // mismatch.
    assert!(lines.is_empty(), "{}", lines.join("\n"));
}
