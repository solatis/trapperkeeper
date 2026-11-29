//! The engine's own description of a column (ADR-0036). An adapter builds one
//! per field that the rules read, over the memory of its source, and the loops
//! read that memory in place.

mod layout;
mod level;
mod list;
mod marking;
mod text;
mod values;

use std::fmt;

pub use layout::{AnyOffsets, Fixed, Offset, Offsets, Storage};
pub(crate) use level::{Instructions, Level, with_level};
pub use list::{AnySized, List, Lists, PerRecord, Scalar, Shape, SizedLists};
pub use marking::{
    CHUNK_ROWS, CHUNK_WORDS, Float, Marking, Present, present_all, present_from_bits,
};
use marking::{NotNan, ZeroByte};
pub(crate) use marking::{Pair, Test};
pub use text::{INLINE, Piece, Text, Texts, Unit, Units, Utf8, View, Views};
pub(crate) use text::{TextRowPair, TextRows, with_texts};
pub use values::{Bits, Booleans, Floats, Ints, Number, Strided};
pub(crate) use values::{NumberType, with_float, with_int, with_number};

/// A marking that covers another number of rows than the values of its
/// column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mismatch {
    pub values: usize,
    pub marking: usize,
}

impl fmt::Display for Mismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the marking covers {} rows and the column holds {} values",
            self.marking, self.values
        )
    }
}

impl std::error::Error for Mismatch {}

/// What a column holds: its values and how it marks "no value".
#[derive(Debug, Clone, Copy)]
pub enum Kind<'a> {
    Ints(Ints<'a>, Marking<'a>),
    // Besides its marking, every NaN of a float column is no value, and
    // `Column::present` clears those rows.
    Floats(Floats<'a>, Marking<'a>),
    Booleans(Booleans<'a>, Marking<'a>),
    /// Texts, where the marking says which rows have no text.
    Text(Text<'a>, Marking<'a>),
    /// Lists, where the marking says which rows have no list. The column
    /// that holds the elements, or the column of each record, has a marking of
    /// its own for the elements that have no value (ADR-0005).
    List(List<'a>, Marking<'a>),
}

/// The description of one column: one type of value, and for each row either
/// a value or none.
#[derive(Debug, Clone, Copy)]
pub struct Column<'a> {
    kind: Kind<'a>,
    // The row count that the constructor checked, kept so that `rows` needs
    // no match over the kinds and their value types.
    rows: usize,
}

impl<'a> Column<'a> {
    /// A column of ints. Fails when the marking covers another number of rows
    /// than `values`.
    ///
    /// # Errors
    ///
    /// `Mismatch` with both numbers of rows.
    pub fn ints(values: Ints<'a>, marking: Marking<'a>) -> Result<Self, Mismatch> {
        let rows = matched(values.len(), marking.rows())?;
        Ok(Self {
            kind: Kind::Ints(values, marking),
            rows,
        })
    }

    /// A column of floats. Fails when the marking covers another number of
    /// rows than `values`.
    ///
    /// # Errors
    ///
    /// `Mismatch` with both numbers of rows.
    pub fn floats(values: Floats<'a>, marking: Marking<'a>) -> Result<Self, Mismatch> {
        let rows = matched(values.len(), marking.rows())?;
        Ok(Self {
            kind: Kind::Floats(values, marking),
            rows,
        })
    }

    /// A column of booleans. Fails when the marking covers another number of
    /// rows than `values`.
    ///
    /// # Errors
    ///
    /// `Mismatch` with both numbers of rows.
    pub fn booleans(values: Booleans<'a>, marking: Marking<'a>) -> Result<Self, Mismatch> {
        let rows = matched(values.len(), marking.rows())?;
        Ok(Self {
            kind: Kind::Booleans(values, marking),
            rows,
        })
    }

    /// A column of texts. Fails when the marking covers another number of
    /// rows than `values`.
    ///
    /// # Errors
    ///
    /// `Mismatch` with both numbers of rows.
    pub fn text(values: Text<'a>, marking: Marking<'a>) -> Result<Self, Mismatch> {
        let rows = matched(values.len(), marking.rows())?;
        Ok(Self {
            kind: Kind::Text(values, marking),
            rows,
        })
    }

    /// A column of lists. Fails when the marking covers another number of
    /// rows than `values`.
    ///
    /// # Errors
    ///
    /// `Mismatch` with both numbers of rows.
    pub fn list(values: List<'a>, marking: Marking<'a>) -> Result<Self, Mismatch> {
        let rows = matched(values.len(), marking.rows())?;
        Ok(Self {
            kind: Kind::List(values, marking),
            rows,
        })
    }

    /// The number of rows.
    #[must_use]
    pub fn rows(&self) -> usize {
        self.rows
    }

    /// What the column holds.
    #[must_use]
    pub fn kind(&self) -> &Kind<'a> {
        &self.kind
    }

    /// Writes into `out` one bit per row in `start .. start + rows`, set
    /// where the row has a value, and runs at `level`. Bit `i` of `out` is
    /// row `start + i`, and the bits from `rows` on are 0. A float row holding
    /// NaN counts as having no value. `Bound::run` calls it for every field,
    /// and a list search calls it for the column of the elements, at the level
    /// that `Program::bind` detected.
    ///
    /// # Panics
    ///
    /// Panics when `rows` is above `CHUNK_ROWS` or the chunk reaches past the
    /// column.
    pub(crate) fn present<I: Instructions>(
        &self,
        level: I,
        start: usize,
        rows: usize,
        out: &mut Present,
    ) {
        // The marking loops check the chunk against their own length, but
        // `present_all` has no length to check, so this assertion covers
        // that case.
        assert!(
            start.checked_add(rows).is_some_and(|end| end <= self.rows),
            "a chunk of {rows} rows from row {start} of {}",
            self.rows
        );
        let (Kind::Ints(_, marking)
        | Kind::Floats(_, marking)
        | Kind::Booleans(_, marking)
        | Kind::Text(_, marking)
        | Kind::List(_, marking)) = &self.kind;
        match marking {
            Marking::Never => present_all(rows, out),
            Marking::Bitmap(bits) => present_from_bits(*bits, start, rows, out),
            Marking::ByteMask(mask) => present_from_mask_at(level, *mask, start, rows, out),
        }
        // A NaN counts as no value in every source (ADR-0005). The marking
        // loop above writes the whole bitmap, so the NaN pass must run after
        // it and only clear bits.
        if let Kind::Floats(values, _) = &self.kind {
            match values {
                Floats::F16(v) => clear_nan_at(level, *v, start, rows, out),
                Floats::F32(v) => clear_nan_at(level, *v, start, rows, out),
                Floats::F64(v) => clear_nan_at(level, *v, start, rows, out),
            }
        }
    }
}

/// Writes the bitmap of the rows `start .. start + rows` of a byte mask into
/// `out`: a row has a value where its byte is zero. Runs at the SIMD level of
/// this CPU, which it detects on each call. The executor runs
/// `present_from_mask_at` at the level of the bind instead.
///
/// # Panics
///
/// Panics when `rows` is above `CHUNK_ROWS` or the chunk reaches past `mask`.
// The presence functions that run at a level live here and not in
// `marking.rs`, because `level.rs` uses `marking.rs`, and a dependency
// between two modules points one way.
// The column tests call this form, so it is public.
pub fn present_from_mask(mask: Strided<'_, u8>, start: usize, rows: usize, out: &mut Present) {
    // std caches each feature test after the first, so detecting the level on
    // each call costs a few loads.
    with_level!(Level::detect(), |level| present_from_mask_at(
        level, mask, start, rows, out
    ));
}

/// Writes the bitmap that `present_from_mask` writes, at `level`.
pub(crate) fn present_from_mask_at<I: Instructions>(
    level: I,
    mask: Strided<'_, u8>,
    start: usize,
    rows: usize,
    out: &mut Present,
) {
    level.pack(mask, start, rows, out, &ZeroByte);
}

/// Clears in `out` the bit of every row of the chunk whose float is a NaN,
/// because a NaN is a null (ADR-0005). Bit `i` of `out` is row `start + i` of
/// the column, and the bits from `rows` on become 0. The loop of the column's
/// marking writes `out` first, and this pass runs after it. Runs at the SIMD
/// level of this CPU, which it detects on each call. The executor runs
/// `clear_nan_at` at the level of the bind instead.
///
/// # Panics
///
/// Panics when `rows` is above `CHUNK_ROWS` or the chunk reaches past
/// `values`.
// The column tests call this form, so it is public.
pub fn clear_nan<T: Float>(values: Strided<'_, T>, start: usize, rows: usize, out: &mut Present) {
    with_level!(Level::detect(), |level| clear_nan_at(
        level, values, start, rows, out
    ));
}

/// Clears the bits that `clear_nan` clears, at `level`.
pub(crate) fn clear_nan_at<I: Instructions, T: Float>(
    level: I,
    values: Strided<'_, T>,
    start: usize,
    rows: usize,
    out: &mut Present,
) {
    let mut not_nan = [0; CHUNK_WORDS];
    // A method of the public trait `Float` cannot name the crate-private
    // trait `Instructions`. So this function picks the NaN test of each float
    // type from its case of `Floats`.
    match T::to_floats(values) {
        Floats::F16(v) => {
            // `NotNan` tests an `f16` through its bits, so the run is read
            // as `u16`.
            // SAFETY: a `u16` has the size and the alignment of an `f16`,
            // and every bit pattern is a valid `u16`.
            let bits = unsafe { v.cast::<u16>() };
            level.pack(bits, start, rows, &mut not_nan, &NotNan);
        }
        Floats::F32(v) => level.pack(v, start, rows, &mut not_nan, &NotNan),
        Floats::F64(v) => level.pack(v, start, rows, &mut not_nan, &NotNan),
    }
    // The pass only clears bits, so a row that the marking counts as missing
    // stays missing.
    for (word, keep) in out.iter_mut().zip(not_nan) {
        *word &= keep;
    }
}

/// The row count of a column of `values` values whose marking covers
/// `marking` rows, where `None` is a marking that fits any count. Fails when
/// the two counts differ.
fn matched(values: usize, marking: Option<usize>) -> Result<usize, Mismatch> {
    match marking {
        // The marking `Never` has no length of its own.
        None => Ok(values),
        Some(m) if m == values => Ok(values),
        Some(marking) => Err(Mismatch { values, marking }),
    }
}
