//! The tests of the adapter over `TestRecord`. A leaf type is the type of a
//! field with no fields of its own. `TestRecord` has a field of each leaf
//! type, plain and as `Option`, a `Nullable` of each number and boolean type,
//! a field whose key differs from its Rust name, and a struct nested two deep.
//! The rule sets come from the engine's `parse` and `plan`.
//!
//! The property test compares each column with the values of the fields of
//! its records, so a wrong offset shows at its field and its record.

use std::collections::BTreeMap;
use std::mem::{offset_of, size_of};

use proptest::collection::vec;
use proptest::prelude::*;
use trapperkeeper_engine::column::{Booleans, Column, Floats, Ints, Kind, Marking, Text, Texts};
use trapperkeeper_engine::plan::{Program, plan};
use trapperkeeper_engine::{Action, Rule, Segment, parse};
use uuid::Uuid;

use crate::batch::StructBatch;
use crate::fields::{Fields, StructField};
use crate::layout::{FieldPlaces, StructValue};
use crate::leaf::{InPlaceValue, Nullable};

/// The values drawn for one record. The fields take them in their order: a
/// number takes the next word, a boolean the next flag and a text the next
/// text. An `Option` or a `Nullable` field first takes a flag, which says
/// whether it holds a value.
#[derive(Debug, Clone)]
pub(crate) struct Drawn {
    words: Vec<u64>,
    flags: Vec<bool>,
    texts: Vec<String>,
}

/// More words and flags than `TestRecord` has fields.
const DRAWS: usize = 64;

/// Draws the values of one record.
fn drawn() -> impl Strategy<Value = Drawn> {
    (
        vec(any::<u64>(), DRAWS),
        vec(any::<bool>(), DRAWS),
        // One text for each of `p_string`, `o_string`, `p_str` and `o_str`.
        vec(any::<String>(), 4),
    )
        .prop_map(|(words, flags, texts)| Drawn {
            words,
            flags,
            texts,
        })
}

/// Hands out the values of a `Drawn` one field at a time.
pub(crate) struct Draw<'a> {
    words: std::slice::Iter<'a, u64>,
    flags: std::slice::Iter<'a, bool>,
    texts: std::slice::Iter<'a, String>,
}

impl<'a> Draw<'a> {
    fn new(d: &'a Drawn) -> Self {
        Self {
            words: d.words.iter(),
            flags: d.flags.iter(),
            texts: d.texts.iter(),
        }
    }

    fn word(&mut self) -> u64 {
        *self.words.next().expect("`DRAWS` words cover every field")
    }

    fn flag(&mut self) -> bool {
        *self.flags.next().expect("`DRAWS` flags cover every field")
    }

    fn text(&mut self) -> &'a String {
        self.texts.next().expect("four texts cover the text fields")
    }
}

/// A value of a field, as the test compares it. An int compares by its
/// value, and a float by its bits, because a drawn NaN is not equal to
/// itself.
#[derive(Debug, PartialEq)]
pub(crate) enum Cell<'a> {
    Missing,
    Int(i128),
    Float(u64),
    Bool(bool),
    Text(&'a str),
}

/// A field type that the test draws and compares. `'a` is the lifetime of the
/// drawn values, which a `&str` field borrows.
pub(crate) trait TestValue<'a>: Sized {
    fn draw(d: &mut Draw<'a>) -> Self;
    fn cell(&self) -> Cell<'_>;
}

// Writes `TestValue` for each int type. A drawn int is the first bytes of a
// word.
macro_rules! test_ints {
    ($($t:ty),*) => {$(
        impl TestValue<'_> for $t {
            fn draw(d: &mut Draw<'_>) -> Self {
                let bytes = d.word().to_ne_bytes();
                Self::from_ne_bytes(bytes[..size_of::<Self>()].try_into().expect("a word holds every int"))
            }

            fn cell(&self) -> Cell<'_> {
                Cell::Int(i128::try_from(*self).expect("an i128 holds every int"))
            }
        }
    )*};
}

test_ints!(i8, i16, i32, i64, u8, u16, u32, u64, isize, usize);

impl TestValue<'_> for f16 {
    fn draw(d: &mut Draw<'_>) -> Self {
        let bytes = d.word().to_ne_bytes();
        f16::from_bits(u16::from_ne_bytes([bytes[0], bytes[1]]))
    }

    fn cell(&self) -> Cell<'_> {
        Cell::Float(u64::from(self.to_bits()))
    }
}

impl TestValue<'_> for f32 {
    fn draw(d: &mut Draw<'_>) -> Self {
        let bytes = d.word().to_ne_bytes();
        f32::from_bits(u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn cell(&self) -> Cell<'_> {
        Cell::Float(u64::from(self.to_bits()))
    }
}

impl TestValue<'_> for f64 {
    fn draw(d: &mut Draw<'_>) -> Self {
        f64::from_bits(d.word())
    }

    fn cell(&self) -> Cell<'_> {
        Cell::Float(self.to_bits())
    }
}

impl TestValue<'_> for bool {
    fn draw(d: &mut Draw<'_>) -> Self {
        d.flag()
    }

    fn cell(&self) -> Cell<'_> {
        Cell::Bool(*self)
    }
}

impl TestValue<'_> for String {
    fn draw(d: &mut Draw<'_>) -> Self {
        d.text().clone()
    }

    fn cell(&self) -> Cell<'_> {
        Cell::Text(self)
    }
}

impl<'a> TestValue<'a> for &'a str {
    fn draw(d: &mut Draw<'a>) -> Self {
        d.text()
    }

    fn cell(&self) -> Cell<'_> {
        Cell::Text(self)
    }
}

impl<'a, T: TestValue<'a>> TestValue<'a> for Option<T> {
    fn draw(d: &mut Draw<'a>) -> Self {
        // The value is drawn also for a `None`, so that the fields after it
        // take the same words whatever the flag.
        let present = d.flag();
        let value = T::draw(d);
        present.then_some(value)
    }

    fn cell(&self) -> Cell<'_> {
        self.as_ref().map_or(Cell::Missing, T::cell)
    }
}

// `get` returns the value as an owned copy, and `cell` borrows that copy for a
// moment. The bound lets `T` give a cell for any such borrow.
impl<'a, T: InPlaceValue + for<'b> TestValue<'b>> TestValue<'a> for Nullable<T> {
    fn draw(d: &mut Draw<'a>) -> Self {
        // The value is drawn also for a missing one, as for an `Option`.
        let present = d.flag();
        let value = T::draw(d);
        if present {
            Nullable::some(value)
        } else {
            Nullable::none()
        }
    }

    fn cell(&self) -> Cell<'_> {
        // A number or a boolean borrows nothing, so its cell outlives the
        // value that `get` returns.
        self.get().map_or(Cell::Missing, |v| match v.cell() {
            Cell::Int(i) => Cell::Int(i),
            Cell::Float(f) => Cell::Float(f),
            Cell::Bool(b) => Cell::Bool(b),
            Cell::Missing | Cell::Text(_) => {
                unreachable!("a `Nullable` holds a number or a boolean")
            }
        })
    }
}

/// Returns the value of `column` at `row`, read through the engine's types.
fn read_back<'c>(column: &Column<'c>, row: usize) -> Cell<'c> {
    let (Kind::Ints(_, marking)
    | Kind::Floats(_, marking)
    | Kind::Booleans(_, marking)
    | Kind::Text(_, marking)
    | Kind::List(_, marking)) = column.kind();
    // A bitmap marks a present row with a set bit, and a byte mask marks a
    // missing row with a byte that is not zero.
    let missing = match marking {
        Marking::Never => false,
        Marking::Bitmap(bits) => !bits.get(row),
        Marking::ByteMask(mask) => mask.get(row) != 0,
    };
    if missing {
        return Cell::Missing;
    }
    match column.kind() {
        Kind::Ints(ints, _) => Cell::Int(match ints {
            Ints::I8(v) => i128::from(v.get(row)),
            Ints::I16(v) => i128::from(v.get(row)),
            Ints::I32(v) => i128::from(v.get(row)),
            Ints::I64(v) => i128::from(v.get(row)),
            Ints::U8(v) => i128::from(v.get(row)),
            Ints::U16(v) => i128::from(v.get(row)),
            Ints::U32(v) => i128::from(v.get(row)),
            Ints::U64(v) => i128::from(v.get(row)),
        }),
        Kind::Floats(floats, _) => Cell::Float(match floats {
            Floats::F16(v) => u64::from(v.get(row).to_bits()),
            Floats::F32(v) => u64::from(v.get(row).to_bits()),
            Floats::F64(v) => v.get(row).to_bits(),
        }),
        Kind::Booleans(Booleans::Bytes(v), _) => Cell::Bool(v.get(row) != 0),
        Kind::Text(Text::Pieces(pieces), _) => {
            Cell::Text(std::str::from_utf8(Texts::get(pieces, row)).expect("a piece holds UTF-8"))
        }
        // The adapter builds booleans of one byte each and texts as pieces,
        // and no bit-packed booleans, other text layouts or lists.
        _ => panic!("the adapter builds no column of this layout"),
    }
}

/// The struct two deep in `TestRecord`, at an offset other than 0 in its
/// parent `Inner`.
#[repr(C)]
pub(crate) struct Deep {
    // `flag` puts `x` at an offset other than 0, and no rule reads it.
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
    // `flag` puts `deep` at an offset other than 0, and no rule reads it.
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

/// Builds the nested struct from the next drawn values.
fn build_inner(d: &mut Draw<'_>) -> Inner {
    Inner {
        flag: TestValue::draw(d),
        deep: Deep {
            flag: TestValue::draw(d),
            x: TestValue::draw(d),
        },
    }
}

// Writes `TestRecord`, its `Fields` impl, the list of the paths of its value
// fields, `build`, which builds a record from drawn values, and `value_of`,
// which reads the field at a path of a record. Each line names a leaf type
// and the Rust names of its plain field, its `Option` field and, for a number
// or a boolean, its `Nullable` field. Each field's key is its Rust name.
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

        /// The path of each leaf field that the `Fields` impl of `TestRecord`
        /// lists, with dots between its keys.
        pub(crate) const VALUE_PATHS: &[&str] = &[
            "tag",
            "inner.deep.x",
            "customerId",
            $(stringify!($plain), stringify!($option), $(stringify!($nullable),)?)*
        ];

        /// Builds a record from the values of `drawn`.
        fn build<$lt>(drawn: &$lt Drawn) -> TestRecord<$lt> {
            let d = &mut Draw::new(drawn);
            // A struct literal evaluates its fields in the order written, so
            // the fields take the drawn values in the order of this list.
            TestRecord {
                tag: TestValue::draw(d),
                inner: build_inner(d),
                customer_id: TestValue::draw(d),
                $(
                    $plain: TestValue::draw(d),
                    $option: TestValue::draw(d),
                    $($nullable: TestValue::draw(d),)?
                )*
            }
        }

        /// Returns the value of the field at `path` of `record`.
        fn value_of<'r>(record: &'r TestRecord<'_>, path: &str) -> Cell<'r> {
            match path {
                "tag" => record.tag.cell(),
                "inner.deep.x" => record.inner.deep.x.cell(),
                "customerId" => record.customer_id.cell(),
                $(
                    stringify!($plain) => record.$plain.cell(),
                    stringify!($option) => record.$option.cell(),
                    $(stringify!($nullable) => record.$nullable.cell(),)?
                )*
                _ => panic!("`{path}` is no value field"),
            }
        }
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

/// Plans one rule per text and returns the program. Each rule's id is its
/// index plus 1.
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

proptest! {
    /// Every column of a batch reads, at each record, the value of that
    /// record's field, and marks a `None` or a missing `Nullable` as no value.
    #[test]
    fn each_column_reads_the_values_of_its_records(drawn in vec(drawn(), 0..200)) {
        // The test builds a batch over drawn records and reads each column
        // back.
        //
        // 1. It builds the records from the drawn values.
        // 2. It builds the batch for a rule set that reads every value field.
        // 3. It reads each column at each record and compares it with the
        //    record's own field.

        // 1. build the records
        let records = drawn.iter().map(build).collect::<Vec<_>>();

        // 2. build the batch
        let program = every_value_field();
        let places = FieldPlaces::<TestRecord<'_>>::find(program.fields()).expect("no rule reads a struct");
        let batch = StructBatch::read(&places, &records);

        // 3. compare each column with its records
        for (field, column) in program.fields().paths().iter().zip(batch.columns()) {
            let name = VALUE_PATHS.iter().find(|p| path(p) == *field).expect("every field is a value field");
            let column = column.expect("the struct has every value field");
            for (row, record) in records.iter().enumerate() {
                prop_assert_eq!(read_back(&column, row), value_of(record, name), "{} of record {}", name, row);
            }
        }
    }
}

proptest! {
    /// The columns of a slice of one record read, at row 0, what the columns
    /// of the slice that holds the record read at its row, and both read the
    /// record's own field. The engine's own
    /// tests show that a batch gives each record the outcome it gets alone,
    /// so with this property one struct gets its batch outcome.
    #[test]
    fn a_slice_of_one_has_the_columns_of_its_row(drawn in vec(drawn(), 1..200)) {
        let records = drawn.iter().map(build).collect::<Vec<_>>();
        let program = every_value_field();
        let places = FieldPlaces::<TestRecord<'_>>::find(program.fields()).expect("no rule reads a struct");
        let batch = StructBatch::read(&places, &records);
        let columns = batch.columns();
        for (row, record) in records.iter().enumerate() {
            let one = StructBatch::read(&places, std::slice::from_ref(record));
            let fields = program.fields().paths().iter().zip(columns.iter().zip(one.columns()));
            for (field, (column, single)) in fields {
                let name = VALUE_PATHS.iter().find(|p| path(p) == *field).expect("every field is a value field");
                let column = column.as_ref().expect("the struct has every value field");
                let single = single.expect("the struct has every value field");
                // Both readings equal the record's own field, so a fault that
                // both batches share does not pass.
                prop_assert_eq!(read_back(&single, 0), value_of(record, name), "{} of record {}", name, row);
                prop_assert_eq!(read_back(column, row), value_of(record, name), "{} of record {}", name, row);
            }
        }
    }
}

/// An empty slice gives a batch of zero rows, with a column of zero rows for
/// each field. An empty slice has a dangling address, and in a debug build
/// `Strided::from_raw` asserts that the address that each read in place gets
/// from it stays aligned.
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

/// A rule path that ends at a nested struct is refused, with the path from the
/// root in the error.
#[test]
fn a_path_to_a_nested_struct_is_refused() {
    let program = program(&["inner.deep is None"]);
    let refused = FieldPlaces::<TestRecord<'_>>::find(program.fields()).err();
    assert_eq!(
        refused,
        Some(StructValue {
            path: path("inner.deep")
        })
    );
}

/// A key the struct lacks, an index segment and a path past a leaf each get
/// no place, and the field beside them keeps its place. Such a field reads as
/// missing, as a record without the field reads in a source whose schema
/// varies. A nested struct read as a value is refused instead, because the
/// engine has no column for a struct.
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

/// An array of two `u32`, whose impl lists the key `a` for both. `Fields`
/// takes any type, so an array stands in for a struct here and below. A
/// struct would hold a field that no code reads, which the lint for dead code
/// refuses.
type TwoKeysAlike = [u32; 2];

// SAFETY: each listed `u32` lies inside the array at an aligned offset.
unsafe impl Fields for TwoKeysAlike {
    const FIELDS: &'static [StructField] = &[
        StructField::plain::<u32>("a", 0),
        StructField::plain::<u32>("a", 4),
    ];
}

/// Of two fields with one key, the rules read the first that the impl lists.
#[test]
fn the_first_of_two_fields_with_one_key_wins() {
    let program = program(&["a is None"]);
    let found =
        FieldPlaces::<TwoKeysAlike>::find(program.fields()).expect("no rule reads a struct");
    let offset = found.places()[0].map(|p| p.offset);
    assert_eq!(offset, Some(0));
}

/// An array of 8 bytes.
type EightBytes = [u64; 1];

// SAFETY: none. The impl lists a `u64` at offset 8 of an 8-byte struct to
// break the contract on purpose. `find` reads no memory, so the test that
// uses it reads none either.
unsafe impl Fields for EightBytes {
    const FIELDS: &'static [StructField] = &[StructField::plain::<u64>("a", 8)];
}

/// An array of 16 bytes, which stands in for a struct.
type SixteenBytes = [u64; 2];

// SAFETY: none. The nested struct lies at offset 8, and its `x` lies at offset
// 8 inside it, so `x` covers bytes 16 to 24 of a 16-byte array. `find` reads
// no memory.
unsafe impl Fields for SixteenBytes {
    const FIELDS: &'static [StructField] = &[StructField::nested(
        "n",
        8,
        &[StructField::plain::<u64>("x", 8)],
    )];
}

/// Returns whether `find` panics on the fields of `S` that the rule `text`
/// reads. `find` holds each placed field against `size_of::<S>()`. Each impl
/// that the tests pass here lists one field, which the rule reads, so only
/// that check can make `find` panic.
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

/// `find` checks each placed field at its offset from the start of the outer
/// struct. The property test runs the same check over every field of
/// `TestRecord`, each of which fits, so the check also accepts a field that
/// fits.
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
