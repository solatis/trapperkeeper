//! The engine's columns over a slice of structs, a batch. The adapter reads
//! numbers and booleans in place, also under a `Nullable` struct. For texts,
//! `Option` values, lists and fields under an `Option` struct it writes
//! buffers that the batch owns, once per batch.

use trapperkeeper_engine::column::{Column, Marking, Strided};

use crate::fields::{Fields, Value};
use crate::layout::{FieldPlaces, Hop, Place};
use crate::leaf::{
    Copied, CopiedList, GatheredBases, Leaf, ReadInPlace, RecordMemory, Rows, mark_missing,
    stride_field,
};

/// The column of one field of a batch: read in place from the slice, built
/// from what the batch wrote, or a list over the elements that the batch
/// wrote.
enum FieldColumn<'a> {
    InPlace(Column<'a>),
    /// A number or a boolean read in place, whose byte mask the batch wrote
    /// from the flag bytes of the `Nullable` structs above it and of its own
    /// `Nullable`, where there are two or more.
    Masked {
        read: ReadInPlace,
        records: RecordMemory<'a>,
        offset: usize,
        mask: Vec<u8>,
    },
    Copied(Copied<'a>),
    List(CopiedList<'a>),
}

/// Writes the byte mask of `records` that marks a row missing where any of
/// the flag bytes at `flags` is not zero.
///
/// # Safety
///
/// Each record holds a `u8` at each offset of `flags`.
unsafe fn combine_flags(records: RecordMemory<'_>, flags: &[usize]) -> Vec<u8> {
    let mut mask = vec![0u8; records.len()];
    for &at in flags {
        // SAFETY: the caller promises a flag byte at `at` of each record.
        let column = unsafe { stride_field::<u8>(records, at) };
        mark_missing(&mut mask, (0..records.len()).map(|row| column.get(row)));
    }
    mask
}

/// Finds, per record, the address of the struct that `route` leads to, or
/// `None` where a `Nullable` on the way has its flag set or an `Option`
/// struct is `None`.
///
/// # Safety
///
/// Each record holds the structs that `route` describes, at their offsets.
unsafe fn gather<'a>(records: RecordMemory<'a>, route: &[Hop]) -> GatheredBases<'a> {
    let bases = (0..records.len())
        .map(|row| {
            route
                .iter()
                .try_fold(records.record_at(row), |base, hop| match *hop {
                    Hop::Flag(at) => {
                        // SAFETY: the caller promises a flag byte at `at` of
                        // the base, which lies inside the record.
                        let flag = unsafe { *base.byte_add(at) };
                        // A flag that is not zero means the struct is missing.
                        // The struct lies at a fixed offset, so the base stays.
                        (flag == 0).then_some(base)
                    }
                    // The struct inside a `Some` becomes the base of the hops
                    // after it.
                    Hop::Option {
                        offset,
                        find_payload,
                    } => {
                        // SAFETY: the caller promises an `Option` struct at
                        // `offset` of the base, which lies inside the record.
                        unsafe { find_payload(base.byte_add(offset)) }
                    }
                })
        })
        .collect();
    // SAFETY: each address points into a record of the slice, whose borrow
    // `'a` keeps it alive.
    unsafe { GatheredBases::new(bases) }
}

/// Copies the field of type `value` at `offset` of each row and marks missing
/// each row where `missing`, one byte per row, holds a byte that is not zero.
///
/// # Safety
///
/// Each present row holds the field that `value` describes at `offset`,
/// aligned for its type.
unsafe fn copy_value<'a>(
    rows: Rows<'_, 'a>,
    offset: usize,
    value: Value,
    missing: Option<Vec<u8>>,
) -> FieldColumn<'a> {
    match value {
        Value::Plain(leaf) => {
            // SAFETY: the caller promises the field.
            let copied = unsafe { (leaf.copy_plain)(rows, offset) };
            FieldColumn::Copied(copied.with_missing(missing))
        }
        Value::Option(leaf) => {
            // SAFETY: the caller promises the field.
            let copied = unsafe { (leaf.copy_option)(rows, offset) };
            FieldColumn::Copied(copied.with_missing(missing))
        }
        Value::List(list) => {
            // SAFETY: the caller promises the field.
            let copied = unsafe { (list.copy)(rows, offset) };
            FieldColumn::List(copied.with_missing(missing))
        }
        Value::OptionList(list) => {
            // SAFETY: the caller promises the field.
            let copied = unsafe { (list.copy_option)(rows, offset) };
            FieldColumn::List(copied.with_missing(missing))
        }
        // `FieldPlaces::find` places a `Nullable` leaf as its plain value
        // under a flag hop, so no place holds this case.
        Value::Nullable(_) => unreachable!("the walk splits every `Nullable` leaf"),
    }
}

/// Reads or copies the field at `place` of each record. A number or a
/// boolean, plain or `Nullable`, is read in place where no `Option` struct
/// lies on its route. Rust fixes no layout for `String`, `&str` or
/// `Option<T>`, so every text, every `Option` and every field under an
/// `Option` struct is written once per batch. Every list is copied once per
/// batch.
///
/// # Safety
///
/// Each record holds the field that `place` describes, aligned for its type,
/// and each struct and flag of its route. The width of a record is a multiple
/// of the field's alignment.
unsafe fn read_field<'a>(records: RecordMemory<'a>, place: &Place) -> FieldColumn<'a> {
    // The function reads the field in place where it can and copies it
    // otherwise. It marks a row missing where any struct on the route is
    // missing.
    //
    // 1. Where an `Option` struct lies on the route, it finds the address of
    //    the field's struct per record and copies the field from those rows.
    //    Rust fixes no offset of a struct inside an `Option`, so no field
    //    under one can be read in place.
    // 2. Otherwise it collects the flags of the route, which all count from
    //    the record.
    // 3. It reads a number or a boolean in place with the marking of its
    //    flags. Only a field under two or more flags gets a mask that the
    //    batch writes, so a field under one `Nullable` writes no byte per
    //    record.
    // 4. It copies a text, an `Option` or a list, and marks missing each row
    //    where a flag of the route is set.
    let at = place.offset;

    // 1. copy from gathered rows
    if place
        .route
        .iter()
        .any(|hop| matches!(hop, Hop::Option { .. }))
    {
        // SAFETY: the caller promises each struct and flag of the route.
        let bases = unsafe { gather(records, &place.route) };
        // SAFETY: each present row is the struct that holds the field, as the
        // caller promises.
        return unsafe { copy_value(Rows::Gathered(&bases), at, place.value, None) };
    }

    // 2. collect the flags of the route
    let flags = place
        .route
        .iter()
        .map(|hop| match hop {
            Hop::Flag(flag) => *flag,
            // Step 1 returned for every route with an `Option` struct.
            Hop::Option { .. } => unreachable!("the route holds no `Option` struct"),
        })
        .collect::<Vec<_>>();

    // 3. read a number or a boolean in place
    // Every number and boolean has a reader in place, and a text has none, so
    // a plain text goes on to step 4.
    if let Value::Plain(Leaf {
        in_place: Some(read),
        ..
    }) = place.value
    {
        return match flags.as_slice() {
            // SAFETY: the caller promises the field, and `Never` covers any
            // number of records.
            [] => FieldColumn::InPlace(unsafe { read(records, at, Marking::Never) }),
            [flag] => {
                // SAFETY: the caller promises a flag byte at `flag` of each
                // record.
                let flags = unsafe { stride_field::<u8>(records, *flag) };
                // SAFETY: the caller promises the field, and its flags cover
                // the same records.
                FieldColumn::InPlace(unsafe { read(records, at, Marking::ByteMask(flags)) })
            }
            _ => FieldColumn::Masked {
                read,
                records,
                offset: at,
                // SAFETY: the caller promises each flag of the route.
                mask: unsafe { combine_flags(records, &flags) },
            },
        };
    }

    // 4. copy a text, an `Option` or a list
    // SAFETY: the caller promises each flag of the route.
    let missing = (!flags.is_empty()).then(|| unsafe { combine_flags(records, &flags) });
    // SAFETY: the caller promises the field.
    unsafe { copy_value(Rows::Records(records), at, place.value, missing) }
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
                place.as_ref().map(|p| unsafe { read_field(memory, p) })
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
                    FieldColumn::Masked {
                        read,
                        records,
                        offset,
                        mask,
                    } => {
                        let marking = Marking::ByteMask(Strided::from_slice(mask));
                        // SAFETY: the caller of `read_field` promised the field
                        // of `read` at `offset` of each record, and
                        // `read_field` wrote one mask byte per record.
                        unsafe { read(*records, *offset, marking) }
                    }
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
    use trapperkeeper_engine::plan::Program;

    use super::{FieldColumn, StructBatch};
    use crate::layout::FieldPlaces;
    use crate::tests::{TestRecord, VALUE_PATHS, every_value_field};

    /// Returns the path of each field of the rule set that reads every value
    /// field of `TestRecord`, with dots between its keys, in the order of the
    /// field numbers.
    fn value_paths(program: &Program) -> impl Iterator<Item = &'static str> + '_ {
        program.fields().paths().iter().map(|path| {
            *VALUE_PATHS
                .iter()
                .find(|p| crate::tests::path(p) == *path)
                .expect("every field is a value field")
        })
    }

    /// Each number and boolean field, plain or `Nullable`, is read in place
    /// where no `Option` struct lies above it, also under `Nullable` structs.
    /// Each text, `Option` and list field, and each field under an `Option`
    /// struct, is written per batch.
    #[test]
    fn only_numbers_and_booleans_plain_or_nullable_are_read_in_place() {
        let program = every_value_field();
        let places =
            FieldPlaces::<TestRecord<'_>>::find(program.fields()).expect("no rule reads a struct");
        // Which way a field is read does not depend on the records, so the
        // batch reads none.
        let batch = StructBatch::read(&places, &[]);
        for (key, field) in value_paths(&program).zip(&batch.fields) {
            let last = key.rsplit('.').next().expect("a path has a key");
            // The name of a test field says its shape. A key that starts with
            // `o` is an `Option` of a value, of a list or of a struct. A key
            // that starts with `l` is a list. `p_string` and `p_str` are the
            // plain texts, and `tag`, `inner.deep.x` and `customerId` are
            // plain ints.
            let copied = key
                .split('.')
                .any(|k| k.starts_with('o') || k.starts_with('l'))
                || last == "p_string"
                || last == "p_str";
            let in_place = matches!(
                field,
                Some(FieldColumn::InPlace(_) | FieldColumn::Masked { .. })
            );
            assert_eq!(in_place, !copied, "{key}");
        }
    }

    /// A field read in place under no flag or one flag reads its marking in
    /// place, and a field under two or more flags gets a mask that the batch
    /// writes.
    #[test]
    fn only_a_field_with_two_or_more_flags_gets_a_written_mask() {
        let program = every_value_field();
        let places =
            FieldPlaces::<TestRecord<'_>>::find(program.fields()).expect("no rule reads a struct");
        let batch = StructBatch::read(&places, &[]);
        // Each row names a path and whether the batch writes its mask, with
        // the flags above the field.
        let cases = [
            // no flag
            ("p_u32", false),
            // the field's own flag
            ("n_u32", false),
            // the flag of `n_shell`
            ("n_shell.p_u32", false),
            // the flags of `n_shell` and `n_pair`
            ("n_shell.n_pair.p_u32", true),
            // the flags of `n_shell`, `n_pair` and the field's own
            ("n_shell.n_pair.n_u16", true),
        ];
        for (path, written) in cases {
            let (_, field) = value_paths(&program)
                .zip(&batch.fields)
                .find(|(key, _)| *key == path)
                .expect("the rule set reads every value field");
            let masked = matches!(field, Some(FieldColumn::Masked { .. }));
            assert_eq!(masked, written, "{path}");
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
            for (key, column) in value_paths(&program).zip(columns) {
                let column = column.as_ref().expect("the struct has every value field");
                // A key that starts with `o` is an `Option` of a value, of a
                // list or of a struct, and a key that starts with `n` is a
                // `Nullable`. A field under a missing struct is missing too.
                let can_miss = key
                    .split('.')
                    .any(|k| k.starts_with('o') || k.starts_with('n'));
                assert_eq!(has_mask(column), can_miss, "{key}");
                match column.kind() {
                    Kind::List(List::Offsets(AnyOffsets::U64(lists)), _) => {
                        // The lists `le_` and `ole_` hold `Option` elements.
                        let last = key.rsplit('.').next().expect("a path has a key");
                        let elements_can_miss = last.starts_with("le_") || last.starts_with("ole_");
                        assert_eq!(
                            has_mask(lists.storage()),
                            elements_can_miss,
                            "elements of {key}"
                        );
                    }
                    // `CopiedList::column` builds every list over `u64`
                    // offsets, so a list of another layout reads no elements
                    // that this test knows.
                    Kind::List(..) => panic!("the list `{key}` has no `u64` offsets"),
                    _ => {}
                }
            }
        });
    }
}
