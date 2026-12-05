//! The types of a struct field that has no fields of its own, how the adapter
//! reads each of them, and `Nullable`. The adapter is the code of this crate
//! that builds the engine's columns over a slice of structs, and a batch is
//! one such slice.
// Temporary: only the tests build a `StructBatch`, which calls the readers,
// until code outside the tests runs rules over a slice of structs.
#![cfg_attr(not(test), expect(dead_code))]

use std::marker::PhantomData;
use std::mem::{align_of, offset_of, size_of};

use trapperkeeper_engine::column::{Booleans, Column, Marking, Number, Piece, Strided, Text};

/// The memory of a slice of records whose type the caller no longer names:
/// the address of the first record, the width of a record and the number of
/// records.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RecordMemory<'a> {
    first: *const u8,
    stride: usize,
    len: usize,
    // Ties the memory to the borrow of the slice, which the raw pointer alone
    // does not carry.
    borrow: PhantomData<&'a [u8]>,
}

impl<'a> RecordMemory<'a> {
    /// Returns the memory of `records`.
    pub(crate) fn of<S>(records: &'a [S]) -> Self {
        Self {
            first: records.as_ptr().cast(),
            stride: size_of::<S>(),
            len: records.len(),
            borrow: PhantomData,
        }
    }

    /// Returns the number of records.
    pub(crate) fn len(&self) -> usize {
        self.len
    }
}

/// Returns the values of the field at `offset` in each record, a record's
/// width apart.
///
/// # Safety
///
/// Each record holds a `T` at `offset`, aligned for `T`, and the width of a
/// record is a positive multiple of the alignment of `T`.
unsafe fn stride_field<T: Copy>(records: RecordMemory<'_>, offset: usize) -> Strided<'_, T> {
    // An empty slice has a dangling address, from which an in-bounds add of
    // `offset` would be undefined, and a run of zero rows reads nothing.
    let first = records.first.wrapping_byte_add(offset).cast::<T>();
    // SAFETY: the caller promises an aligned `T` at `offset` of each record
    // and a width that is a positive multiple of the alignment of `T`.
    unsafe { Strided::from_raw(first, records.stride, records.len) }
}

/// Returns the field at `offset` of the record at `row`.
///
/// # Safety
///
/// `row` is below the number of records, and each record holds a `T` at
/// `offset`, aligned for `T`.
unsafe fn field_at<'a, T: 'a>(records: RecordMemory<'a>, row: usize, offset: usize) -> &'a T {
    // SAFETY: the record at `row` lies inside the slice, the caller promises
    // an aligned `T` at `offset` of it, and the slice's borrow keeps it alive
    // for `'a`.
    unsafe {
        &*records
            .first
            .byte_add(row * records.stride + offset)
            .cast::<T>()
    }
}

/// Values of one number type written one after the other, in memory that is
/// aligned for every number type.
// A `u64` has the largest alignment of the number types, so a buffer of words
// is aligned for an `f16`, an `i32` and an `f64` alike.
pub(crate) struct Words {
    buffer: Vec<u64>,
    len: usize,
}

impl Words {
    /// Writes `len` values of `C`, the value at each index from `value_at`.
    fn write<C: Copy>(len: usize, mut value_at: impl FnMut(usize) -> C) -> Self {
        const { assert!(align_of::<C>() <= align_of::<u64>()) };
        let mut buffer = vec![0u64; (len * size_of::<C>()).div_ceil(size_of::<u64>())];
        let out = buffer.as_mut_ptr().cast::<C>();
        for i in 0..len {
            // SAFETY: the buffer has room for `len` values of `C` and is
            // aligned for `C`, and `i` stays below `len`.
            unsafe { out.add(i).write(value_at(i)) };
        }
        Self { buffer, len }
    }

    /// Returns the values, read as `C`.
    ///
    /// # Safety
    ///
    /// `write` wrote the values as `C`.
    unsafe fn values<C>(&self) -> &[C] {
        // SAFETY: `write` wrote `len` values of `C` from the start of the
        // buffer, which is aligned for `C`.
        unsafe { std::slice::from_raw_parts(self.buffer.as_ptr().cast::<C>(), self.len) }
    }
}

/// Builds the number column over words that hold one number type, with
/// `marking`.
type NumbersOverWords = for<'b> fn(&'b Words, Marking<'b>) -> Column<'b>;

/// Builds the number column over the words that `copy_option_numbers::<_, C>`
/// wrote.
fn numbers_over_words<'b, C: Number>(words: &'b Words, marking: Marking<'b>) -> Column<'b> {
    // SAFETY: only `copy_option_numbers::<_, C>` pairs words with this
    // function for `C`, and it wrote them as `C`.
    let values = unsafe { words.values::<C>() };
    // `copy_option_numbers` writes one mask byte per value, so the row counts
    // agree.
    Column::numbers(Strided::from_slice(values), marking).expect("one mask byte per value")
}

/// What a batch wrote for one field.
pub(crate) enum CopiedValues<'a> {
    // The function that wrote the numbers also chose the function that reads
    // them, so the words and the type they are read as cannot part.
    Numbers(Words, NumbersOverWords),
    // One byte per boolean, which is 0 or 1.
    Booleans(Words),
    Pieces(Vec<Piece<'a>>),
}

/// What a batch wrote for one field, and the byte mask of the `None` records
/// where the field is an `Option`.
pub(crate) struct Copied<'a> {
    values: CopiedValues<'a>,
    mask: Option<Vec<u8>>,
}

impl Copied<'_> {
    /// Returns the column over what the batch wrote.
    pub(crate) fn column(&self) -> Column<'_> {
        // A field that is no `Option` has no mask, and each of its rows has a
        // value.
        let marking = self.mask.as_deref().map_or(Marking::Never, |m| {
            Marking::ByteMask(Strided::from_slice(m))
        });
        // A writer of an `Option` writes one mask byte per value, and a plain
        // text has no mask, so each constructor below gets a marking that
        // fits its values.
        match &self.values {
            CopiedValues::Numbers(words, column) => column(words, marking),
            CopiedValues::Booleans(words) => {
                // SAFETY: `copy_option_booleans` wrote these words as `u8`.
                let values = unsafe { words.values::<u8>() };
                Column::booleans(Booleans::Bytes(Strided::from_slice(values)), marking)
                    .expect("one mask byte per value")
            }
            CopiedValues::Pieces(pieces) => {
                Column::text(Text::Pieces(Strided::from_slice(pieces)), marking)
                    .expect("one mask byte per piece")
            }
        }
    }
}

/// The size and the alignment of a field's type, which `debug_assert_fits` in
/// `layout.rs` holds the field's offset to.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Footprint {
    pub(crate) size: usize,
    pub(crate) align: usize,
}

impl Footprint {
    /// Returns the footprint of `T`.
    const fn of<T>() -> Self {
        Self {
            size: size_of::<T>(),
            align: align_of::<T>(),
        }
    }
}

/// Reads a number or boolean field in place, at the given offset of each
/// record. A caller promises an aligned field of the reader's type at that
/// offset of each record, and a record width that is a multiple of the
/// field's alignment.
pub(crate) type ReadInPlace = for<'a> unsafe fn(RecordMemory<'a>, usize) -> Column<'a>;

/// Writes a text field or an `Option` field at the given offset of each
/// record once per batch. A caller makes the promise that `ReadInPlace`
/// states.
pub(crate) type CopyField = for<'a> unsafe fn(RecordMemory<'a>, usize) -> Copied<'a>;

/// How the adapter reads a plain field: in place, or written once per batch.
#[derive(Debug, Clone, Copy)]
pub(crate) enum ReadPlain {
    InPlace(ReadInPlace),
    Copy(CopyField),
}

/// How the adapter reads one leaf type, plain or as an `Option`: its footprint
/// in each shape and the function that reads it in each. `LeafValue::LEAF` is
/// the only way to get one.
#[derive(Debug, Clone, Copy)]
pub struct Leaf {
    pub(crate) plain: Footprint,
    pub(crate) option: Footprint,
    // Each function is a generic reader of this module, compiled for the leaf
    // type, so no match over the types runs per batch.
    pub(crate) read_plain: ReadPlain,
    // Rust fixes no layout for `Option<T>`, so an `Option` is copied also
    // where `T` is a number that a plain field reads in place.
    pub(crate) copy_option: CopyField,
}

/// How the adapter reads a number or a boolean as a `Nullable`: the footprint
/// of `Nullable<T>` and its reader. `InPlaceValue::NULLABLE` is the only way
/// to get one.
#[derive(Debug, Clone, Copy)]
pub struct NullableLeaf {
    pub(crate) footprint: Footprint,
    pub(crate) read: ReadInPlace,
}

mod sealed {
    /// Seals `LeafValue`, so that only this crate lists the leaf types.
    pub trait Sealed {}
}

/// A type of a struct field that has no fields of its own: an int, a float,
/// `isize`, `usize`, `bool`, `String` or `&str`.
pub trait LeafValue: sealed::Sealed {
    const LEAF: Leaf;
}

/// A leaf type that the adapter reads in place: a number or a boolean. Only
/// these can be the value of a `Nullable`.
pub trait InPlaceValue: LeafValue + Copy + Default {
    const NULLABLE: NullableLeaf;
}

/// A number or a boolean that may be missing. A struct that holds its
/// optional values as `Nullable` costs no copy per batch, where `Option`
/// costs one.
// `repr(C)` fixes the layout of every `Nullable<T>`: the flag first and the
// value after it.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Nullable<T: InPlaceValue> {
    // A byte that is not zero means no value, as in the engine's byte mask, so
    // the adapter reads the flags in place as the column's marking.
    missing: u8,
    // A missing value holds `T::default()`, so every value is a valid `T` when
    // the engine reads it.
    value: T,
}

impl<T: InPlaceValue> Nullable<T> {
    /// Returns a present value.
    #[must_use]
    pub const fn some(value: T) -> Self {
        Self { missing: 0, value }
    }

    /// Returns a missing value.
    #[must_use]
    pub fn none() -> Self {
        Self {
            missing: 1,
            value: T::default(),
        }
    }

    /// Returns the value, or `None` when it is missing.
    #[must_use]
    pub fn get(self) -> Option<T> {
        (self.missing == 0).then_some(self.value)
    }
}

/// Reads a plain number field in place as a column of `C`, its engine number
/// type, which is `T` itself, or the int of `T`'s width for `isize` and
/// `usize`.
///
/// # Safety
///
/// As for `stride_field`, with a `T` at `offset`.
unsafe fn read_number<T, C: Number>(records: RecordMemory<'_>, offset: usize) -> Column<'_> {
    // `T` and `C` have one size and alignment, and every bit pattern of a `T`
    // is a valid `C`. That holds for a number read as itself and for `isize`
    // and `usize` read as the int of their width.
    const { assert!(size_of::<T>() == size_of::<C>() && align_of::<T>() == align_of::<C>()) };
    // SAFETY: the caller's promise for `T` holds for `C`, as the note above
    // says.
    let values = unsafe { stride_field::<C>(records, offset) };
    // The marking `Never` fits any number of rows, so the row counts cannot
    // differ.
    Column::numbers(values, Marking::Never).expect("`Never` fits any column")
}

/// Reads a plain `bool` field in place as a column of bytes.
///
/// # Safety
///
/// As for `stride_field`, with a `bool` at `offset`.
unsafe fn read_bool(records: RecordMemory<'_>, offset: usize) -> Column<'_> {
    // SAFETY: a `bool` is one byte that holds 0 or 1, which is a valid `u8`,
    // and the caller promises one at `offset` of each record.
    let values = unsafe { stride_field::<u8>(records, offset) };
    // The marking `Never` fits any number of rows, so the row counts cannot
    // differ.
    Column::booleans(Booleans::Bytes(values), Marking::Never).expect("`Never` fits any column")
}

/// Reads a `Nullable<T>` number field in place as a column of `C`, as
/// `read_number` reads a plain one, with its flags as the byte mask.
///
/// # Safety
///
/// As for `stride_field`, with a `Nullable<T>` at `offset`.
unsafe fn read_nullable_number<T: InPlaceValue, C: Number>(
    records: RecordMemory<'_>,
    offset: usize,
) -> Column<'_> {
    // `T` and `C` have one size and alignment, and every bit pattern of a `T`
    // is a valid `C`, as at `read_number`.
    const { assert!(size_of::<T>() == size_of::<C>() && align_of::<T>() == align_of::<C>()) };
    // SAFETY: an aligned `Nullable<T>` holds an aligned `T` at the offset of
    // `value`, and the caller's promise for `T` holds for `C`.
    let values = unsafe { stride_field::<C>(records, offset + offset_of!(Nullable<T>, value)) };
    // SAFETY: a `Nullable<T>` holds its flag, a `u8`, at the offset of
    // `missing`.
    let flags = unsafe { stride_field::<u8>(records, offset + offset_of!(Nullable<T>, missing)) };
    // The values and the flags cover the same records, so no row count can
    // differ.
    Column::numbers(values, Marking::ByteMask(flags)).expect("one flag per value")
}

/// Reads a `Nullable<bool>` field in place as a column of bytes, with its
/// flags as the byte mask.
///
/// # Safety
///
/// As for `stride_field`, with a `Nullable<bool>` at `offset`.
unsafe fn read_nullable_bool(records: RecordMemory<'_>, offset: usize) -> Column<'_> {
    // SAFETY: a `Nullable<bool>` holds a `bool` at the offset of `value`, and
    // a `bool` is a valid `u8`.
    let values = unsafe { stride_field::<u8>(records, offset + offset_of!(Nullable<bool>, value)) };
    // SAFETY: a `Nullable<bool>` holds its flag, a `u8`, at the offset of
    // `missing`.
    let flags =
        unsafe { stride_field::<u8>(records, offset + offset_of!(Nullable<bool>, missing)) };
    // The values and the flags cover the same records, so no row count can
    // differ.
    Column::booleans(Booleans::Bytes(values), Marking::ByteMask(flags)).expect("one flag per value")
}

/// Writes a piece per record for a `String` or `&str` field and leaves each
/// text's bytes where they are. A piece is the engine's pair of the address
/// and the length of one text.
///
/// `T` is `String` or `&'static str`. The `'static` bound leaves the lifetime
/// of the records free, so the function fits `CopyField`.
///
/// # Safety
///
/// Each record holds a `T` at `offset`, aligned for `T`.
unsafe fn write_pieces<T: AsRef<str> + 'static>(
    records: RecordMemory<'_>,
    offset: usize,
) -> Copied<'_> {
    let pieces = (0..records.len())
        .map(|row| {
            // SAFETY: `row` is below the number of records, and the caller
            // promises a `T` at `offset`.
            let text = unsafe { field_at::<T>(records, row, offset) };
            Piece::new(text.as_ref())
        })
        .collect();
    Copied {
        values: CopiedValues::Pieces(pieces),
        mask: None,
    }
}

/// Writes a piece per record for an `Option<String>` or `Option<&str>` field,
/// with a byte mask that marks each `None`.
///
/// # Safety
///
/// Each record holds an `Option<T>` at `offset`, aligned for `Option<T>`.
unsafe fn write_option_pieces<T: AsRef<str> + 'static>(
    records: RecordMemory<'_>,
    offset: usize,
) -> Copied<'_> {
    let mut mask = Vec::with_capacity(records.len());
    let pieces = (0..records.len())
        .map(|row| {
            // SAFETY: `row` is below the number of records, and the caller
            // promises an `Option<T>` at `offset`.
            let text = unsafe { field_at::<Option<T>>(records, row, offset) };
            mask.push(u8::from(text.is_none()));
            // The mask marks a `None` record as no value, and the empty text
            // only fills its row.
            Piece::new(text.as_ref().map_or("", |t| t.as_ref()))
        })
        .collect();
    Copied {
        values: CopiedValues::Pieces(pieces),
        mask: Some(mask),
    }
}

/// Copies the values of an `Option<T>` field into words as `C`, with a byte
/// mask that marks each `None`.
///
/// # Safety
///
/// Each record holds an `Option<T>` at `offset`, aligned for `Option<T>`.
/// `C` has the size of `T`, and every bit pattern of a `T` is a valid `C`.
unsafe fn copy_options<T: InPlaceValue, C: Copy>(
    records: RecordMemory<'_>,
    offset: usize,
) -> (Words, Vec<u8>) {
    // `Words::write` checks the alignment of `C`.
    const { assert!(size_of::<T>() == size_of::<C>()) };
    let mut mask = vec![0; records.len()];
    let words = Words::write(records.len(), |row| {
        // The adapter reads the field as an `Option<T>`, so it relies on no
        // layout of `Option` that Rust does not promise.
        // SAFETY: `row` is below the number of records, and the caller
        // promises an `Option<T>` at `offset`.
        let value = unsafe { *field_at::<Option<T>>(records, row, offset) };
        mask[row] = u8::from(value.is_none());
        // A `None` record gets a zero that the mask hides, so the column has a
        // value in every row.
        let value = value.unwrap_or_default();
        // SAFETY: the caller promises that every bit pattern of a `T` is a
        // valid `C` of the same size. A number stays itself, `isize` and
        // `usize` become the int of their width, and `bool` becomes 0 or 1.
        unsafe { std::mem::transmute_copy::<T, C>(&value) }
    });
    (words, mask)
}

/// Copies an `Option<T>` number field into words as `C`, its engine number
/// type, once per batch.
///
/// # Safety
///
/// Each record holds an `Option<T>` at `offset`, aligned for `Option<T>`.
/// `C` is the engine number type of `T`.
unsafe fn copy_option_numbers<T: InPlaceValue, C: Number>(
    records: RecordMemory<'_>,
    offset: usize,
) -> Copied<'_> {
    // SAFETY: the caller promises the field, and the engine number type of
    // `T` has its size and takes every bit pattern of it.
    let (words, mask) = unsafe { copy_options::<T, C>(records, offset) };
    Copied {
        values: CopiedValues::Numbers(words, numbers_over_words::<C>),
        mask: Some(mask),
    }
}

/// Copies an `Option<bool>` field into words as bytes once per batch.
///
/// # Safety
///
/// Each record holds an `Option<bool>` at `offset`, aligned for
/// `Option<bool>`.
unsafe fn copy_option_booleans(records: RecordMemory<'_>, offset: usize) -> Copied<'_> {
    // SAFETY: the caller promises the field, and a `bool` is a valid `u8`.
    let (words, mask) = unsafe { copy_options::<bool, u8>(records, offset) };
    Copied {
        values: CopiedValues::Booleans(words),
        mask: Some(mask),
    }
}

// Writes the impls of `LeafValue` and `InPlaceValue` for the number type `$t`,
// which the engine reads as its number type `$c`.
macro_rules! in_place_number {
    ($t:ty, $c:ty) => {
        impl sealed::Sealed for $t {}

        impl LeafValue for $t {
            const LEAF: Leaf = Leaf {
                plain: Footprint::of::<$t>(),
                option: Footprint::of::<Option<$t>>(),
                read_plain: ReadPlain::InPlace(read_number::<$t, $c>),
                copy_option: copy_option_numbers::<$t, $c>,
            };
        }

        impl InPlaceValue for $t {
            const NULLABLE: NullableLeaf = NullableLeaf {
                footprint: Footprint::of::<Nullable<$t>>(),
                read: read_nullable_number::<$t, $c>,
            };
        }
    };
}

// Writes the impls for each number type in the list that `number_types!`
// hands over, so a number type added to the engine reaches this crate. The
// engine reads each of these types as itself. The pattern takes the whole form
// of the list, and the body uses only the types.
macro_rules! engine_numbers {
    (
        ($d:tt)
        ints { $($it:ty => $iv:ident, $signed:expr;)* }
        floats { $($ft:ty => $fv:ident;)* }
    ) => {
        $(in_place_number!($it, $it);)*
        $(in_place_number!($ft, $ft);)*
    };
}

trapperkeeper_engine::number_types!(engine_numbers);

// `isize` and `usize` read as the int of the same width. A target whose
// pointers have another width gets no impl, so a field of either type does not
// compile there.
#[cfg(target_pointer_width = "64")]
in_place_number!(isize, i64);
#[cfg(target_pointer_width = "64")]
in_place_number!(usize, u64);
#[cfg(target_pointer_width = "32")]
in_place_number!(isize, i32);
#[cfg(target_pointer_width = "32")]
in_place_number!(usize, u32);

// A `bool` reads as a byte, which the engine reads as "not zero is true".
impl sealed::Sealed for bool {}

impl LeafValue for bool {
    const LEAF: Leaf = Leaf {
        plain: Footprint::of::<bool>(),
        option: Footprint::of::<Option<bool>>(),
        read_plain: ReadPlain::InPlace(read_bool),
        copy_option: copy_option_booleans,
    };
}

impl InPlaceValue for bool {
    const NULLABLE: NullableLeaf = NullableLeaf {
        footprint: Footprint::of::<Nullable<bool>>(),
        read: read_nullable_bool,
    };
}

// Rust fixes no layout for `String` or `&str`, so the adapter writes a piece
// for each text once per batch. A text type has no `InPlaceValue`, so it
// cannot be the value of a `Nullable`.
impl sealed::Sealed for String {}

impl LeafValue for String {
    const LEAF: Leaf = Leaf {
        plain: Footprint::of::<String>(),
        option: Footprint::of::<Option<String>>(),
        read_plain: ReadPlain::Copy(write_pieces::<String>),
        copy_option: write_option_pieces::<String>,
    };
}

impl sealed::Sealed for &str {}

impl LeafValue for &str {
    // The writers read the field as a `&'static str`, which has the layout of
    // a `&str` of any lifetime. The pieces they write borrow the slice of
    // records, which the text outlives.
    const LEAF: Leaf = Leaf {
        plain: Footprint::of::<&str>(),
        option: Footprint::of::<Option<&str>>(),
        read_plain: ReadPlain::Copy(write_pieces::<&'static str>),
        copy_option: write_option_pieces::<&'static str>,
    };
}
