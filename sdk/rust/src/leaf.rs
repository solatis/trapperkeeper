//! The types of a struct field that has no fields of its own, how the adapter
//! reads each of them, and `Nullable`, which holds a number, a boolean or a
//! struct that may be missing. The module also holds the list types and the
//! copy of their elements. The adapter is the code of this crate that
//! builds the engine's columns over a slice of structs, and a batch is one
//! such slice.

use std::marker::PhantomData;
use std::mem::{align_of, offset_of, size_of};

use trapperkeeper_engine::column::{
    AnyOffsets, Booleans, Column, List, Marking, Number, Offsets, Piece, Strided, Text,
};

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

    /// Returns the address of the record at `row`, which the caller reads only
    /// where `row` is below the number of records.
    pub(crate) fn record_at(&self, row: usize) -> *const u8 {
        self.first.wrapping_byte_add(row * self.stride)
    }
}

/// The address per record of the struct that holds a field under an `Option`
/// struct, or `None` where a `Nullable` or `Option` struct between the record
/// and that struct is missing.
pub(crate) struct GatheredBases<'a> {
    bases: Vec<Option<*const u8>>,
    // Ties the addresses to the borrow of the slice, as in `RecordMemory`.
    borrow: PhantomData<&'a [u8]>,
}

impl GatheredBases<'_> {
    /// Returns the gathered addresses `bases`, one per record.
    ///
    /// # Safety
    ///
    /// Each address points into a record of a slice that the borrow `'a`
    /// keeps alive.
    pub(crate) unsafe fn new(bases: Vec<Option<*const u8>>) -> Self {
        Self {
            bases,
            borrow: PhantomData,
        }
    }
}

/// The rows that a copier reads: the records of a slice, or the gathered
/// address per record of a struct under an `Option` struct.
#[derive(Clone, Copy)]
pub(crate) enum Rows<'r, 'a> {
    Records(RecordMemory<'a>),
    Gathered(&'r GatheredBases<'a>),
}

impl<'a> Rows<'_, 'a> {
    /// Returns the number of rows.
    fn len(&self) -> usize {
        match self {
            Self::Records(records) => records.len(),
            Self::Gathered(gathered) => gathered.bases.len(),
        }
    }

    /// Returns whether a row can be missing. Only a gathered row can be, and a
    /// column of gathered rows needs a mask.
    fn can_miss(&self) -> bool {
        matches!(self, Self::Gathered(_))
    }

    /// Returns the field at `offset` of the row at `row`, or `None` where the
    /// row is missing.
    ///
    /// # Safety
    ///
    /// `row` is below the number of rows, and each present row holds a `T` at
    /// `offset`, aligned for `T`.
    unsafe fn field<T: 'a>(&self, row: usize, offset: usize) -> Option<&'a T> {
        match self {
            Self::Records(records) => {
                let record = records.record_at(row);
                // SAFETY: the record at `row` lies inside the slice, the
                // caller promises an aligned `T` at `offset` of it, and the
                // slice's borrow keeps it alive for `'a`.
                Some(unsafe { &*record.byte_add(offset).cast::<T>() })
            }
            Self::Gathered(gathered) => gathered.bases[row].map(|base| {
                // SAFETY: a gathered address points into a record of the
                // slice, whose borrow keeps it alive for `'a`, and the caller
                // promises an aligned `T` at `offset` of it.
                unsafe { &*base.byte_add(offset).cast::<T>() }
            }),
        }
    }
}

/// Finds the `S` inside the `Option<S>` at `at`, or `None` for a `None`.
///
/// # Safety
///
/// `at` is the address of a valid, aligned `Option<S>` that lives for as long
/// as the caller reads the returned address.
pub(crate) unsafe fn option_payload<S>(at: *const u8) -> Option<*const u8> {
    // Rust fixes no offset of the `S` inside an `Option<S>`, so the address
    // comes from the `Some` of each record.
    // SAFETY: the caller promises a valid, aligned `Option<S>` at `at`.
    let option = unsafe { &*at.cast::<Option<S>>() };
    option.as_ref().map(|s| std::ptr::from_ref(s).cast::<u8>())
}

/// Finds the struct inside an `Option` struct of one record. Each `Option<S>`
/// field holds `option_payload::<S>` for its own `S`.
pub(crate) type FindPayload = unsafe fn(*const u8) -> Option<*const u8>;

/// Returns the values of the field at `offset` in each record, a record's
/// width apart.
///
/// # Safety
///
/// Each record holds a `T` at `offset`, aligned for `T`, and the width of a
/// record is a positive multiple of the alignment of `T`.
pub(crate) unsafe fn stride_field<T: Copy>(
    records: RecordMemory<'_>,
    offset: usize,
) -> Strided<'_, T> {
    // An empty slice has a dangling address, from which an in-bounds add of
    // `offset` would be undefined, and a run of zero rows reads nothing.
    let first = records.first.wrapping_byte_add(offset).cast::<T>();
    // SAFETY: the caller promises an aligned `T` at `offset` of each record
    // and a width that is a positive multiple of the alignment of `T`.
    unsafe { Strided::from_raw(first, records.stride, records.len) }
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
    /// Writes the first `len` of `values` as `C`.
    ///
    /// # Panics
    ///
    /// Panics when `len` values of `C` take more than `isize::MAX` bytes, the
    /// most that one allocation holds.
    fn write<C: Copy>(len: usize, values: impl Iterator<Item = C>) -> Self {
        const { assert!(align_of::<C>() <= align_of::<u64>()) };
        // The number of list elements in a batch is not bounded by memory, and
        // a wrapped size would allocate too few words for the writes below.
        let bytes = len
            .checked_mul(size_of::<C>())
            .expect("the values of a batch take at most `usize::MAX` bytes");
        // `vec!` panics on a size past `isize::MAX`.
        let mut buffer = vec![0u64; bytes.div_ceil(size_of::<u64>())];
        let out = buffer.as_mut_ptr().cast::<C>();
        let mut written = 0;
        // The loop writes at most `len` values, so a longer `values` cannot
        // write past the buffer.
        for (i, value) in values.take(len).enumerate() {
            // SAFETY: the buffer has room for `len` values of `C` and is
            // aligned for `C`, and `take` keeps `i` below `len`.
            unsafe { out.add(i).write(value) };
            written += 1;
        }
        // A shorter `values` is a bug of the caller. In a release build the
        // rest stay zero words, which are valid values of every number type.
        debug_assert_eq!(written, len, "the values hold `len` values");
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

/// Builds the number column over the words that `write_numbers::<_, _, C>`
/// wrote.
fn numbers_over_words<'b, C: Number>(words: &'b Words, marking: Marking<'b>) -> Column<'b> {
    // SAFETY: only `write_numbers::<_, _, C>` pairs words with this function
    // for `C`, and it wrote them as `C`.
    let values = unsafe { words.values::<C>() };
    // `write_words` writes one mask byte per value where it writes a mask, so
    // the row counts agree.
    Column::numbers(Strided::from_slice(values), marking).expect("one mask byte per value")
}

/// What a batch wrote for one field or for the elements of one list field.
pub(crate) enum CopiedValues<'a> {
    Numbers(Words, NumbersOverWords),
    // One byte per boolean, which is 0 or 1.
    Booleans(Words),
    Pieces(Vec<Piece<'a>>),
}

/// Returns an empty byte mask with room for `len` values where the values
/// can be missing, and no mask where they cannot.
fn empty_mask(can_miss: bool, len: usize) -> Option<Vec<u8>> {
    can_miss.then(|| Vec::with_capacity(len))
}

/// Pushes the mask byte of one value where the values have a mask: 1 for a
/// missing value and 0 for a present one, as in the engine's byte mask.
fn push_missing(mask: &mut Option<Vec<u8>>, missing: bool) {
    if let Some(m) = mask {
        m.push(u8::from(missing));
    }
}

/// Sets each byte of `mask` that `missing` marks missing, so that `mask` marks
/// a row missing where either mask does. Both masks hold one byte for each of
/// the same rows.
pub(crate) fn mark_missing(mask: &mut [u8], missing: impl Iterator<Item = u8>) {
    for (m, x) in mask.iter_mut().zip(missing) {
        // A byte that is not zero means missing in each mask, so their OR is
        // missing where any mask is.
        *m |= x;
    }
}

/// Returns the byte mask that marks a row missing where `mask` or `missing`
/// marks it, two masks of one byte per value of a copy, either of which may
/// be absent. `read_field` builds `missing` over the records that the copy
/// reads, so both masks cover the same rows.
fn merge_masks(mask: Option<Vec<u8>>, missing: Option<Vec<u8>>) -> Option<Vec<u8>> {
    match (mask, missing) {
        (Some(mut mask), Some(missing)) => {
            mark_missing(&mut mask, missing.into_iter());
            Some(mask)
        }
        (mask, None) => mask,
        (None, missing) => missing,
    }
}

/// Returns the marking of a column whose values a batch wrote with `mask`.
/// Values without a mask cannot be missing, so each of their rows has a
/// value.
fn marking_of(mask: Option<&[u8]>) -> Marking<'_> {
    mask.map_or(Marking::Never, |m| {
        Marking::ByteMask(Strided::from_slice(m))
    })
}

/// What a batch wrote for one field or for the elements of one list field,
/// and the byte mask of the missing values where they can be missing.
pub(crate) struct Copied<'a> {
    values: CopiedValues<'a>,
    mask: Option<Vec<u8>>,
}

impl Copied<'_> {
    /// Returns the copy with each row also marked missing where `missing`,
    /// one byte per row, holds a byte that is not zero.
    pub(crate) fn with_missing(self, missing: Option<Vec<u8>>) -> Self {
        Self {
            mask: merge_masks(self.mask, missing),
            ..self
        }
    }

    /// Returns the column over what the batch wrote.
    pub(crate) fn column(&self) -> Column<'_> {
        let marking = marking_of(self.mask.as_deref());
        // Each writer writes one mask byte per value where it writes a mask,
        // so each constructor below gets a marking that fits its values.
        match &self.values {
            CopiedValues::Numbers(words, column) => column(words, marking),
            CopiedValues::Booleans(words) => {
                // SAFETY: `write_booleans` wrote these words as `u8`.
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

/// What a batch wrote for one list field: the elements of all its lists end
/// to end, one offset per record and one more, and the byte mask of the
/// records that hold no list.
pub(crate) struct CopiedList<'a> {
    all_elements: Copied<'a>,
    // Record `i` holds the elements from `offsets[i]` to `offsets[i + 1]`.
    offsets: Vec<u64>,
    mask: Option<Vec<u8>>,
}

impl CopiedList<'_> {
    /// Returns the copy with each record's list also marked missing where
    /// `missing`, one byte per record, holds a byte that is not zero.
    pub(crate) fn with_missing(self, missing: Option<Vec<u8>>) -> Self {
        Self {
            mask: merge_masks(self.mask, missing),
            ..self
        }
    }

    /// Returns the column of the elements of all lists, which `column`
    /// borrows.
    pub(crate) fn all_elements(&self) -> Column<'_> {
        self.all_elements.column()
    }

    /// Returns the list column over `elements`, the column that
    /// `all_elements()` returned for this list.
    ///
    /// # Panics
    ///
    /// Panics when `elements` holds another number of rows than this list's
    /// elements.
    pub(crate) fn column<'b>(&'b self, elements: &'b Column<'b>) -> Column<'b> {
        // With more rows each record would read elements of another list, and
        // with fewer rows the engine would slice past the column's end. The
        // check costs one comparison per batch.
        assert_eq!(
            self.offsets.last().copied(),
            u64::try_from(elements.rows()).ok(),
            "the element column holds the elements of this list"
        );
        // SAFETY: the offsets start at 0 and never decrease, and the assert
        // above holds the last to the element count. Any rows of a column are
        // valid elements.
        let offsets = unsafe { Offsets::new(&self.offsets, elements) };
        // A list field that is no `Option` has no mask, and each of its rows
        // has a list.
        let marking = marking_of(self.mask.as_deref());
        Column::list(List::Offsets(AnyOffsets::U64(offsets)), marking)
            .expect("one mask byte per record")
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
    pub(crate) const fn of<T>() -> Self {
        Self {
            size: size_of::<T>(),
            align: align_of::<T>(),
        }
    }
}

/// Reads a number or boolean field in place, at the given offset of each
/// record, with the given marking. A caller promises an aligned field of the
/// reader's type at that offset of each record, a record width that is a
/// multiple of the field's alignment, and a marking that covers the records.
pub(crate) type ReadInPlace = for<'a> unsafe fn(RecordMemory<'a>, usize, Marking<'a>) -> Column<'a>;

/// Writes a field at the given offset of each row once per batch: a text, an
/// `Option`, or any leaf under an `Option` struct. A caller promises an aligned
/// field of the copier's type at that offset of each present row.
pub(crate) type CopyField = for<'r, 'a> unsafe fn(Rows<'r, 'a>, usize) -> Copied<'a>;

/// Copies a list field once per batch, at the given offset of each row. A
/// caller promises an aligned field of the list type that the function
/// copies, such as `Option<Vec<u32>>`, at that offset of each present row.
pub(crate) type CopyList = for<'r, 'a> unsafe fn(Rows<'r, 'a>, usize) -> CopiedList<'a>;

/// How the adapter reads one leaf type, plain or as an `Option`: its footprint
/// in each shape, its reader in place where it has one, and its copiers.
/// `LeafValue::LEAF` is the only way to get one.
#[derive(Debug, Clone, Copy)]
pub struct Leaf {
    pub(crate) plain: Footprint,
    pub(crate) option: Footprint,
    // Each function is a generic reader of this module, compiled for the leaf
    // type, so no match over the types runs per batch. A number or a boolean
    // is read in place, and a text has no reader in place, because Rust fixes
    // no layout for it.
    pub(crate) in_place: Option<ReadInPlace>,
    // A field under an `Option` struct is copied, so every leaf type has a
    // copier of its plain form. A text is read only through it.
    pub(crate) copy_plain: CopyField,
    // Rust fixes no layout for `Option<T>`, so an `Option` is copied also
    // where `T` is a number that a plain field reads in place.
    pub(crate) copy_option: CopyField,
}

/// How the adapter reads a number or a boolean as a `Nullable`: the layout of
/// `Nullable<T>` and the `Leaf` of `T`, whose reader in place reads the value
/// with the flags as its marking. `InPlaceValue::NULLABLE` is the only way to
/// get one.
#[derive(Debug, Clone, Copy)]
pub struct NullableLeaf {
    pub(crate) layout: NullableLayout,
    pub(crate) leaf: Leaf,
}

/// The layout of one `Nullable<T>`: its footprint and the offsets of its flag
/// and of its value inside it. `NullableLeaf` and the `NullableNested` of
/// `fields.rs` both hold one.
#[derive(Debug, Clone, Copy)]
pub(crate) struct NullableLayout {
    pub(crate) footprint: Footprint,
    pub(crate) flag_offset: usize,
    pub(crate) value_offset: usize,
}

impl NullableLayout {
    /// Returns the layout of `Nullable<T>`.
    pub(crate) const fn of<T>() -> Self {
        Self {
            footprint: Footprint::of::<Nullable<T>>(),
            flag_offset: offset_of!(Nullable<T>, missing),
            value_offset: offset_of!(Nullable<T>, value),
        }
    }
}

/// How the adapter reads one list type, plain such as `Vec<T>` or as an
/// `Option` of the list such as `Option<Vec<T>>`: its footprint in each shape
/// and the function that copies it in each.
/// `ListValue::LIST` is the only way to get one.
#[derive(Debug, Clone, Copy)]
pub struct LeafList {
    pub(crate) plain: Footprint,
    pub(crate) option: Footprint,
    pub(crate) copy: CopyList,
    pub(crate) copy_option: CopyList,
}

mod sealed {
    /// Seals `LeafValue` and `ListValue`, so that only this crate lists the
    /// leaf types and the list types.
    pub trait Sealed {}
}

/// A type of a struct field that has no fields of its own: an int, a float,
/// `isize`, `usize`, `bool`, `String` or `&str`.
pub trait LeafValue: sealed::Sealed {
    const LEAF: Leaf;
}

/// A leaf type that the adapter reads in place: a number or a boolean. Only
/// these can be a `Nullable` leaf field.
pub trait InPlaceValue: LeafValue + Copy + Default {
    const NULLABLE: NullableLeaf;
}

/// A type that a list field can hold: `Vec<T>`, `&[T]`, `Vec<Option<T>>` or
/// `&[Option<T>]`, for a leaf type `T`.
pub trait ListValue: sealed::Sealed {
    const LIST: LeafList;
}

/// A value that may be missing: a number, a boolean or a struct. A struct that
/// holds its optional values as `Nullable` costs no copy per batch for the
/// numbers and booleans in it, where `Option` costs one.
// `repr(C)` fixes the layout of every `Nullable<T>`: the flag first and the
// value after it.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct Nullable<T> {
    // A byte that is not zero means no value, as in the engine's byte mask, so
    // the adapter reads the flags in place as the column's marking.
    missing: u8,
    // A missing value still holds a valid `T`, because the adapter reads every
    // value and every field under a missing struct where it lies.
    value: T,
}

impl<T> Nullable<T> {
    /// Returns a present value.
    #[must_use]
    pub const fn some(value: T) -> Self {
        Self { missing: 0, value }
    }

    /// Returns a missing value that holds `filler`, for a `T` without
    /// `Default`. The crate never reads `filler` as a value.
    #[must_use]
    pub const fn none_with(filler: T) -> Self {
        Self {
            missing: 1,
            value: filler,
        }
    }

    /// Returns the value, or `None` when it is missing.
    #[must_use]
    pub fn get(self) -> Option<T> {
        (self.missing == 0).then_some(self.value)
    }

    /// Returns a reference to the value, or `None` when it is missing.
    #[must_use]
    pub fn as_ref(&self) -> Option<&T> {
        (self.missing == 0).then_some(&self.value)
    }
}

impl<T: Default> Nullable<T> {
    /// Returns a missing value.
    #[must_use]
    pub fn none() -> Self {
        Self::none_with(T::default())
    }
}

// Two missing values are equal whatever their fillers hold, so a value built
// with `none_with` equals one built with `none`.
impl<T: PartialEq> PartialEq for Nullable<T> {
    fn eq(&self, other: &Self) -> bool {
        self.as_ref() == other.as_ref()
    }
}

/// Reads a number field in place as a column of `C`, its engine number type,
/// with `marking`. `C` is `T` itself, or the int of `T`'s width for `isize`
/// and `usize`. The value of a `Nullable<T>` is a plain `T` at its own offset,
/// so this function also reads it, with the flags as the marking.
///
/// # Safety
///
/// As for `stride_field`, with a `T` at `offset`, and `marking` covers the
/// records of the slice. `C` is the engine number type of `T`.
unsafe fn read_number<'a, T, C: Number>(
    records: RecordMemory<'a>,
    offset: usize,
    marking: Marking<'a>,
) -> Column<'a> {
    // `T` and `C` have one size and alignment. The caller's `C` is the engine
    // number type of `T`, so every bit pattern of a `T` is a valid `C`: a
    // number is read as itself, and `isize` and `usize` as the int of their
    // width.
    const { assert!(size_of::<T>() == size_of::<C>() && align_of::<T>() == align_of::<C>()) };
    // SAFETY: the caller's promise for `T` holds for `C`, as the note above
    // says.
    let values = unsafe { stride_field::<C>(records, offset) };
    // The caller's marking covers the records of the slice, as the values do.
    Column::numbers(values, marking).expect("the marking covers the records")
}

/// Reads a `bool` field in place as a column of bytes, with `marking`, as
/// `read_number` reads a number.
///
/// # Safety
///
/// As for `stride_field`, with a `bool` at `offset`, and `marking` covers the
/// records of the slice.
unsafe fn read_bool<'a>(
    records: RecordMemory<'a>,
    offset: usize,
    marking: Marking<'a>,
) -> Column<'a> {
    // SAFETY: a `bool` is one byte that holds 0 or 1, which is a valid `u8`,
    // and the caller promises one at `offset` of each record.
    let values = unsafe { stride_field::<u8>(records, offset) };
    // The caller's marking covers the records of the slice, as the values do.
    Column::booleans(Booleans::Bytes(values), marking).expect("the marking covers the records")
}

/// A field or list element type that may hold no leaf value: a leaf `T`,
/// which always holds one, or `Option<T>`.
trait MaybeLeaf {
    type Leaf;
    /// Whether some value of the type holds no leaf, so that its column needs
    /// a mask.
    const CAN_MISS: bool;
    /// Returns the leaf value, or `None` where the value holds none.
    fn leaf(&self) -> Option<&Self::Leaf>;
}

impl<T: LeafValue> MaybeLeaf for T {
    type Leaf = T;
    const CAN_MISS: bool = false;

    fn leaf(&self) -> Option<&T> {
        Some(self)
    }
}

impl<T: LeafValue> MaybeLeaf for Option<T> {
    type Leaf = T;
    const CAN_MISS: bool = true;

    fn leaf(&self) -> Option<&T> {
        self.as_ref()
    }
}

/// Writes the first `len` values of the in-place type `T` into words as `C`,
/// and a byte mask that marks each missing value where `E` can miss or
/// `rows_can_miss` holds. A row of `values` is `None` where the row itself is
/// missing. Returns the words and the mask, which the caller wraps as numbers
/// or booleans.
///
/// # Safety
///
/// Every bit pattern of a `T` is a valid `C`. The function itself checks that
/// `C` has the size of `T`.
unsafe fn write_words<'a, E, T, C>(
    len: usize,
    rows_can_miss: bool,
    values: impl Iterator<Item = Option<&'a E>>,
) -> (Words, Option<Vec<u8>>)
where
    E: MaybeLeaf<Leaf = T> + 'a,
    T: InPlaceValue,
    C: Copy,
{
    // `Words::write` checks the alignment of `C`.
    const { assert!(size_of::<T>() == size_of::<C>()) };
    let mut mask = empty_mask(E::CAN_MISS || rows_can_miss, len);
    // The closure pushes a mask byte for each value that `Words::write` takes,
    // so the mask and the words advance together.
    let words = Words::write(
        len,
        values.map(|v| {
            let leaf = v.and_then(MaybeLeaf::leaf);
            push_missing(&mut mask, leaf.is_none());
            // A missing value or row gets a zero that the mask hides, so the
            // column has a value in every row.
            let value = leaf.copied().unwrap_or_default();
            // SAFETY: the caller promises that every bit pattern of a `T` is
            // a valid `C` of the same size. A number stays itself, `isize`
            // and `usize` become the int of their width, and `bool` becomes 0
            // or 1.
            unsafe { std::mem::transmute_copy::<T, C>(&value) }
        }),
    );
    (words, mask)
}

/// Writes the first `len` numbers of type `T` as its engine number type `C`,
/// with a byte mask where `E` or a row can miss, as `write_words` does. The
/// engine number type of `T` is the type that the engine reads it as: `T`
/// itself, or the int of its width for `isize` and `usize`.
///
/// # Safety
///
/// `C` is the engine number type of `T`.
unsafe fn write_numbers<'a, E, T, C>(
    len: usize,
    rows_can_miss: bool,
    values: impl Iterator<Item = Option<&'a E>>,
) -> Copied<'a>
where
    E: MaybeLeaf<Leaf = T> + 'a,
    T: InPlaceValue,
    C: Number,
{
    // SAFETY: the engine number type of `T` has its size and takes every bit
    // pattern of it, as the caller promises.
    let (words, mask) = unsafe { write_words::<E, T, C>(len, rows_can_miss, values) };
    Copied {
        // The words and the reader `numbers_over_words::<C>` are paired here,
        // where the words were written as `C`, so the two cannot part.
        values: CopiedValues::Numbers(words, numbers_over_words::<C>),
        mask,
    }
}

/// Writes the first `len` booleans as bytes, with a byte mask where `E` or a
/// row can miss, as `write_words` does.
fn write_booleans<'a, E: MaybeLeaf<Leaf = bool> + 'a>(
    len: usize,
    rows_can_miss: bool,
    values: impl Iterator<Item = Option<&'a E>>,
) -> Copied<'a> {
    // SAFETY: a `bool` is one byte that holds 0 or 1, which is a valid `u8`.
    let (words, mask) = unsafe { write_words::<E, bool, u8>(len, rows_can_miss, values) };
    Copied {
        // The words become a boolean column of one byte per value, because
        // an int column of `u8` would bind as a number.
        values: CopiedValues::Booleans(words),
        mask,
    }
}

/// Writes a piece for each of the `len` texts of `values` and leaves each
/// text's bytes where they are, with a byte mask where `E` or a row can miss,
/// as `write_words` does. A piece is the engine's pair of the address and the
/// length of one text.
fn write_texts<'a, E>(
    len: usize,
    rows_can_miss: bool,
    values: impl Iterator<Item = Option<&'a E>>,
) -> Copied<'a>
where
    E: MaybeLeaf + 'a,
    E::Leaf: AsRef<str>,
{
    let mut mask = empty_mask(E::CAN_MISS || rows_can_miss, len);
    let mut pieces = Vec::with_capacity(len);
    pieces.extend(values.map(|v| {
        let text = v.and_then(MaybeLeaf::leaf);
        push_missing(&mut mask, text.is_none());
        // The mask marks a missing text or row as no value, and the empty
        // text only fills its row.
        Piece::new(text.map_or("", AsRef::as_ref))
    }));
    Copied {
        values: CopiedValues::Pieces(pieces),
        mask,
    }
}

/// How one leaf type writes a sequence of its values into the buffers of a
/// batch: numbers as their engine type, booleans as bytes, texts as pieces.
trait CopyLeaves: LeafValue + Sized {
    /// Writes `values`, which holds `len` rows, with a byte mask where `E` or
    /// a row can miss. A row is `None` where the row itself is missing.
    fn copy_leaves<'a, E: MaybeLeaf<Leaf = Self> + 'a>(
        len: usize,
        rows_can_miss: bool,
        values: impl Iterator<Item = Option<&'a E>>,
    ) -> Copied<'a>;
}

/// Copies the field of type `E` at `offset` of each row into buffers that the
/// batch owns, through the writer of its leaf type. A missing row is a missing
/// value.
///
/// `CopyField` is the type of a copier that takes rows of any lifetime, so
/// `E` cannot name the lifetime of the rows and is `'static`. A `&str` field is
/// copied as `&'static str`, as the impl of `LeafValue for &str` says.
///
/// # Safety
///
/// Each present row holds an `E` at `offset`, aligned for `E`.
unsafe fn copy_field<'a, E>(rows: Rows<'_, 'a>, offset: usize) -> Copied<'a>
where
    E: MaybeLeaf + 'static,
    E::Leaf: CopyLeaves,
{
    let fields = (0..rows.len()).map(|row| {
        // SAFETY: `row` is below the number of rows, and the caller promises
        // an `E` at `offset` of each present row.
        unsafe { rows.field::<E>(row, offset) }
    });
    E::Leaf::copy_leaves(rows.len(), rows.can_miss(), fields)
}

/// A list field type as `copy_list` reads it: `Vec<E>`, `&[E]`, or an
/// `Option` of either.
trait ListForm {
    type Element: MaybeLeaf;
    /// Whether a record can hold no list, so that the column needs a mask.
    const CAN_MISS: bool;
    /// Returns the elements of the list, or `None` where the record holds no
    /// list.
    fn record_elements(&self) -> Option<&[Self::Element]>;
}

impl<E: MaybeLeaf> ListForm for Vec<E> {
    type Element = E;
    const CAN_MISS: bool = false;

    fn record_elements(&self) -> Option<&[E]> {
        Some(self)
    }
}

impl<E: MaybeLeaf> ListForm for &[E] {
    type Element = E;
    const CAN_MISS: bool = false;

    fn record_elements(&self) -> Option<&[E]> {
        Some(self)
    }
}

impl<E: MaybeLeaf> ListForm for Option<Vec<E>> {
    type Element = E;
    const CAN_MISS: bool = true;

    fn record_elements(&self) -> Option<&[E]> {
        self.as_deref()
    }
}

impl<E: MaybeLeaf> ListForm for Option<&[E]> {
    type Element = E;
    const CAN_MISS: bool = true;

    fn record_elements(&self) -> Option<&[E]> {
        *self
    }
}

/// Counts the elements of `lists` and returns one offset per list and one
/// more. Offset `i` is the number of elements in the lists before list `i`, so
/// list `i` holds the elements from offset `i` to offset `i + 1`. Also returns
/// the byte mask of the missing lists, where they can be missing, and the
/// element count. `len` is the number of lists and only reserves room, so a
/// wrong `len` costs a reallocation and changes no result.
///
/// # Panics
///
/// Panics when the lists hold more elements than a `usize` counts.
fn offsets_of<'a, E: 'a>(
    can_miss: bool,
    len: usize,
    lists: impl Iterator<Item = Option<&'a [E]>>,
) -> (Vec<u64>, Option<Vec<u8>>, usize) {
    let mut offsets = Vec::with_capacity(len + 1);
    offsets.push(0);
    let mut mask = empty_mask(can_miss, len);
    let mut count = 0usize;
    for list in lists {
        push_missing(&mut mask, list.is_none());
        // Records can borrow one slice many times, so the count is not
        // bounded by memory and can pass a `usize`.
        count = count
            .checked_add(list.map_or(0, <[_]>::len))
            .expect("the lists of a batch hold at most `usize::MAX` elements");
        offsets.push(u64::try_from(count).expect("a `u64` holds every `usize`"));
    }
    (offsets, mask, count)
}

/// Copies the list field of type `L` at `offset` of each row once per batch:
/// the elements of all lists end to end, and the offsets at which each row's
/// list starts and ends. A missing row holds no list.
///
/// `L` is `'static` so that the function fits `CopyList`, as at `copy_field`.
///
/// # Panics
///
/// Panics when the elements of the lists take more than `isize::MAX` bytes.
///
/// # Safety
///
/// Each present row holds an `L` at `offset`, aligned for `L`.
unsafe fn copy_list<'a, L>(rows: Rows<'_, 'a>, offset: usize) -> CopiedList<'a>
where
    L: ListForm + 'static,
    <L::Element as MaybeLeaf>::Leaf: CopyLeaves,
{
    // The function reads each row's list twice: once for its length and once
    // for its elements. The engine then searches every list of the batch in
    // one element column. The engine evaluates a batch in chunks of its
    // constant `CHUNK_ROWS`, 2048 rows, and it prepares the comparison of a
    // search such as `"vip" in tags` once per chunk, where a column per record
    // would need it once per record.
    //
    // 1. It walks the rows and writes the offsets and the mask of the rows
    //    without a list. It runs first, because it counts the elements, and
    //    `copy_leaves` sizes the element buffers of the second pass from the
    //    count.
    // 2. It walks the rows again and writes the elements of every list end to
    //    end through the writer of the leaf type. The second walk reads the
    //    lists again, so that no list of slices is kept between the walks.
    let lists = move || {
        (0..rows.len()).map(move |row| {
            // SAFETY: `row` is below the number of rows, and the caller
            // promises an `L` at `offset` of each present row.
            let list = unsafe { rows.field::<L>(row, offset) };
            // A missing row holds no list, as a `None` list does.
            list.and_then(ListForm::record_elements)
        })
    };

    // 1. write the offsets and the mask
    let can_miss = L::CAN_MISS || rows.can_miss();
    let (offsets, mask, count) = offsets_of(can_miss, rows.len(), lists());

    // 2. write the elements end to end
    // A row without a list adds no element, so its two offsets are equal.
    let elements = lists().flat_map(Option::unwrap_or_default).map(Some);
    // Every element is present as a row, and only its own value can miss.
    let element_rows_can_miss = false;
    CopiedList {
        all_elements: <L::Element as MaybeLeaf>::Leaf::copy_leaves(
            count,
            element_rows_can_miss,
            elements,
        ),
        offsets,
        mask,
    }
}

// Writes the four impls of `ListValue` for the leaf type `$t`, whose copiers
// read the field as `$static`. `$static` is `$t` itself, except for `&str`,
// which the copiers read as `&'static str`.
macro_rules! list_values {
    ($t:ty, $static:ty) => {
        impl sealed::Sealed for Vec<$t> {}

        impl ListValue for Vec<$t> {
            const LIST: LeafList = LeafList {
                plain: Footprint::of::<Self>(),
                option: Footprint::of::<Option<Self>>(),
                copy: copy_list::<Vec<$static>>,
                copy_option: copy_list::<Option<Vec<$static>>>,
            };
        }

        impl sealed::Sealed for Vec<Option<$t>> {}

        impl ListValue for Vec<Option<$t>> {
            const LIST: LeafList = LeafList {
                plain: Footprint::of::<Self>(),
                option: Footprint::of::<Option<Self>>(),
                copy: copy_list::<Vec<Option<$static>>>,
                copy_option: copy_list::<Option<Vec<Option<$static>>>>,
            };
        }

        impl sealed::Sealed for &[$t] {}

        // A slice of any lifetime has the layout of a `'static` one, so the
        // copiers of both slice impls read it as `&'static [..]`.
        impl ListValue for &[$t] {
            const LIST: LeafList = LeafList {
                plain: Footprint::of::<Self>(),
                option: Footprint::of::<Option<Self>>(),
                copy: copy_list::<&'static [$static]>,
                copy_option: copy_list::<Option<&'static [$static]>>,
            };
        }

        impl sealed::Sealed for &[Option<$t>] {}

        impl ListValue for &[Option<$t>] {
            const LIST: LeafList = LeafList {
                plain: Footprint::of::<Self>(),
                option: Footprint::of::<Option<Self>>(),
                copy: copy_list::<&'static [Option<$static>]>,
                copy_option: copy_list::<Option<&'static [Option<$static>]>>,
            };
        }
    };
}

// Writes the impls of `LeafValue`, `CopyLeaves`, `InPlaceValue` and
// `ListValue` for the number type `$t`, which the engine reads as its number
// type `$c`.
macro_rules! in_place_number {
    ($t:ty, $c:ty) => {
        impl sealed::Sealed for $t {}

        impl LeafValue for $t {
            const LEAF: Leaf = Leaf {
                plain: Footprint::of::<$t>(),
                option: Footprint::of::<Option<$t>>(),
                in_place: Some(read_number::<$t, $c>),
                copy_plain: copy_field::<$t>,
                copy_option: copy_field::<Option<$t>>,
            };
        }

        impl CopyLeaves for $t {
            fn copy_leaves<'a, E: MaybeLeaf<Leaf = Self> + 'a>(
                len: usize,
                rows_can_miss: bool,
                values: impl Iterator<Item = Option<&'a E>>,
            ) -> Copied<'a> {
                // SAFETY: `$c` is the engine number type of `$t`.
                unsafe { write_numbers::<E, $t, $c>(len, rows_can_miss, values) }
            }
        }

        impl InPlaceValue for $t {
            const NULLABLE: NullableLeaf = NullableLeaf {
                layout: NullableLayout::of::<$t>(),
                leaf: <$t as LeafValue>::LEAF,
            };
        }

        list_values!($t, $t);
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
        in_place: Some(read_bool),
        copy_plain: copy_field::<bool>,
        copy_option: copy_field::<Option<bool>>,
    };
}

impl CopyLeaves for bool {
    fn copy_leaves<'a, E: MaybeLeaf<Leaf = Self> + 'a>(
        len: usize,
        rows_can_miss: bool,
        values: impl Iterator<Item = Option<&'a E>>,
    ) -> Copied<'a> {
        write_booleans(len, rows_can_miss, values)
    }
}

list_values!(bool, bool);

impl InPlaceValue for bool {
    const NULLABLE: NullableLeaf = NullableLeaf {
        layout: NullableLayout::of::<bool>(),
        leaf: <bool as LeafValue>::LEAF,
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
        in_place: None,
        copy_plain: copy_field::<String>,
        copy_option: copy_field::<Option<String>>,
    };
}

impl CopyLeaves for String {
    fn copy_leaves<'a, E: MaybeLeaf<Leaf = Self> + 'a>(
        len: usize,
        rows_can_miss: bool,
        values: impl Iterator<Item = Option<&'a E>>,
    ) -> Copied<'a> {
        write_texts(len, rows_can_miss, values)
    }
}

list_values!(String, String);

impl sealed::Sealed for &str {}

impl LeafValue for &str {
    // The copiers read the field as a `&'static str`, which has the layout of
    // a `&str` of any lifetime. The pieces they write borrow the slice of
    // records, which the text outlives.
    const LEAF: Leaf = Leaf {
        plain: Footprint::of::<&str>(),
        option: Footprint::of::<Option<&str>>(),
        in_place: None,
        copy_plain: copy_field::<&'static str>,
        copy_option: copy_field::<Option<&'static str>>,
    };
}

impl CopyLeaves for &str {
    fn copy_leaves<'a, E: MaybeLeaf<Leaf = Self> + 'a>(
        len: usize,
        rows_can_miss: bool,
        values: impl Iterator<Item = Option<&'a E>>,
    ) -> Copied<'a> {
        write_texts(len, rows_can_miss, values)
    }
}

list_values!(&str, &'static str);

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    use proptest::prelude::*;

    use super::{Nullable, Words};

    /// `Words::write` panics before it takes a value when `len` values take
    /// more bytes than a `usize` counts.
    #[test]
    fn words_refuse_a_size_past_a_usize() {
        let taken = Cell::new(false);
        let values = std::iter::repeat_with(|| {
            taken.set(true);
            0u64
        });
        // A `u64` takes 8 bytes, so a quarter of `usize::MAX` values take
        // twice the bytes that a `usize` counts.
        let written = catch_unwind(AssertUnwindSafe(|| {
            Words::write::<u64>(usize::MAX / 4, values)
        }));
        assert!(written.is_err(), "the size wrapped");
        assert!(!taken.get(), "a value was taken");
    }

    proptest! {
        /// Two missing `Nullable` values are equal whatever their fillers
        /// hold, and a missing value is never equal to a present one.
        #[test]
        fn missing_nullables_are_equal_whatever_they_hold(a: u32, b: u32) {
            prop_assert_eq!(Nullable::none_with(a), Nullable::none_with(b));
            prop_assert_eq!(Nullable::none_with(a), Nullable::<u32>::none());
            prop_assert_ne!(Nullable::none_with(a), Nullable::some(a));
        }
    }
}
