//! The tests of the adapter over `TestRecord`. A leaf type is the type of a
//! field with no fields of its own. `TestRecord` has a field of each leaf
//! type, plain and as `Option`, a `Nullable` of each number and boolean type,
//! four list fields of each leaf type, a field whose key differs from its Rust
//! name, a struct nested two deep, and a `Shell` as a `Nullable` and as an
//! `Option`, each of which holds a `Pair` as a `Nullable` and as an `Option`.
//! The rule sets come from the engine's `parse` and `plan`.
//!
//! The property test `each_column_reads_the_values_of_its_records` compares
//! each column with the values of the fields of its records, so a wrong offset
//! shows at its field and its record.

use std::collections::BTreeMap;
use std::mem::{offset_of, size_of};

use proptest::collection::vec;
use proptest::prelude::*;
use trapperkeeper_engine::column::{
    AnyOffsets, Booleans, Column, Floats, Ints, Kind, List, Marking, Text, Texts,
};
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
/// whether it holds a value. A list takes a word for its length and then its
/// elements.
#[derive(Debug, Clone)]
pub(crate) struct Drawn {
    words: Vec<u64>,
    flags: Vec<bool>,
    texts: Vec<String>,
}

/// More words and flags than the fields of `TestRecord` take. The fields take
/// at most 296 words, most of them for the lists of numbers, which take up to
/// four words each.
const DRAWS: usize = 320;

/// The texts that the fields of `TestRecord` take: one for each of
/// `p_string`, `o_string`, `p_str`, `o_str` and the `p_string` of each of the
/// four `Pair`s, and three for each of the eight lists of texts.
const TEXTS: usize = 32;

/// Draws the values of one record.
fn drawn() -> impl Strategy<Value = Drawn> {
    (
        vec(any::<u64>(), DRAWS),
        vec(any::<bool>(), DRAWS),
        vec(any::<String>(), TEXTS),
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
        self.texts
            .next()
            .expect("`TEXTS` texts cover the text fields")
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
    List(Vec<Cell<'a>>),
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

/// Draws an `Option` from a flag and a value.
fn draw_option<'a, T>(d: &mut Draw<'a>, draw: impl FnOnce(&mut Draw<'a>) -> T) -> Option<T> {
    // The value is drawn also for a `None`, so that the fields after it take
    // the same words whatever the flag.
    let present = d.flag();
    let value = draw(d);
    present.then_some(value)
}

impl<'a, T: TestValue<'a>> TestValue<'a> for Option<T> {
    fn draw(d: &mut Draw<'a>) -> Self {
        draw_option(d, T::draw)
    }

    fn cell(&self) -> Cell<'_> {
        self.as_ref().map_or(Cell::Missing, T::cell)
    }
}

impl<'a, T: TestValue<'a>> TestValue<'a> for Vec<T> {
    fn draw(d: &mut Draw<'a>) -> Self {
        // A list holds 0 to 3 elements, so empty lists and lists of several
        // elements both come up often.
        let len = d.word() % 4;
        (0..len).map(|_| T::draw(d)).collect()
    }

    fn cell(&self) -> Cell<'_> {
        Cell::List(self.iter().map(T::cell).collect())
    }
}

/// Draws a `Nullable` from a flag and a value. A missing value holds the drawn
/// value as its filler, so a filler that leaks into a column fails the
/// property.
fn draw_nullable<'a, T>(d: &mut Draw<'a>, draw: impl FnOnce(&mut Draw<'a>) -> T) -> Nullable<T> {
    // The value is drawn also for a missing one, as for an `Option`.
    let present = d.flag();
    let value = draw(d);
    if present {
        Nullable::some(value)
    } else {
        Nullable::none_with(value)
    }
}

impl<'a, T: InPlaceValue + TestValue<'a>> TestValue<'a> for Nullable<T> {
    fn draw(d: &mut Draw<'a>) -> Self {
        draw_nullable(d, T::draw)
    }

    fn cell(&self) -> Cell<'_> {
        self.as_ref().map_or(Cell::Missing, T::cell)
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
        Kind::List(List::Offsets(AnyOffsets::U64(lists)), _) => Cell::List(
            lists
                .range(row)
                .map(|i| read_back(lists.storage(), i))
                .collect(),
        ),
        // The adapter builds booleans of one byte each, texts as pieces and
        // lists over `u64` offsets, and no column of another layout.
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

/// A struct under a `Nullable` or an `Option` struct of `TestRecord`, which
/// the test draws and reads by path.
trait TestStruct: Sized {
    fn draw(d: &mut Draw<'_>) -> Self;
    /// Returns the value of the field at `path` below the struct, such as
    /// `n_pair.p_u32` of a `Shell`.
    fn cell_at(&self, path: &str) -> Cell<'_>;
}

/// Returns the value of the field at `path` below `s`, which is missing where
/// `s` is.
fn cell_under<'r, S: TestStruct>(s: Option<&'r S>, path: &str) -> Cell<'r> {
    s.map_or(Cell::Missing, |s| s.cell_at(path))
}

/// The innermost test struct, with a field of each shape that the adapter
/// reads in its own way: a plain number, a `Nullable` number, an `Option`
/// number, a text and a list.
pub(crate) struct Pair {
    pub(crate) p_u32: u32,
    pub(crate) n_u16: Nullable<u16>,
    pub(crate) o_i64: Option<i64>,
    pub(crate) p_string: String,
    pub(crate) l_u8: Vec<u8>,
}

// SAFETY: `offset_of!` gives the offset of each field, the constructor of each
// names the field's type, and Rust aligns every field of a struct for its type
// in any layout.
unsafe impl Fields for Pair {
    const FIELDS: &'static [StructField] = &[
        StructField::plain::<u32>("p_u32", offset_of!(Self, p_u32)),
        StructField::nullable::<u16>("n_u16", offset_of!(Self, n_u16)),
        StructField::option::<i64>("o_i64", offset_of!(Self, o_i64)),
        StructField::plain::<String>("p_string", offset_of!(Self, p_string)),
        StructField::list::<Vec<u8>>("l_u8", offset_of!(Self, l_u8)),
    ];
}

impl TestStruct for Pair {
    fn draw(d: &mut Draw<'_>) -> Self {
        Self {
            p_u32: TestValue::draw(d),
            n_u16: TestValue::draw(d),
            o_i64: TestValue::draw(d),
            p_string: TestValue::draw(d),
            l_u8: TestValue::draw(d),
        }
    }

    fn cell_at(&self, path: &str) -> Cell<'_> {
        match path {
            "p_u32" => self.p_u32.cell(),
            "n_u16" => self.n_u16.cell(),
            "o_i64" => self.o_i64.cell(),
            "p_string" => self.p_string.cell(),
            "l_u8" => self.l_u8.cell(),
            _ => panic!("`{path}` is no field of `Pair`"),
        }
    }
}

/// A plain struct inside `Shell`. Its field is missing wherever the `Shell`
/// around it is missing, which the property checks.
pub(crate) struct Pos {
    pub(crate) p_u32: u32,
}

// SAFETY: `offset_of!` gives the offset of the field, of the type that its
// constructor names.
unsafe impl Fields for Pos {
    const FIELDS: &'static [StructField] =
        &[StructField::plain::<u32>("p_u32", offset_of!(Self, p_u32))];
}

/// The test struct that `TestRecord` holds as a `Nullable` and as an
/// `Option`, with a plain number, a plain struct and a `Pair` under a second
/// `Nullable` and under an `Option`.
pub(crate) struct Shell {
    pub(crate) p_u32: u32,
    pub(crate) pos: Pos,
    pub(crate) n_pair: Nullable<Pair>,
    pub(crate) o_pair: Option<Pair>,
}

// SAFETY: `offset_of!` gives the offset of each field, the constructor of each
// names the field's type, and `Pos` and `Pair` describe their own fields under
// the same contract.
unsafe impl Fields for Shell {
    const FIELDS: &'static [StructField] = &[
        StructField::plain::<u32>("p_u32", offset_of!(Self, p_u32)),
        StructField::nested("pos", offset_of!(Self, pos), Pos::FIELDS),
        StructField::nullable_nested::<Pair>("n_pair", offset_of!(Self, n_pair)),
        StructField::option_nested::<Pair>("o_pair", offset_of!(Self, o_pair)),
    ];
}

impl TestStruct for Shell {
    fn draw(d: &mut Draw<'_>) -> Self {
        Self {
            p_u32: TestValue::draw(d),
            pos: Pos {
                p_u32: TestValue::draw(d),
            },
            n_pair: draw_nullable(d, Pair::draw),
            o_pair: draw_option(d, Pair::draw),
        }
    }

    fn cell_at(&self, path: &str) -> Cell<'_> {
        if let Some(rest) = path.strip_prefix("n_pair.") {
            return cell_under(self.n_pair.as_ref(), rest);
        }
        if let Some(rest) = path.strip_prefix("o_pair.") {
            return cell_under(self.o_pair.as_ref(), rest);
        }
        match path {
            "p_u32" => self.p_u32.cell(),
            "pos.p_u32" => self.pos.p_u32.cell(),
            _ => panic!("`{path}` is no field of `Shell`"),
        }
    }
}

// Writes `TestRecord`, its `Fields` impl, the list of the paths of its value
// fields, `build`, which builds a record from drawn values, and `value_of`,
// which reads the field at a path of a record. Each line names a leaf type
// and the Rust names of its plain field, its `Option` field, its four list
// fields `Vec<T>`, `Option<Vec<T>>`, `Vec<Option<T>>` and
// `Option<Vec<Option<T>>>` and, for a number or a boolean, its `Nullable`
// field. Each field's key is its Rust name.
macro_rules! test_record {
    (
        <$lt:lifetime>
        $(
            $leaf:ty => $plain:ident, $option:ident,
            $list:ident, $option_list:ident, $list_options:ident, $option_list_options:ident
            $(, $nullable:ident)?;
        )*
    ) => {
        /// A record with a field of each leaf type in each shape. The leading
        /// `tag` puts `inner` at an offset other than 0.
        #[repr(C)]
        pub(crate) struct TestRecord<$lt> {
            pub(crate) tag: u8,
            pub(crate) inner: Inner,
            // Rules read this field as `customerId`.
            pub(crate) customer_id: u32,
            pub(crate) n_shell: Nullable<Shell>,
            pub(crate) o_shell: Option<Shell>,
            $(
                pub(crate) $plain: $leaf,
                pub(crate) $option: Option<$leaf>,
                pub(crate) $list: Vec<$leaf>,
                pub(crate) $option_list: Option<Vec<$leaf>>,
                pub(crate) $list_options: Vec<Option<$leaf>>,
                pub(crate) $option_list_options: Option<Vec<Option<$leaf>>>,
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
                StructField::nullable_nested::<Shell>("n_shell", offset_of!(Self, n_shell)),
                StructField::option_nested::<Shell>("o_shell", offset_of!(Self, o_shell)),
                $(
                    StructField::plain::<$leaf>(stringify!($plain), offset_of!(Self, $plain)),
                    StructField::option::<$leaf>(stringify!($option), offset_of!(Self, $option)),
                    StructField::list::<Vec<$leaf>>(stringify!($list), offset_of!(Self, $list)),
                    StructField::option_list::<Vec<$leaf>>(
                        stringify!($option_list),
                        offset_of!(Self, $option_list),
                    ),
                    StructField::list::<Vec<Option<$leaf>>>(
                        stringify!($list_options),
                        offset_of!(Self, $list_options),
                    ),
                    StructField::option_list::<Vec<Option<$leaf>>>(
                        stringify!($option_list_options),
                        offset_of!(Self, $option_list_options),
                    ),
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
            "n_shell.p_u32",
            "n_shell.pos.p_u32",
            "n_shell.n_pair.p_u32",
            "n_shell.n_pair.n_u16",
            "n_shell.n_pair.o_i64",
            "n_shell.n_pair.p_string",
            "n_shell.n_pair.l_u8",
            "n_shell.o_pair.p_u32",
            "n_shell.o_pair.n_u16",
            "n_shell.o_pair.o_i64",
            "n_shell.o_pair.p_string",
            "n_shell.o_pair.l_u8",
            "o_shell.p_u32",
            "o_shell.pos.p_u32",
            "o_shell.n_pair.p_u32",
            "o_shell.n_pair.n_u16",
            "o_shell.n_pair.o_i64",
            "o_shell.n_pair.p_string",
            "o_shell.n_pair.l_u8",
            "o_shell.o_pair.p_u32",
            "o_shell.o_pair.n_u16",
            "o_shell.o_pair.o_i64",
            "o_shell.o_pair.p_string",
            "o_shell.o_pair.l_u8",
            $(
                stringify!($plain),
                stringify!($option),
                stringify!($list),
                stringify!($option_list),
                stringify!($list_options),
                stringify!($option_list_options),
                $(stringify!($nullable),)?
            )*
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
                n_shell: draw_nullable(d, Shell::draw),
                o_shell: draw_option(d, Shell::draw),
                $(
                    $plain: TestValue::draw(d),
                    $option: TestValue::draw(d),
                    $list: TestValue::draw(d),
                    $option_list: TestValue::draw(d),
                    $list_options: TestValue::draw(d),
                    $option_list_options: TestValue::draw(d),
                    $($nullable: TestValue::draw(d),)?
                )*
            }
        }

        /// Returns the value of the field at `path` of `record`.
        fn value_of<'r>(record: &'r TestRecord<'_>, path: &str) -> Cell<'r> {
            if let Some(rest) = path.strip_prefix("n_shell.") {
                return cell_under(record.n_shell.as_ref(), rest);
            }
            if let Some(rest) = path.strip_prefix("o_shell.") {
                return cell_under(record.o_shell.as_ref(), rest);
            }
            match path {
                "tag" => record.tag.cell(),
                "inner.deep.x" => record.inner.deep.x.cell(),
                "customerId" => record.customer_id.cell(),
                $(
                    stringify!($plain) => record.$plain.cell(),
                    stringify!($option) => record.$option.cell(),
                    stringify!($list) => record.$list.cell(),
                    stringify!($option_list) => record.$option_list.cell(),
                    stringify!($list_options) => record.$list_options.cell(),
                    stringify!($option_list_options) => record.$option_list_options.cell(),
                    $(stringify!($nullable) => record.$nullable.cell(),)?
                )*
                _ => panic!("`{path}` is no value field"),
            }
        }
    };
}

test_record! {
    <'a>
    i8 => p_i8, o_i8, l_i8, ol_i8, le_i8, ole_i8, n_i8;
    i16 => p_i16, o_i16, l_i16, ol_i16, le_i16, ole_i16, n_i16;
    i32 => p_i32, o_i32, l_i32, ol_i32, le_i32, ole_i32, n_i32;
    i64 => p_i64, o_i64, l_i64, ol_i64, le_i64, ole_i64, n_i64;
    u8 => p_u8, o_u8, l_u8, ol_u8, le_u8, ole_u8, n_u8;
    u16 => p_u16, o_u16, l_u16, ol_u16, le_u16, ole_u16, n_u16;
    u32 => p_u32, o_u32, l_u32, ol_u32, le_u32, ole_u32, n_u32;
    u64 => p_u64, o_u64, l_u64, ol_u64, le_u64, ole_u64, n_u64;
    isize => p_isize, o_isize, l_isize, ol_isize, le_isize, ole_isize, n_isize;
    usize => p_usize, o_usize, l_usize, ol_usize, le_usize, ole_usize, n_usize;
    f16 => p_f16, o_f16, l_f16, ol_f16, le_f16, ole_f16, n_f16;
    f32 => p_f32, o_f32, l_f32, ol_f32, le_f32, ole_f32, n_f32;
    f64 => p_f64, o_f64, l_f64, ol_f64, le_f64, ole_f64, n_f64;
    bool => p_bool, o_bool, l_bool, ol_bool, le_bool, ole_bool, n_bool;
    String => p_string, o_string, l_string, ol_string, le_string, ole_string;
    &'a str => p_str, o_str, l_str, ol_str, le_str, ole_str;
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
    /// record's field, and marks a `None`, a missing `Nullable`, a `None`
    /// list and a `None` element as no value. A slice of one record reads the
    /// same value at row 0. The engine's test
    /// `a_batch_gives_each_record_its_outcome_alone` shows that equal column
    /// values give equal outcomes in a batch and alone, so one struct also
    /// gets its batch outcome.
    #[test]
    fn each_column_reads_the_values_of_its_records(drawn in vec(drawn(), 0..200)) {
        // The test builds a batch over drawn records, and a batch over each
        // record alone, and reads each column back.
        //
        // 1. It builds the records from the drawn values.
        // 2. It builds the batch for a rule set that reads every value field.
        // 3. For each record, it reads each column at the record's row, and
        //    the column of a slice of that record alone at row 0, and
        //    compares both with the record's own field. The columns exist only
        //    inside the closures of `with_columns`, so each check returns its
        //    error through both closures.

        // 1. build the records
        let records = drawn.iter().map(build).collect::<Vec<_>>();

        // 2. build the batch
        let program = every_value_field();
        let places = FieldPlaces::<TestRecord<'_>>::find(program.fields()).expect("no rule reads a struct");
        let batch = StructBatch::read(&places, &records);

        // 3. compare the columns with the records
        batch.with_columns(|columns| -> Result<(), TestCaseError> {
            for (row, record) in records.iter().enumerate() {
                let one = StructBatch::read(&places, std::slice::from_ref(record));
                one.with_columns(|singles| -> Result<(), TestCaseError> {
                    // The paths and both lists of columns follow the field
                    // numbers, so the zip pairs each path with its own columns.
                    let fields = program.fields().paths().iter().zip(columns.iter().zip(singles));
                    for (field, (column, single)) in fields {
                        let name = VALUE_PATHS.iter().find(|p| path(p) == *field).expect("every field is a value field");
                        let column = column.as_ref().expect("the struct has every value field");
                        let single = single.as_ref().expect("the struct has every value field");
                        prop_assert_eq!(read_back(column, row), value_of(record, name), "{} of record {}", name, row);
                        prop_assert_eq!(read_back(single, 0), value_of(record, name), "{} alone, record {}", name, row);
                    }
                    Ok(())
                })?;
            }
            Ok(())
        })?;
    }
}

/// A record of the four forms of a slice field, each borrowing a list field of
/// a `TestRecord`.
struct SliceRecord<'a> {
    s_u16: &'a [u16],
    os_str: Option<&'a [&'a str]>,
    se_f64: &'a [Option<f64>],
    ose_bool: Option<&'a [Option<bool>]>,
}

// SAFETY: `offset_of!` gives the offset of each field, the constructor of each
// names the field's type, and Rust aligns every field of a struct for its type
// in any layout.
unsafe impl<'a> Fields for SliceRecord<'a> {
    const FIELDS: &'static [StructField] = &[
        StructField::list::<&'a [u16]>("s_u16", offset_of!(Self, s_u16)),
        StructField::option_list::<&'a [&'a str]>("os_str", offset_of!(Self, os_str)),
        StructField::list::<&'a [Option<f64>]>("se_f64", offset_of!(Self, se_f64)),
        StructField::option_list::<&'a [Option<bool>]>("ose_bool", offset_of!(Self, ose_bool)),
    ];
}

/// Pairs the key of each field of `SliceRecord` with the key of the field of
/// `TestRecord` that it borrows.
const BORROWED: [(&str, &str); 4] = [
    ("s_u16", "l_u16"),
    ("os_str", "ol_str"),
    ("se_f64", "le_f64"),
    ("ose_bool", "ole_bool"),
];

proptest! {
    /// A slice field of each form reads, at each record, the value of the
    /// `Vec` field that it borrows.
    #[test]
    fn slice_fields_read_as_the_vecs_they_borrow(drawn in vec(drawn(), 0..200)) {
        let records = drawn.iter().map(build).collect::<Vec<_>>();
        let slices = records
            .iter()
            .map(|r| SliceRecord {
                s_u16: &r.l_u16,
                os_str: r.ol_str.as_deref(),
                se_f64: &r.le_f64,
                ose_bool: r.ole_bool.as_deref(),
            })
            .collect::<Vec<_>>();
        let texts = BORROWED.map(|(key, _)| format!("{key} is None"));
        let program = program(&texts.each_ref().map(String::as_str));
        let places = FieldPlaces::<SliceRecord<'_>>::find(program.fields()).expect("no rule reads a struct");
        StructBatch::read(&places, &slices).with_columns(|columns| -> Result<(), TestCaseError> {
            for (field, column) in program.fields().paths().iter().zip(columns) {
                let (_, borrowed) = BORROWED.iter().find(|(key, _)| path(key) == *field).expect("every field is a slice field");
                let column = column.as_ref().expect("the struct has every slice field");
                for (row, record) in records.iter().enumerate() {
                    prop_assert_eq!(read_back(column, row), value_of(record, borrowed), "{} of record {}", borrowed, row);
                }
            }
            Ok(())
        })?;
    }
}

/// An empty slice gives a batch of zero rows, with a column of zero rows for
/// each field. The address of an empty slice dangles. A number or boolean
/// column reads its values where they lie in the records, at an offset from
/// that address, and in a debug build `Strided::from_raw` asserts that the
/// column's first address is aligned. Building the columns of the empty slice
/// runs that assertion for each number and boolean field.
#[test]
fn an_empty_slice_has_columns_of_no_rows() {
    let program = every_value_field();
    let places =
        FieldPlaces::<TestRecord<'_>>::find(program.fields()).expect("no rule reads a struct");
    let batch = StructBatch::read(&places, &[]);
    assert_eq!(batch.rows(), 0);
    batch.with_columns(|columns| {
        for column in columns {
            assert_eq!(column.as_ref().map(Column::rows), Some(0));
        }
    });
}

/// A rule path that ends at a nested struct, plain, `Nullable` or `Option`, is
/// refused, with the path from the root in the error.
#[test]
fn a_path_to_a_nested_struct_is_refused() {
    let cases = [
        ("plain", "inner.deep"),
        ("nullable", "n_shell"),
        ("nullable_inside_nullable", "n_shell.n_pair"),
        ("option", "o_shell"),
        ("option_inside_nullable", "n_shell.o_pair"),
    ];
    for (name, struct_path) in cases {
        let program = program(&[&format!("{struct_path} is None")]);
        let refused = FieldPlaces::<TestRecord<'_>>::find(program.fields()).err();
        let expected = StructValue {
            path: path(struct_path),
        };
        assert_eq!(refused, Some(expected), "{name}");
    }
}

/// A key the struct lacks, an index segment, an index below a list and a path
/// past a leaf each get no place, and the field beside them keeps its place.
/// A place is the offset and the type that `find` records for a field of the
/// struct. A field without a place reads as missing, as a record without the
/// field reads in a source whose schema varies. A nested struct read as a
/// value is refused instead, because the engine has no column for a struct.
#[test]
fn a_path_the_struct_lacks_has_no_place() {
    let cases = [
        ("unknown_key", "unknown is None", vec![key("unknown")]),
        (
            "index_segment",
            "inner[0] is None",
            vec![key("inner"), Segment::Index(0)],
        ),
        // An index path reads as missing, because no language-neutral fixture
        // says yet what it means (ADR-0046).
        (
            "index_below_a_list",
            "l_u32[0] is None",
            vec![key("l_u32"), Segment::Index(0)],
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
    let offset = found.places()[0].as_ref().map(|p| p.offset);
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

/// An array of 32 bytes, which stands in for a struct.
type ThirtyTwoBytes = [u64; 4];

// SAFETY: none. The impl lists an `Option<EightBytes>` of 16 bytes at offset 0,
// which fits the 32 bytes, and `EightBytes` lists a `u64` at offset 8 of its
// own 8 bytes. `find` reads no memory.
unsafe impl Fields for ThirtyTwoBytes {
    const FIELDS: &'static [StructField] = &[StructField::option_nested::<EightBytes>("o", 0)];
}

/// An array of 8 bytes that lists one byte at offset 0, which fits.
type EightSmallBytes = [u8; 8];

// SAFETY: the impl lists a `u8` at offset 0 of the 8 bytes.
unsafe impl Fields for EightSmallBytes {
    const FIELDS: &'static [StructField] = &[StructField::plain::<u8>("b", 0)];
}

/// An array of 4 bytes, which stands in for a struct.
type FourBytes = [u8; 4];

// SAFETY: none. A `Nullable<EightSmallBytes>` takes 9 bytes, so at offset 0
// it runs past the 4 bytes, while its field `b` lies at byte 1 and fits.
// `find` reads no memory.
unsafe impl Fields for FourBytes {
    const FIELDS: &'static [StructField] =
        &[StructField::nullable_nested::<EightSmallBytes>("n", 0)];
}

/// An array of 5 bytes, which stands in for a struct. A type has one `Fields`
/// impl, and `FourBytes` holds the `Nullable` case, so the `Option` case takes
/// another size of array.
type FiveBytes = [u8; 5];

// SAFETY: none. An `Option<EightSmallBytes>` takes 9 bytes, so at offset 0 it
// runs past the 5 bytes, while its field `b` fits its own 8 bytes. `find`
// reads no memory.
unsafe impl Fields for FiveBytes {
    const FIELDS: &'static [StructField] = &[StructField::option_nested::<EightSmallBytes>("o", 0)];
}

/// Returns whether `find` panics on the fields of `S` that the rule `text`
/// reads. Each impl that the tests pass here breaks one size check of `find`
/// and keeps every other, so a panic shows that check.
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

/// `find` checks each placed field, and each `Nullable` or `Option` struct on
/// its way, against its container: the outer struct, or the struct under the
/// last `Option` struct on the way. A `Nullable` lies at a fixed offset of the
/// struct around it, so it changes no container. The property test runs the
/// same checks over every field of `TestRecord`, each of which fits, so the
/// checks also accept a field that fits.
#[cfg(debug_assertions)]
#[test]
fn find_checks_each_placed_field_against_its_container() {
    let cases = [
        (
            "outer_field_past_the_end",
            find_panics::<EightBytes>("a is None"),
        ),
        (
            "nested_field_past_the_end",
            find_panics::<SixteenBytes>("n.x is None"),
        ),
        // `find` holds `a` to the 8 bytes of its `EightBytes`, and `a` ends at
        // byte 16 of it, so that check fails. The `Option` takes 16 bytes at
        // offset 0, so `a` ends inside the 32 bytes of the array, and a check
        // against the array would pass.
        (
            "option_field_past_its_struct",
            find_panics::<ThirtyTwoBytes>("o.a is None"),
        ),
        // The field under each wrapper fits, so only the check of the
        // wrapper itself fails.
        (
            "nullable_struct_past_the_end",
            find_panics::<FourBytes>("n.b is None"),
        ),
        (
            "option_struct_past_the_end",
            find_panics::<FiveBytes>("o.b is None"),
        ),
    ];
    for (name, panicked) in cases {
        assert!(panicked, "{name} passed the check");
    }
}
