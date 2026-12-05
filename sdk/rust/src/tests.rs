//! The tests of the adapter over `TestRecord`, a struct with a field of each
//! leaf type, plain and as `Option`, a `Nullable` of each number and boolean
//! type, a field whose key differs from its Rust name, and a struct nested two
//! deep. The rule sets come from the engine's `parse` and `plan`.

use std::collections::BTreeMap;
use std::mem::offset_of;

use trapperkeeper_engine::plan::{Program, plan};
use trapperkeeper_engine::{Action, Rule, Segment, parse};
use uuid::Uuid;

use crate::batch::StructBatch;
use crate::fields::{Fields, StructField};
use crate::layout::{FieldPlaces, StructValue};
use crate::leaf::Nullable;

/// The struct two deep in `TestRecord`, at an offset other than 0 in its
/// parent `Inner`.
#[repr(C)]
pub(crate) struct Deep {
    pub(crate) flag: u8,
    pub(crate) x: u32,
}

// SAFETY: `offset_of!` gives the offset of each field, and `repr(C)` keeps
// each aligned.
unsafe impl Fields for Deep {
    const FIELDS: &'static [StructField] = &[StructField::plain::<u32>("x", offset_of!(Self, x))];
}

/// The struct nested in `TestRecord`, at an offset other than 0.
#[repr(C)]
pub(crate) struct Inner {
    pub(crate) flag: u8,
    pub(crate) deep: Deep,
}

// SAFETY: `offset_of!` gives the offset of each field, and `Deep` describes
// its own fields under the same contract.
unsafe impl Fields for Inner {
    const FIELDS: &'static [StructField] = &[StructField::nested(
        "deep",
        offset_of!(Self, deep),
        Deep::FIELDS,
    )];
}

// Writes `TestRecord` and its `Fields` impl. Each line names a leaf type and
// the Rust names of its plain field, its `Option` field and, for a number or
// a boolean, its `Nullable` field. Each field's key is its Rust name.
macro_rules! test_record {
    (
        <$lt:lifetime>
        $($leaf:ty => $plain:ident, $option:ident $(, $nullable:ident)?;)*
    ) => {
        /// A record with a field of each leaf type in each shape. The leading
        /// `tag` puts `inner` at an offset other than 0.
        #[repr(C)]
        pub(crate) struct TestRecord<$lt> {
            pub(crate) tag: u8,
            pub(crate) inner: Inner,
            // Rules read this field as `customerId`.
            pub(crate) customer_id: u32,
            $(
                pub(crate) $plain: $leaf,
                pub(crate) $option: Option<$leaf>,
                $(pub(crate) $nullable: Nullable<$leaf>,)?
            )*
        }

        // SAFETY: `offset_of!` gives the offset of each field, the
        // constructor of each names the field's type, and `repr(C)` keeps
        // each aligned.
        unsafe impl<$lt> Fields for TestRecord<$lt> {
            const FIELDS: &'static [StructField] = &[
                StructField::plain::<u8>("tag", offset_of!(Self, tag)),
                StructField::nested("inner", offset_of!(Self, inner), Inner::FIELDS),
                StructField::plain::<u32>("customerId", offset_of!(Self, customer_id)),
                $(
                    StructField::plain::<$leaf>(stringify!($plain), offset_of!(Self, $plain)),
                    StructField::option::<$leaf>(stringify!($option), offset_of!(Self, $option)),
                    $(StructField::nullable::<$leaf>(
                        stringify!($nullable),
                        offset_of!(Self, $nullable),
                    ),)?
                )*
            ];
        }

        /// The path of each field of `TestRecord` that holds a leaf value,
        /// with dots between its keys.
        pub(crate) const VALUE_PATHS: &[&str] = &[
            "tag",
            "inner.deep.x",
            "customerId",
            $(stringify!($plain), stringify!($option), $(stringify!($nullable),)?)*
        ];
    };
}

test_record! {
    <'a>
    i8 => p_i8, o_i8, n_i8;
    i16 => p_i16, o_i16, n_i16;
    i32 => p_i32, o_i32, n_i32;
    i64 => p_i64, o_i64, n_i64;
    u8 => p_u8, o_u8, n_u8;
    u16 => p_u16, o_u16, n_u16;
    u32 => p_u32, o_u32, n_u32;
    u64 => p_u64, o_u64, n_u64;
    isize => p_isize, o_isize, n_isize;
    usize => p_usize, o_usize, n_usize;
    f16 => p_f16, o_f16, n_f16;
    f32 => p_f32, o_f32, n_f32;
    f64 => p_f64, o_f64, n_f64;
    bool => p_bool, o_bool, n_bool;
    String => p_string, o_string;
    &'a str => p_str, o_str;
}

/// Plans one rule per text and returns the program. Each rule's id comes from
/// its index.
fn program(texts: &[&str]) -> Program {
    let rules = texts
        .iter()
        .zip(1u128..)
        .map(|(text, id)| Rule {
            rule_id: Uuid::from_u128(id),
            rule_title: None,
            action: Action::Observe,
            sample_rate: 1.0,
            scope: BTreeMap::new(),
            expression: parse(text).expect("the rule parses"),
        })
        .collect::<Vec<_>>();
    plan(&rules).expect("the rules plan")
}

/// Returns the number of the field of `program` at `path`.
fn field_number(program: &Program, path: &[Segment]) -> usize {
    program
        .fields()
        .paths()
        .iter()
        .position(|p| p == path)
        .expect("a rule reads the path")
}

/// Returns the path segment of `key`.
fn key(key: &str) -> Segment {
    Segment::Key(key.to_owned())
}

/// Returns the segments of a path of keys with dots between them, such as
/// `inner.deep.x`.
pub(crate) fn path(text: &str) -> Vec<Segment> {
    text.split('.').map(key).collect()
}

/// Plans a rule set that reads every field of `VALUE_PATHS`.
pub(crate) fn every_value_field() -> Program {
    let texts = VALUE_PATHS
        .iter()
        .map(|p| format!("{p} is None"))
        .collect::<Vec<_>>();
    program(&texts.iter().map(String::as_str).collect::<Vec<_>>())
}

/// An empty slice gives a batch of zero rows, with a column of zero rows for
/// each field. An empty slice has a dangling address, which the reads in
/// place must not move past.
#[test]
fn an_empty_slice_has_columns_of_no_rows() {
    let program = every_value_field();
    let places =
        FieldPlaces::<TestRecord<'_>>::find(program.fields()).expect("no rule reads a struct");
    let batch = StructBatch::read(&places, &[]);
    assert_eq!(batch.rows(), 0);
    for column in batch.columns() {
        assert_eq!(column.map(|c| c.rows()), Some(0));
    }
}

/// A rule path that ends at a nested struct is refused, with that path in the
/// error.
#[test]
fn a_path_to_a_nested_struct_is_refused() {
    let program = program(&["inner is None"]);
    let refused = FieldPlaces::<TestRecord<'_>>::find(program.fields()).err();
    assert_eq!(
        refused,
        Some(StructValue {
            path: vec![key("inner")]
        })
    );
}

/// A key the struct lacks, an index segment and a path past a leaf each get
/// no place, and the field beside them keeps its place.
#[test]
fn a_path_the_struct_lacks_has_no_place() {
    let cases = [
        ("unknown_key", "unknown is None", vec![key("unknown")]),
        (
            "index_segment",
            "inner[0] is None",
            vec![key("inner"), Segment::Index(0)],
        ),
        (
            "path_past_a_text",
            "p_string.first is None",
            vec![key("p_string"), key("first")],
        ),
        (
            "path_past_a_nullable",
            "n_u32.x is None",
            vec![key("n_u32"), key("x")],
        ),
    ];
    for (name, text, path) in cases {
        let program = program(&[text, "tag is None"]);
        let found =
            FieldPlaces::<TestRecord<'_>>::find(program.fields()).expect("no rule reads a struct");
        let places = found.places();
        assert!(
            places[field_number(&program, &path)].is_none(),
            "{name} has a place"
        );
        assert!(
            places[field_number(&program, &[key("tag")])].is_some(),
            "{name} lost `tag`"
        );
    }
}

/// A struct of 8 bytes.
type EightBytes = [u64; 1];

// SAFETY: none. The impl lists a `u64` at offset 8 of an 8-byte struct to
// break the contract on purpose. `find` reads no memory, so the test that
// uses it reads none either.
unsafe impl Fields for EightBytes {
    const FIELDS: &'static [StructField] = &[StructField::plain::<u64>("a", 8)];
}

/// A struct of 16 bytes.
type SixteenBytes = [u64; 2];

// SAFETY: none. The nested `x` fits a nested struct of 16 bytes at its own
// offset 8, but the nested struct lies at offset 8 too, so `x` ends at byte
// 24 of a 16-byte struct. `find` reads no memory.
unsafe impl Fields for SixteenBytes {
    const FIELDS: &'static [StructField] = &[StructField::nested(
        "n",
        8,
        &[StructField::plain::<u64>("x", 8)],
    )];
}

/// `find` checks each placed field at its offset from the start of the outer
/// struct.
#[cfg(debug_assertions)]
#[test]
fn find_checks_each_placed_field_against_the_outer_struct() {
    let cases = [
        (
            "outer_field_past_the_end",
            find_panics::<EightBytes>("a is None"),
        ),
        (
            "nested_field_past_the_end",
            find_panics::<SixteenBytes>("n.x is None"),
        ),
    ];
    for (name, panicked) in cases {
        assert!(panicked, "{name} passed the check");
    }
}

/// Returns whether `find` panics on the fields of `S` that the rule `text`
/// reads.
#[cfg(debug_assertions)]
fn find_panics<S: Fields>(text: &str) -> bool {
    let program = program(&[text]);
    // Nothing of the closure is used after a panic, so no state that the
    // panic broke can be seen.
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        drop(FieldPlaces::<S>::find(program.fields()));
    }))
    .is_err()
}
