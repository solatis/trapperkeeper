//! The fields and batches of the evaluation tests. A field holds the values of
//! its records in one column type and layout, with one marking of the records
//! that have no value. A batch holds fields, builds their columns and runs a
//! bound program over them. `evaluation.rs` and `conformance.rs` build their
//! batches here. The module is apart from `common`, because `Values` holds the
//! unstable `f16`, which the other test crates that declare `common` do not
//! turn on.

// Each test crate that declares this module uses only part of it.
#![allow(dead_code)]

use trapperkeeper_engine::column::{
    AnyOffsets, AnySized, Bits, Booleans, Column, Fixed, Floats, Ints, List, Marking, Offsets,
    PerRecord, Scalar, Shape, SizedLists, Strided, Text, Utf8,
};
use trapperkeeper_engine::exec::{BindError, Bound, Outcomes, SchemaMismatch};
use trapperkeeper_engine::plan::Program;

use crate::common::{LentTexts, OffsetType, TextBuffers, TextLayout, packed};

/// The width of a float field. A literal compared with the field rounds to
/// this width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Width {
    F16,
    F32,
    F64,
}

/// The value of one field of a record, as the reference interpreter of
/// `evaluation.rs`, which evaluates one record at a time, reads it.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    // Every int type fits in an `i128`, so the interpreter compares ints
    // exactly.
    Int(i128),
    Float(f64, Width),
    Bool(bool),
    Text(String),
    // The elements of a list, where `Null` is an element without a value.
    List(Vec<Value>),
    Null,
}

/// Rounds `x` to the nearest float of width `w`.
#[expect(
    clippy::cast_possible_truncation,
    reason = "a float rounds to the width as the language converts it"
)]
pub fn float_as(x: f64, w: Width) -> f64 {
    match w {
        Width::F16 => f64::from(x as f16),
        Width::F32 => f64::from(x as f32),
        Width::F64 => x,
    }
}

/// Rounds the int literal `i` to the nearest float of width `w` in a single
/// rounding, as the executor does. A literal of a rule is an `i64`. Converting to `f64` first and then to `f32` would
/// round twice, which can give a different value.
#[expect(
    clippy::cast_precision_loss,
    reason = "an int rounds to the width as the language converts it"
)]
pub fn int_as(i: i64, w: Width) -> f64 {
    match w {
        Width::F16 => f64::from(i as f16),
        Width::F32 => f64::from(i as f32),
        Width::F64 => i as f64,
    }
}

/// The elements of a list field, of one type.
#[derive(Debug, Clone)]
pub enum Elements {
    Ints(Vec<i64>),
    Floats(Vec<f64>),
    // One byte per element, where a byte that is not zero is true.
    Bools(Vec<u8>),
    // The texts, their bytes end to end, and the offset where each text ends
    // in those bytes, after a first offset of 0.
    Texts(Vec<String>, Vec<u8>, Vec<u32>),
}

impl Elements {
    /// Builds the elements at `indexes`, in that order.
    fn pick(&self, indexes: &[usize]) -> Self {
        match self {
            Self::Ints(v) => Self::Ints(indexes.iter().map(|&i| v[i]).collect()),
            Self::Floats(v) => Self::Floats(indexes.iter().map(|&i| v[i]).collect()),
            Self::Bools(v) => Self::Bools(indexes.iter().map(|&i| v[i]).collect()),
            Self::Texts(texts, ..) => texts_elements(indexes.iter().map(|&i| texts[i].clone())),
        }
    }
}

/// Builds the text elements of `texts`, with their bytes end to end.
pub fn texts_elements(texts: impl IntoIterator<Item = String>) -> Elements {
    let texts: Vec<String> = texts.into_iter().collect();
    let bytes: Vec<u8> = texts.concat().into_bytes();
    let ends = std::iter::once(0)
        .chain(texts.iter().scan(0, |end, t| {
            *end += u32::try_from(t.len()).expect("a short text");
            Some(*end)
        }))
        .collect();
    Elements::Texts(texts, bytes, ends)
}

/// How a list field lays out its records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListLayout {
    /// The elements of all records in one column, with the end of each
    /// record as an offset of the given type, as in an Arrow list array.
    Offsets(OffsetType),
    /// The elements of all records in one column, with a start and a size of
    /// the given type per record, as in an Arrow list view.
    Sized(OffsetType),
    /// The same number of elements in every record, as in a two-dimensional
    /// numpy array.
    Fixed,
    /// One column per record, as in a numpy array of dtype `object`.
    PerRecord,
}

/// A list of positions in the element column, in each of the four offset
/// types, because a column borrows them in the type that its layout names.
#[derive(Debug, Clone)]
struct OffsetSets {
    i32s: Vec<i32>,
    i64s: Vec<i64>,
    u32s: Vec<u32>,
    u64s: Vec<u64>,
}

impl OffsetSets {
    /// Converts `positions` to each of the four offset types.
    fn new(positions: &[usize]) -> Self {
        fn convert<O: TryFrom<usize>>(positions: &[usize]) -> Vec<O> {
            positions
                .iter()
                .map(|&p| {
                    // `expect` needs a `Debug` error, which `O::Error` need not
                    // be, so the error is dropped.
                    O::try_from(p)
                        .map_err(|_| ())
                        .expect("a short list fits every offset type")
                })
                .collect()
        }
        Self {
            i32s: convert(positions),
            i64s: convert(positions),
            u32s: convert(positions),
            u64s: convert(positions),
        }
    }
}

/// The values of a list field: the elements of all records in one element
/// column, which elements have a value, where each record's elements lie, and
/// the layout its column takes. A sized layout keeps its records in reverse
/// order in the element column, so that its starts descend, which the other
/// layouts never test.
#[derive(Debug, Clone)]
pub struct ListValues {
    elements: Elements,
    // One byte per element, 1 for an element without a value.
    mask: Vec<u8>,
    // The index of the first element of each record, and the number of its
    // elements, which `range` reads.
    starts: Vec<usize>,
    sizes: Vec<usize>,
    // The ends of the records in the element column, with a 0 in front, as an
    // offsets layout reads them. They ascend in every layout but the sized one.
    ends: OffsetSets,
    // `starts` and `sizes` in the four offset types, which a sized layout
    // borrows.
    sized: (OffsetSets, OffsetSets),
    layout: ListLayout,
}

impl ListValues {
    /// Builds the values of records whose elements are `elements`, in record
    /// order, where `present` says which elements have a value and record `i`
    /// holds `sizes[i]` elements, in `layout`. Panics for the fixed layout
    /// when the sizes differ.
    pub fn new(elements: &Elements, present: &[bool], sizes: &[usize], layout: ListLayout) -> Self {
        // The function lays out the elements of the records in the element
        // column, then records where each record's elements lie.
        //
        // 1. It finds the elements of each record in the order they arrive.
        // 2. It stores the elements and their mask bytes record by record, in
        //    reverse order for the sized layout and in record order for the
        //    others. Sized lists may lie in any order, and records stored back
        //    to front give starts that descend.
        // 3. It records the start of each record in the stored elements, and
        //    the ends and sizes in the four offset types.

        // A fixed layout gives every record the same number of elements.
        assert!(
            layout != ListLayout::Fixed || sizes.windows(2).all(|w| w[0] == w[1]),
            "the records of a fixed layout have one size"
        );

        // 1. find the elements of each record
        let given: Vec<std::ops::Range<usize>> = sizes
            .iter()
            .scan(0, |end, &n| {
                let start = *end;
                *end += n;
                Some(start..*end)
            })
            .collect();

        // 2. store the records
        let order: Vec<usize> = match layout {
            ListLayout::Sized(_) => (0..sizes.len()).rev().collect(),
            _ => (0..sizes.len()).collect(),
        };
        let indexes: Vec<usize> = order.iter().flat_map(|&r| given[r].clone()).collect();
        let stored = elements.pick(&indexes);
        let mask = indexes.iter().map(|&i| u8::from(!present[i])).collect();

        // 3. record where each record lies
        let mut starts = vec![0; sizes.len()];
        let mut at = 0;
        for &r in &order {
            starts[r] = at;
            at += sizes[r];
        }
        let ends: Vec<usize> = std::iter::once(0)
            .chain(starts.iter().zip(sizes).map(|(s, n)| s + n))
            .collect();
        Self {
            elements: stored,
            mask,
            ends: OffsetSets::new(&ends),
            sized: (OffsetSets::new(&starts), OffsetSets::new(sizes)),
            starts,
            sizes: sizes.to_vec(),
            layout,
        }
    }

    /// Returns the range of elements of record `row` in the element column.
    fn range(&self, row: usize) -> std::ops::Range<usize> {
        self.starts[row]..self.starts[row] + self.sizes[row]
    }

    /// Builds the column of the elements in `range`. The element column has
    /// one form per scalar type. The fixtures of int, float, boolean and text
    /// fields run the other forms of a column.
    pub fn elements(&self, range: std::ops::Range<usize>) -> Column<'_> {
        let marking = Marking::ByteMask(Strided::from_slice(&self.mask[range.clone()]));
        let column = match &self.elements {
            Elements::Ints(v) => Column::ints(Ints::I64(Strided::from_slice(&v[range])), marking),
            Elements::Floats(v) => {
                Column::floats(Floats::F64(Strided::from_slice(&v[range])), marking)
            }
            Elements::Bools(v) => {
                Column::booleans(Booleans::Bytes(Strided::from_slice(&v[range])), marking)
            }
            Elements::Texts(_, bytes, ends) => {
                // SAFETY: the bytes are the texts end to end, which are UTF-8,
                // and the ends of the texts in the range are in order inside
                // the bytes.
                // A range of n texts has n + 1 ends, so the slice includes
                // `range.end`. The first end is where the first text of the
                // range starts, and an offsets layout reads from there.
                let texts =
                    unsafe { Offsets::new(&ends[range.start..=range.end], Utf8::new(bytes)) };
                Column::text(Text::Offsets(AnyOffsets::U32(texts)), marking)
            }
        };
        column.expect("one mask byte per element")
    }

    /// Returns the columns that the list column borrows: one per record for
    /// the column-per-record layout, and the one element column otherwise.
    pub fn lend(&self) -> Vec<Column<'_>> {
        match self.layout {
            ListLayout::PerRecord => (0..self.sizes.len())
                .map(|r| self.elements(self.range(r)))
                .collect(),
            // The mask has one byte per element, so its length is the number
            // of elements.
            _ => vec![self.elements(0..self.mask.len())],
        }
    }

    /// Returns the list layout over `columns`, which `lend` gave.
    pub fn list<'a>(&'a self, columns: &'a [Column<'a>]) -> List<'a> {
        let (sized_starts, sized_sizes) = &self.sized;
        match self.layout {
            ListLayout::PerRecord => {
                // `PerRecord::new` takes the shape of the records' columns,
                // which hold scalars and have depth 0. The list column's own
                // shape is one level deeper.
                let shape = Shape {
                    scalar: self.scalar(),
                    depth: 0,
                };
                // Every record's column comes from the same elements, so all of
                // them have this shape and `new` cannot fail.
                List::PerRecord(PerRecord::new(columns, shape).expect("one shape"))
            }
            // SAFETY: the ends start at 0, ascend, and end at the number of
            // elements, because `new` stores the records in order for this
            // layout.
            ListLayout::Offsets(t) => List::Offsets(unsafe {
                match t {
                    OffsetType::I32 => AnyOffsets::I32(Offsets::new(&self.ends.i32s, &columns[0])),
                    OffsetType::I64 => AnyOffsets::I64(Offsets::new(&self.ends.i64s, &columns[0])),
                    OffsetType::U32 => AnyOffsets::U32(Offsets::new(&self.ends.u32s, &columns[0])),
                    OffsetType::U64 => AnyOffsets::U64(Offsets::new(&self.ends.u64s, &columns[0])),
                }
            }),
            // SAFETY: there is one start per size, and each start plus its
            // size lies inside the element column, which `new` built from the
            // same sizes.
            ListLayout::Sized(t) => List::Sized(unsafe {
                match t {
                    OffsetType::I32 => AnySized::I32(SizedLists::new(
                        &sized_starts.i32s,
                        &sized_sizes.i32s,
                        &columns[0],
                    )),
                    OffsetType::I64 => AnySized::I64(SizedLists::new(
                        &sized_starts.i64s,
                        &sized_sizes.i64s,
                        &columns[0],
                    )),
                    OffsetType::U32 => AnySized::U32(SizedLists::new(
                        &sized_starts.u32s,
                        &sized_sizes.u32s,
                        &columns[0],
                    )),
                    OffsetType::U64 => AnySized::U64(SizedLists::new(
                        &sized_starts.u64s,
                        &sized_sizes.u64s,
                        &columns[0],
                    )),
                }
            }),
            // Every record holds the same number of elements, so that number
            // is the width of a record and the step between two records.
            ListLayout::Fixed => {
                let size = self.sizes.first().copied().unwrap_or(0);
                List::Fixed(
                    Fixed::new(size, size, self.sizes.len(), &columns[0])
                        .expect("the elements hold every record"),
                )
            }
        }
    }

    /// Returns the layout of the list column.
    pub fn layout(&self) -> ListLayout {
        self.layout
    }

    /// Returns the scalar type of the elements.
    pub fn scalar(&self) -> Scalar {
        match self.elements {
            Elements::Ints(_) => Scalar::Int,
            Elements::Floats(_) => Scalar::Float,
            Elements::Bools(_) => Scalar::Bool,
            Elements::Texts(..) => Scalar::Text,
        }
    }

    /// Returns the elements of record `row` for the reference interpreter.
    fn record(&self, row: usize) -> Vec<Value> {
        self.range(row)
            .map(|i| match &self.elements {
                // The mask arm comes first, because an element without a value
                // is a null whatever it holds.
                _ if self.mask[i] != 0 => Value::Null,
                Elements::Ints(v) => Value::Int(v[i].into()),
                // A NaN element is a null, as a NaN row is.
                Elements::Floats(v) if v[i].is_nan() => Value::Null,
                Elements::Floats(v) => Value::Float(v[i], Width::F64),
                Elements::Bools(v) => Value::Bool(v[i] != 0),
                Elements::Texts(texts, ..) => Value::Text(texts[i].clone()),
            })
            .collect()
    }

    /// Builds the values of record `row` alone, in the same layout.
    fn alone(&self, row: usize) -> Self {
        let range = self.range(row);
        let present: Vec<bool> = self.mask[range.clone()].iter().map(|&m| m == 0).collect();
        let elements = self.elements.pick(&range.clone().collect::<Vec<_>>());
        Self::new(&elements, &present, &[range.len()], self.layout)
    }
}

/// The values of one field. A buffer of numbers or of byte booleans holds
/// `step` values per row, and row `r` is the value at index `r * step`.
#[derive(Debug, Clone)]
pub enum Values {
    I8(Vec<i8>),
    I16(Vec<i16>),
    I32(Vec<i32>),
    I64(Vec<i64>),
    U8(Vec<u8>),
    U16(Vec<u16>),
    U32(Vec<u32>),
    U64(Vec<u64>),
    F16(Vec<f16>),
    F32(Vec<f32>),
    F64(Vec<f64>),
    // One byte per value, where a byte that is not zero is true.
    BoolBytes(Vec<u8>),
    // The booleans, and the bytes that hold them one bit per row.
    BoolBits(Vec<bool>, Vec<u8>),
    // The texts, and their buffers in one layout.
    Text(Vec<String>, TextLayout, TextBuffers),
    // A list field holds its positions in four offset types, which would make
    // every variant as large as this one.
    List(Box<ListValues>),
}

/// The borrowed parts that the column of a text or list field needs and that
/// the field does not store itself: the pieces, which point at each text, and
/// the list of long-text buffers of a text column, and the element columns of
/// a list column.
pub enum Lent<'a> {
    Texts(LentTexts<'a>),
    // The element column of a list layout, or one column per record.
    Elements(Vec<Column<'a>>),
}

/// How a field marks its rows without a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    Never,
    // The bitmap starts at this bit of its first byte.
    Bitmap(usize),
    ByteMask,
}

/// One field: its values, the stride of its buffer, which records have a
/// value, and the bitmap and the byte mask that say so.
#[derive(Debug, Clone)]
pub struct Field {
    pub values: Values,
    pub step: usize,
    pub mark: Mark,
    pub present: Vec<bool>,
    // The rows with a value when `mark` is `Bitmap(offset)`, from bit `offset`
    // of the first byte on, and empty otherwise.
    bitmap: Vec<u8>,
    // One byte per row, 1 for a row without a value. Every field holds it,
    // and only a field whose `mark` is `ByteMask` hands it over.
    mask: Vec<u8>,
}

/// A batch: its row count and its fields, where `None` is a field with no
/// column.
#[derive(Debug, Clone)]
pub struct Table {
    pub rows: usize,
    pub fields: Vec<Option<Field>>,
}

/// Describes every `step`-th value of `buffer`, `rows` values in all.
fn strided<T: Copy>(buffer: &[T], step: usize, rows: usize) -> Strided<'_, T> {
    assert!(
        rows == 0 || (rows - 1) * step < buffer.len(),
        "the rows lie inside the buffer"
    );
    // SAFETY: the pointer is the slice's, the stride is `step` values in
    // bytes, and the assertion keeps the last of the `rows` values inside
    // the slice.
    unsafe { Strided::from_raw(buffer.as_ptr(), step * size_of::<T>(), rows) }
}

impl Field {
    /// Builds a field from its values, the stride of its buffer, its marking
    /// and whether each record has a value. It builds the bitmap or the byte
    /// mask that the marking hands over.
    pub fn new(values: Values, step: usize, mark: Mark, present: Vec<bool>) -> Self {
        // Only a bitmap marking hands over a bitmap, and the bitmap starts at
        // the bit that its offset names.
        let bitmap = match mark {
            Mark::Bitmap(offset) => packed(&present, offset),
            _ => Vec::new(),
        };
        // Every field builds the byte mask, which `column` hands over when the
        // marking is a byte mask.
        let byte_mask = present.iter().map(|&p| u8::from(!p)).collect();
        Self {
            values,
            step,
            mark,
            present,
            bitmap,
            mask: byte_mask,
        }
    }

    /// Borrows the buffers of a text or list field for its column. Returns
    /// `None` for a field of any other type. A text column borrows the pieces
    /// and the list of buffers that `LentTexts` holds, and a list column
    /// borrows its element columns, so they must live longer than the column,
    /// and `column` cannot make them itself. A piece points at the bytes of
    /// one text.
    pub fn lend(&self) -> Option<Lent<'_>> {
        match &self.values {
            Values::Text(_, _, buffers) => Some(Lent::Texts(buffers.lend())),
            Values::List(l) => Some(Lent::Elements(l.lend())),
            _ => None,
        }
    }

    /// Builds the column that describes this field's buffers. `lent` holds
    /// what `lend` borrowed for a text or list field.
    pub fn column<'a>(&'a self, lent: Option<&'a Lent<'a>>) -> Column<'a> {
        let rows = self.present.len();
        let marking = match self.mark {
            Mark::Never => Marking::Never,
            Mark::Bitmap(offset) => {
                Marking::Bitmap(Bits::new(&self.bitmap, offset, rows).expect("one bit per row"))
            }
            Mark::ByteMask => Marking::ByteMask(Strided::from_slice(&self.mask)),
        };
        let s = self.step;
        let column = match &self.values {
            Values::I8(v) => Column::ints(Ints::I8(strided(v, s, rows)), marking),
            Values::I16(v) => Column::ints(Ints::I16(strided(v, s, rows)), marking),
            Values::I32(v) => Column::ints(Ints::I32(strided(v, s, rows)), marking),
            Values::I64(v) => Column::ints(Ints::I64(strided(v, s, rows)), marking),
            Values::U8(v) => Column::ints(Ints::U8(strided(v, s, rows)), marking),
            Values::U16(v) => Column::ints(Ints::U16(strided(v, s, rows)), marking),
            Values::U32(v) => Column::ints(Ints::U32(strided(v, s, rows)), marking),
            Values::U64(v) => Column::ints(Ints::U64(strided(v, s, rows)), marking),
            Values::F16(v) => Column::floats(Floats::F16(strided(v, s, rows)), marking),
            Values::F32(v) => Column::floats(Floats::F32(strided(v, s, rows)), marking),
            Values::F64(v) => Column::floats(Floats::F64(strided(v, s, rows)), marking),
            Values::BoolBytes(v) => Column::booleans(Booleans::Bytes(strided(v, s, rows)), marking),
            // A bit-packed column has one bit per record and no stride, and its
            // bits start at bit 0, as `bool_columns` packs them.
            Values::BoolBits(_, bytes) => Column::booleans(
                Booleans::Bits(Bits::new(bytes, 0, rows).expect("one bit per row")),
                marking,
            ),
            Values::Text(..) => match lent {
                Some(Lent::Texts(t)) => Column::text(t.text(), marking),
                _ => unreachable!("a text field lends its texts"),
            },
            Values::List(l) => {
                let Some(Lent::Elements(columns)) = lent else {
                    unreachable!("a list field lends its elements")
                };
                Column::list(l.list(columns), marking)
            }
        };
        column.expect("the marking covers the rows")
    }

    /// Returns the value of row `row` for the reference interpreter.
    pub fn value(&self, row: usize) -> Value {
        if !self.present[row] {
            return Value::Null;
        }
        let at = row * self.step;
        let float = |f: f64, w| {
            if f.is_nan() {
                Value::Null
            } else {
                Value::Float(f, w)
            }
        };
        match &self.values {
            Values::I8(v) => Value::Int(v[at].into()),
            Values::I16(v) => Value::Int(v[at].into()),
            Values::I32(v) => Value::Int(v[at].into()),
            Values::I64(v) => Value::Int(v[at].into()),
            Values::U8(v) => Value::Int(v[at].into()),
            Values::U16(v) => Value::Int(v[at].into()),
            Values::U32(v) => Value::Int(v[at].into()),
            Values::U64(v) => Value::Int(v[at].into()),
            // A NaN is a null in every source, such as Arrow or numpy
            // (ADR-0005).
            Values::F16(v) => float(v[at].into(), Width::F16),
            Values::F32(v) => float(v[at].into(), Width::F32),
            Values::F64(v) => float(v[at], Width::F64),
            Values::BoolBytes(v) => Value::Bool(v[at] != 0),
            // A bit-packed field has a step of 1, so its row is its index.
            Values::BoolBits(bools, _) => Value::Bool(bools[row]),
            // A text or list field has a step of 1, so its row is its index.
            Values::Text(texts, ..) => Value::Text(texts[row].clone()),
            Values::List(l) => Value::List(l.record(row)),
        }
    }

    /// Builds a copy of this field that holds only record `row`, with the same
    /// type, stride and marking.
    pub fn alone(&self, row: usize) -> Self {
        let at = row * self.step;
        // The one-row buffer keeps the stride, so it holds the value and the
        // `step - 1` values of the other slots after it. A field holds `step`
        // values for every record, the last one included, so the span lies
        // inside the buffer.
        let span = at..at + self.step;
        let values = match &self.values {
            Values::I8(v) => Values::I8(v[span].to_vec()),
            Values::I16(v) => Values::I16(v[span].to_vec()),
            Values::I32(v) => Values::I32(v[span].to_vec()),
            Values::I64(v) => Values::I64(v[span].to_vec()),
            Values::U8(v) => Values::U8(v[span].to_vec()),
            Values::U16(v) => Values::U16(v[span].to_vec()),
            Values::U32(v) => Values::U32(v[span].to_vec()),
            Values::U64(v) => Values::U64(v[span].to_vec()),
            Values::F16(v) => Values::F16(v[span].to_vec()),
            Values::F32(v) => Values::F32(v[span].to_vec()),
            Values::F64(v) => Values::F64(v[span].to_vec()),
            Values::BoolBytes(v) => Values::BoolBytes(v[span].to_vec()),
            // A bit-packed field has a step of 1, so its row is its index.
            Values::BoolBits(b, _) => Values::BoolBits(vec![b[row]], packed(&[b[row]], 0)),
            // The fixed-width cells of the one-row buffers are as wide as this
            // text alone. Bind keeps the type and the layout kind of a column
            // and not its width, so the bound program still runs over them.
            Values::Text(texts, layout, _) => {
                let one = [texts[row].clone()];
                Values::Text(one.to_vec(), *layout, TextBuffers::new(&one, *layout))
            }
            Values::List(l) => Values::List(Box::new(l.alone(row))),
        };
        Self::new(values, self.step, self.mark, vec![self.present[row]])
    }
}

impl Table {
    /// Builds a batch that holds only record `row`.
    pub fn alone(&self, row: usize) -> Self {
        Self {
            rows: 1,
            fields: self
                .fields
                .iter()
                .map(|f| f.as_ref().map(|f| f.alone(row)))
                .collect(),
        }
    }

    /// Returns record `row` for the reference interpreter: index `i` holds
    /// the value of field `i` of this batch.
    pub fn record(&self, row: usize) -> Vec<Value> {
        self.fields
            .iter()
            .map(|f| f.as_ref().map_or(Value::Null, |f| f.value(row)))
            .collect()
    }

    /// Borrows the buffers of the text and list fields, one entry per field, for
    /// `columns`. The caller keeps the result in a binding of its own while
    /// it uses the columns.
    pub fn lend(&self) -> Vec<Option<Lent<'_>>> {
        self.fields
            .iter()
            .map(|f| f.as_ref().and_then(Field::lend))
            .collect()
    }

    /// Returns the columns of the fields of a program, in the program's
    /// order. `order[k]` is the index in this batch of the program's field
    /// `k`, and `lent` holds the borrowed buffers that `lend` gives.
    pub fn columns<'a>(
        &'a self,
        lent: &'a [Option<Lent<'a>>],
        order: &[usize],
    ) -> Vec<Option<Column<'a>>> {
        order
            .iter()
            .map(|&i| self.fields[i].as_ref().map(|f| f.column(lent[i].as_ref())))
            .collect()
    }

    /// Binds `program` to the columns of this batch. `order` is as `columns`
    /// takes it. Fails as `Program::bind` fails.
    pub fn bind(&self, program: &Program, order: &[usize]) -> Result<Bound, BindError> {
        let lent = self.lend();
        program.bind(&self.columns(&lent, order))
    }

    /// Runs the bound program over this batch. `order` is as `columns` takes
    /// it. Fails when a column does not fit the bind.
    pub fn outcomes(&self, bound: &Bound, order: &[usize]) -> Result<Outcomes, SchemaMismatch> {
        let lent = self.lend();
        bound.run(self.rows, &self.columns(&lent, order))
    }

    /// Runs the bound program over a batch of record `row` alone, as the
    /// record would run in a batch of its own.
    pub fn outcomes_alone(
        &self,
        bound: &Bound,
        order: &[usize],
        row: usize,
    ) -> Result<Outcomes, SchemaMismatch> {
        // A batch of one record keeps the type of each field and the kind of
        // its layout, so the bind of the whole batch fits it.
        self.alone(row).outcomes(bound, order)
    }
}
