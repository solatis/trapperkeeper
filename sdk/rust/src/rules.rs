//! A rule set bound for one struct type, with a call for a slice of structs
//! and a call for one struct.

use std::fmt;

use trapperkeeper_engine::Rule;
use trapperkeeper_engine::exec::{Bound, Outcomes};
use trapperkeeper_engine::plan::{Unsupported, plan};

use crate::batch::StructBatch;
use crate::fields::Fields;
use crate::layout::{FieldPlaces, StructValue};

/// Why a rule set cannot run on a struct type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// A rule holds an expression that this version does not evaluate.
    Unsupported(Unsupported),
    /// A rule reads a nested struct as a value.
    StructValue(StructValue),
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(e) => e.fmt(f),
            Self::StructValue(e) => e.fmt(f),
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
    /// that this version does not evaluate, or reads a nested struct of `S` as
    /// a value.
    ///
    /// # Errors
    ///
    /// `Refused::Unsupported` with the rule and the expression, and
    /// `Refused::StructValue` with the path.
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
        // The batch gives one column per field, and bind refuses only some
        // comparisons and searches that involve a list field. No struct field
        // is a list.
        let bound = program
            .bind(&empty.columns())
            .expect("bind accepts the columns of a struct");
        Ok(Self { places, bound })
    }

    /// Evaluates the rules over `records` and returns, for each rule, the
    /// records it matched and the records it could not evaluate.
    ///
    /// # Panics
    ///
    /// Does not panic.
    #[must_use]
    pub fn evaluate(&self, records: &[S]) -> Outcomes {
        let batch = StructBatch::read(&self.places, records);
        // Every batch builds its columns from the places that bind saw, so
        // each field has a column exactly where bind saw one, of the type
        // that bind saw, with one row per record.
        self.bound
            .run(batch.rows(), &batch.columns())
            .expect("the columns of a slice of `S` match the bind")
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
