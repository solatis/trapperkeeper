//! Rules over structs through the bound rule set, the crate's public call, and
//! the rule sets that binding refuses. The crate's own tests cover renamed
//! keys, nested paths and optional and absent fields, so these tests run the
//! real engine over a small struct and do not repeat them.

use std::collections::BTreeMap;
use std::mem::offset_of;

// The tests take the result types through the crate's re-exports, as a
// pipeline does. A pipeline that builds a `Rule` in code still needs the
// engine's `parse` and `Action`.
use trapperkeeper::{
    BoundRules, Fields, Outcome, Outcomes, Refused, Rule, RuleOutcome, Segment, StructField,
    StructValue, Unsupported,
};
use trapperkeeper_engine::{Action, parse};
use uuid::Uuid;

/// The address of an order, nested in it.
#[repr(C)]
struct Address {
    city: String,
}

// SAFETY: `offset_of!` gives the offset of the field, of the type that its
// constructor names.
unsafe impl Fields for Address {
    const FIELDS: &'static [StructField] =
        &[StructField::plain::<String>("city", offset_of!(Self, city))];
}

/// An order as a pipeline might hold it. Two keys differ from the Rust names,
/// as rules written for another SDK name them.
#[repr(C)]
struct Order<'a> {
    customer_id: u64,
    total: f64,
    kind: &'a str,
    note: Option<String>,
    address: Address,
}

// SAFETY: `offset_of!` gives the offset of each field, and the constructor of
// each names the field's type.
unsafe impl<'a> Fields for Order<'a> {
    const FIELDS: &'static [StructField] = &[
        StructField::plain::<u64>("customerId", offset_of!(Self, customer_id)),
        StructField::plain::<f64>("total", offset_of!(Self, total)),
        StructField::plain::<&'a str>("type", offset_of!(Self, kind)),
        StructField::option::<String>("note", offset_of!(Self, note)),
        StructField::nested("address", offset_of!(Self, address), Address::FIELDS),
    ];
}

/// Returns an order with the given total, and fixed values elsewhere.
fn order(total: f64) -> Order<'static> {
    Order {
        customer_id: 7,
        total,
        kind: "retail",
        note: None,
        address: Address {
            city: "Lyon".to_owned(),
        },
    }
}

/// Returns the rule with the text `text` and the id `id`.
fn rule(id: u128, text: &str) -> Rule {
    Rule {
        rule_id: Uuid::from_u128(id),
        rule_title: None,
        action: Action::Observe,
        sample_rate: 1.0,
        scope: BTreeMap::new(),
        expression: parse(text).expect("the rule parses"),
    }
}

/// A bound rule set gives each record of a slice its outcome from the real
/// engine, and `evaluate_one` gives one record the outcome of its row.
#[test]
fn rules_over_a_slice_give_each_record_its_outcome() {
    let bound = BoundRules::<Order<'_>>::new(&[rule(1, "total > 10")]).expect("the rules bind");
    let orders = [order(5.0), order(12.5), order(40.0)];
    let outcomes: Outcomes = bound.evaluate(&orders);
    let rule: &RuleOutcome = &outcomes.rules()[0];
    let got = (0..orders.len())
        .map(|row| rule.outcome(row))
        .collect::<Vec<_>>();
    assert_eq!(
        got,
        [Outcome::NotMatched, Outcome::Matched, Outcome::Matched]
    );
    let one = bound.evaluate_one(&orders[1]);
    assert_eq!(one.rules()[0].outcome(0), Outcome::Matched);
}

/// Binding refuses a rule that reads a nested struct as a value, with its
/// path, and a rule that the engine cannot run, with its rule.
#[test]
fn a_rule_set_that_cannot_run_is_refused() {
    let cases = [
        (
            "nested_struct_as_value",
            rule(1, "address is None"),
            Refused::StructValue(StructValue {
                path: vec![Segment::Key("address".to_owned())],
            }),
        ),
        (
            "expression_the_engine_cannot_run",
            rule(2, "total + 1 > 2"),
            Refused::Unsupported(Unsupported {
                rule_id: Uuid::from_u128(2),
                key: "add",
            }),
        ),
    ];
    for (name, rule, refused) in cases {
        let got = BoundRules::<Order<'_>>::new(&[rule]).err();
        // `Refused` passes on the message of the error it wraps.
        let wrapped = match &refused {
            Refused::Unsupported(e) => e.to_string(),
            Refused::StructValue(e) => e.to_string(),
        };
        assert_eq!(
            got.as_ref().map(ToString::to_string),
            Some(wrapped),
            "{name}"
        );
        assert_eq!(got, Some(refused), "{name}");
    }
}
