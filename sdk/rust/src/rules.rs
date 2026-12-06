//! A rule set bound for one struct type, with a call for a slice of structs
//! and a call for one struct.

use std::fmt;

use trapperkeeper_engine::exec::{BindError, Bound, Outcomes};
use trapperkeeper_engine::plan::{Unsupported, plan};
use trapperkeeper_engine::{Rule, Segment};

use crate::batch::StructBatch;
use crate::fields::Fields;
use crate::layout::{FieldPlaces, StructValue, write_path};

/// A rule compares two list fields with `==` or `!=`, or searches for a list
/// field with `in`, which the engine cannot do yet. `left` and `right` lead
/// from the struct's root to the two fields. For `==` and `!=`, `left` is the
/// left operand, and for `in`, `left` is the field searched for and `right`
/// the field searched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unbindable {
    pub left: Vec<Segment>,
    pub right: Vec<Segment>,
}

impl fmt::Display for Unbindable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the engine cannot compare or search the fields `")?;
        write_path(f, &self.left)?;
        write!(f, "` and `")?;
        write_path(f, &self.right)?;
        write!(f, "`")
    }
}

impl std::error::Error for Unbindable {}

/// Why a rule set cannot run on a struct type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// A rule holds an expression that this version does not evaluate.
    Unsupported(Unsupported),
    /// A rule reads a nested struct as a value.
    StructValue(StructValue),
    /// The engine cannot compare or search two fields of the struct, such as
    /// `tags in tags` where `tags` is a list.
    Unbindable(Unbindable),
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(e) => e.fmt(f),
            Self::StructValue(e) => e.fmt(f),
            Self::Unbindable(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for Refused {}

/// A rule set planned and bound for the struct type `S`. It evaluates any
/// slice of `S`, or one `S`, and gives each rule's outcome per record.
///
/// Rules bound for a struct with a lifetime, such as `Order<'static>`, also
/// evaluate structs that borrow for less, so a pipeline binds once.
/// `BoundRules` is `Send` and `Sync` whatever `S` is.
pub struct BoundRules<S> {
    // `FieldPlaces<S>` holds `S` only as `fn() -> S`, which gives both
    // promises of the doc above.
    places: FieldPlaces<S>,
    bound: Bound,
}

impl<S: Fields> BoundRules<S> {
    /// Plans `rules`, which the engine's `validate` accepted, and binds the
    /// program for the fields of `S`. Fails when a rule holds an expression
    /// that this version does not evaluate, reads a nested struct of `S` as a
    /// value, or compares or searches fields whose types the engine cannot
    /// handle.
    ///
    /// # Errors
    ///
    /// `Refused::Unsupported` with the rule and the expression,
    /// `Refused::StructValue` with the path, and `Refused::Unbindable` with
    /// the paths of the two fields.
    ///
    /// # Panics
    ///
    /// The planner may panic on a rule that `validate` refuses.
    pub fn new(rules: &[Rule]) -> Result<Self, Refused> {
        let program = plan(rules).map_err(Refused::Unsupported)?;
        let places = FieldPlaces::<S>::find(program.fields()).map_err(Refused::StructValue)?;
        // Bind reads only the types of the columns, and the columns of an
        // empty slice of `S` have the types of every batch.
        let empty = StructBatch::read(&places, &[] as &[S]);
        let paths = program.fields().paths();
        let bound = empty
            .with_columns(|c| program.bind(c))
            .map_err(|e| match e {
                // The engine names the two fields by their numbers, and the paths
                // of the field tree turn them into paths that a pipeline's author
                // can find in the rule set.
                BindError::Unsupported { left, right } => Refused::Unbindable(Unbindable {
                    left: paths[left].clone(),
                    right: paths[right].clone(),
                }),
                // The batch gives one column per field of the program, so bind
                // cannot count another number.
                BindError::Columns { .. } => unreachable!("the batch gives one column per field"),
            })?;
        Ok(Self { places, bound })
    }

    /// Evaluates the rules over `records` and returns, for each rule, the
    /// records it matched and the records it could not evaluate.
    ///
    /// # Panics
    ///
    /// Panics when the elements of the batch's lists take more than
    /// `isize::MAX` bytes. A copied element takes no more bytes than the
    /// element it copies, so records that own their lists reach the limit
    /// only when their lists alone fill half the address space. Records that
    /// borrow one slice many times reach it sooner.
    #[must_use]
    pub fn evaluate(&self, records: &[S]) -> Outcomes {
        let batch = StructBatch::read(&self.places, records);
        batch.with_columns(|columns| {
            // Every batch builds its columns from the places that bind saw, so
            // each field has a column where bind saw one, of the type that
            // bind saw, with one row per record.
            self.bound
                .run(batch.rows(), columns)
                .expect("the columns of a slice of `S` match the bind")
        })
    }

    /// Evaluates the rules over one struct. For each rule of the result,
    /// `outcome(0)` gives the struct's outcome, which is the outcome it gets
    /// inside any batch (ADR-0037).
    #[must_use]
    pub fn evaluate_one(&self, record: &S) -> Outcomes {
        self.evaluate(std::slice::from_ref(record))
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use super::BoundRules;
    use crate::fields::{Fields, StructField};
    use crate::tests::TestRecord;

    /// Rules bound for records that borrow for `'static` serve records that
    /// borrow for less. The crate's tests compile only when this coercion
    /// holds.
    #[expect(dead_code)]
    fn bound_rules_are_covariant_in_the_struct<'r, 'a>(
        r: &'r BoundRules<TestRecord<'static>>,
    ) -> &'r BoundRules<TestRecord<'a>> {
        r
    }

    /// A struct that is neither `Send` nor `Sync`, with no field that rules
    /// read.
    struct NotShared(Rc<u8>);

    // SAFETY: the impl lists no field.
    unsafe impl Fields for NotShared {
        const FIELDS: &'static [StructField] = &[];
    }

    /// Bound rules are `Send` and `Sync` for any struct type. The crate's
    /// tests compile only when this holds for a struct that is neither.
    #[test]
    fn bound_rules_are_send_and_sync_for_any_struct() {
        fn assert_send_and_sync<T: Send + Sync>() {}
        assert_send_and_sync::<BoundRules<NotShared>>();
        // The lint for dead code refuses a field that nothing reads, so the
        // test reads the `Rc` once.
        drop(NotShared(Rc::new(0)).0);
    }
}
