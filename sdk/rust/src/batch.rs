//! The engine's columns over a slice of structs, a batch. The adapter reads
//! numbers and booleans in place. For texts, `Option` values and lists it
//! writes buffers that the batch owns, once per batch.

use trapperkeeper_engine::column::{Column, Marking};

use crate::fields::{Fields, Value};
use crate::layout::{FieldPlaces, Place};
use crate::leaf::{Copied, CopiedList, RecordMemory, stride_field};

/// The column of one field of a batch: read in place from the slice, built
/// from what the batch wrote, or a list over the elements that the batch
/// wrote.
enum FieldColumn<'a> {
    InPlace(Column<'a>),
    Copied(Copied<'a>),
    List(CopiedList<'a>),
}

/// Reads or copies the field at `place` of each record. A number or a
/// boolean, plain or `Nullable`, is read in place. Rust fixes no layout for
/// `String`, `&str` or `Option<T>`, so every text and every `Option` is
/// written once per batch. Every list is copied once per batch.
///
/// # Safety
///
/// Each record holds the field that `place` describes, aligned for its type,
/// and the width of a record is a multiple of the field's alignment.
unsafe fn read_field(records: RecordMemory<'_>, place: Place) -> FieldColumn<'_> {
    let at = place.offset;
    match place.value {
        Value::Plain(leaf) => match leaf.in_place {
            // SAFETY: the caller promises the field, and `Never` covers any
            // number of records.
            Some(read) => FieldColumn::InPlace(unsafe { read(records, at, Marking::Never) }),
            // SAFETY: the caller promises the field.
            None => FieldColumn::Copied(unsafe { (leaf.copy_plain)(records, at) }),
        },
        // SAFETY: the caller promises the field.
        Value::Option(leaf) => FieldColumn::Copied(unsafe { (leaf.copy_option)(records, at) }),
        Value::Nullable(n) => {
            // SAFETY: a `Nullable<T>` holds its flag, a `u8`, at
            // `flag_offset`, and the caller promises the `Nullable<T>`.
            let flags = unsafe { stride_field::<u8>(records, at + n.layout.flag_offset) };
            // Only a number or a boolean can be a `Nullable` leaf, and each has
            // a reader in place.
            let read = n.leaf.in_place.expect("a `Nullable` leaf is read in place");
            // SAFETY: a `Nullable<T>` holds an aligned `T` at `value_offset`,
            // and its flags cover the same records.
            let column = unsafe {
                read(
                    records,
                    at + n.layout.value_offset,
                    Marking::ByteMask(flags),
                )
            };
            FieldColumn::InPlace(column)
        }
        // SAFETY: the caller promises the field.
        Value::List(list) => FieldColumn::List(unsafe { (list.copy)(records, at) }),
        // SAFETY: the caller promises the field.
        Value::OptionList(list) => FieldColumn::List(unsafe { (list.copy_option)(records, at) }),
    }
}

/// The columns of the fields that a rule set reads, over one slice of
/// structs.
pub(crate) struct StructBatch<'a> {
    // A rule set may read no field that the struct has, and then no column
    // holds the number of records.
    rows: usize,
    fields: Vec<Option<FieldColumn<'a>>>,
}

impl<'a> StructBatch<'a> {
    /// Reads or copies the fields at `places` from `records`.
    pub(crate) fn read<S: Fields>(places: &FieldPlaces<S>, records: &'a [S]) -> Self {
        let memory = RecordMemory::of(records);
        // The engine's plan numbers each field that the rules read, and
        // `places` holds one place per number, in that order. The columns
        // keep that order, which is the order in which the engine takes them.
        let fields = places
            .places()
            .iter()
            .map(|place| {
                // A field that `S` does not have gets no column.
                // SAFETY: `FieldPlaces<S>` holds places of `S`, and `S: Fields`
                // promises an aligned field at each. A record is
                // `size_of::<S>()` wide, a multiple of the alignment of `S`
                // and so of the field's.
                place.map(|p| unsafe { read_field(memory, p) })
            })
            .collect();
        Self {
            rows: records.len(),
            fields,
        }
    }

    /// Returns the number of records.
    pub(crate) fn rows(&self) -> usize {
        self.rows
    }

    /// Builds one column per field of the rule set, in the order of the field
    /// numbers and `None` for a field that the struct does not have, and
    /// passes them to `f`.
    pub(crate) fn with_columns<R>(&self, f: impl FnOnce(&[Option<Column<'_>>]) -> R) -> R {
        // A list column borrows its element column for as long as the list
        // column lives, so the function builds the element columns first, in
        // a local that outlives the call of `f`, and then passes the columns
        // to `f`.
        //
        // 1. It builds the element column of each list field.
        // 2. It builds the column of each field, a list column over the
        //    element column of step 1 where the field is a list.

        // 1. build the element columns
        let elements = self
            .fields
            .iter()
            .map(|field| match field {
                Some(FieldColumn::List(list)) => Some(list.all_elements()),
                _ => None,
            })
            .collect::<Vec<_>>();

        // 2. build the columns
        let columns = self
            .fields
            .iter()
            .zip(&elements)
            .map(|(field, element)| {
                field.as_ref().map(|f| match f {
                    FieldColumn::InPlace(column) => *column,
                    FieldColumn::Copied(copied) => copied.column(),
                    // Step 1 built an element column for each list field, so
                    // `element` holds one here.
                    FieldColumn::List(list) => {
                        list.column(element.as_ref().expect("a list field has its elements"))
                    }
                })
            })
            .collect::<Vec<_>>();
        f(&columns)
    }
}

#[cfg(test)]
mod tests {
    use trapperkeeper_engine::column::{AnyOffsets, Column, Kind, List, Marking};

    use super::{FieldColumn, StructBatch};
    use crate::layout::FieldPlaces;
    use crate::tests::{TestRecord, VALUE_PATHS, every_value_field};

    /// Each number and boolean field, plain or `Nullable`, is read in place,
    /// and each text, `Option` and list field is written per batch.
    #[test]
    fn only_numbers_and_booleans_plain_or_nullable_are_read_in_place() {
        let program = every_value_field();
        let places =
            FieldPlaces::<TestRecord<'_>>::find(program.fields()).expect("no rule reads a struct");
        // Which way a field is read does not depend on the records, so the
        // batch reads none.
        let batch = StructBatch::read(&places, &[]);
        for (path, field) in program.fields().paths().iter().zip(&batch.fields) {
            let key = VALUE_PATHS
                .iter()
                .find(|p| crate::tests::path(p) == *path)
                .expect("every field is a value field");
            // The name of a test field says its shape: a key that starts with
            // `o` is an `Option` or an `Option` of a list, a key that starts
            // with `l` is a list, and `p_string` and `p_str` are the plain
            // texts. `tag`, `inner.deep.x` and `customerId` are plain ints.
            let copied = key.starts_with('o')
                || key.starts_with('l')
                || *key == "p_string"
                || *key == "p_str";
            let in_place = matches!(field, Some(FieldColumn::InPlace(_)));
            assert_eq!(in_place, !copied, "{key}");
        }
    }

    /// Returns whether `column` has a mask, a marking other than `Never`.
    fn has_mask(column: &Column<'_>) -> bool {
        let (Kind::Ints(_, marking)
        | Kind::Floats(_, marking)
        | Kind::Booleans(_, marking)
        | Kind::Text(_, marking)
        | Kind::List(_, marking)) = column.kind();
        !matches!(marking, Marking::Never)
    }

    /// A column has a mask where its field can be missing, and the element
    /// column of a list has one where its elements can be missing. A mask of
    /// zeros reads like no mask, so the property test over the values cannot
    /// see a mask that should not be there.
    #[test]
    fn only_values_that_can_be_missing_have_a_mask() {
        let program = every_value_field();
        let places =
            FieldPlaces::<TestRecord<'_>>::find(program.fields()).expect("no rule reads a struct");
        // Whether a column has a mask does not depend on the records, so the
        // batch reads none.
        let batch = StructBatch::read(&places, &[]);
        batch.with_columns(|columns| {
            for (path, column) in program.fields().paths().iter().zip(columns) {
                let key = VALUE_PATHS
                    .iter()
                    .find(|p| crate::tests::path(p) == *path)
                    .expect("every field is a value field");
                let column = column.as_ref().expect("the struct has every value field");
                // A key that starts with `o` is an `Option` of a value or of a
                // list, and a key that starts with `n` is a `Nullable`.
                let can_miss = key.starts_with('o') || key.starts_with('n');
                assert_eq!(has_mask(column), can_miss, "{key}");
                match column.kind() {
                    Kind::List(List::Offsets(AnyOffsets::U64(lists)), _) => {
                        // The lists `le_` and `ole_` hold `Option` elements.
                        let elements_can_miss = key.starts_with("le_") || key.starts_with("ole_");
                        assert_eq!(
                            has_mask(lists.storage()),
                            elements_can_miss,
                            "elements of {key}"
                        );
                    }
                    Kind::List(..) => panic!("the list `{key}` has no `u64` offsets"),
                    _ => {}
                }
            }
        });
    }
}
