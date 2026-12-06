//! Tests that rules run over structs through `BoundRules`, and that binding
//! refuses the rule sets that cannot run. The
//! crate's own tests check the columns of renamed keys, nested paths and
//! optional and absent fields, so these tests run the real engine over a small
//! struct and do not check those columns again.

use std::collections::BTreeMap;
use std::mem::offset_of;

// The tests take the result types through the crate's re-exports, as a
// pipeline does. A pipeline that builds a `Rule` in code still needs the
// engine's `parse` and `Action`.
use trapperkeeper::{
    BoundRules, Fields, Nullable, Outcome, Outcomes, Refused, Rule, RuleOutcome, Segment,
    StructField, StructValue, Unbindable, Unsupported,
};
use trapperkeeper_engine::{Action, parse};
use uuid::Uuid;

/// An address of an order, nested in it. `Default` lets a missing
/// `Nullable<Address>` be built with `Nullable::none`.
#[derive(Default)]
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
/// as rules written for another SDK name them. The rules read only `total`,
/// `tags`, `labels`, `address` and `shipping`, so the other fields only show
/// that a struct with a renamed key, a text and an `Option` describes its
/// fields and binds.
struct Order<'a> {
    customer_id: u64,
    total: f64,
    kind: &'a str,
    note: Option<String>,
    tags: Vec<String>,
    labels: Vec<String>,
    address: Address,
    shipping: Nullable<Address>,
}

// SAFETY: `offset_of!` gives the offset of each field, and the constructor of
// each names the field's type.
unsafe impl<'a> Fields for Order<'a> {
    const FIELDS: &'static [StructField] = &[
        StructField::plain::<u64>("customerId", offset_of!(Self, customer_id)),
        StructField::plain::<f64>("total", offset_of!(Self, total)),
        StructField::plain::<&'a str>("type", offset_of!(Self, kind)),
        StructField::option::<String>("note", offset_of!(Self, note)),
        StructField::list::<Vec<String>>("tags", offset_of!(Self, tags)),
        StructField::list::<Vec<String>>("labels", offset_of!(Self, labels)),
        StructField::nested("address", offset_of!(Self, address), Address::FIELDS),
        StructField::nullable_nested::<Address>("shipping", offset_of!(Self, shipping)),
    ];
}

/// Returns an order with the given total and tags, without a shipping
/// address, and with fixed values elsewhere.
fn order(total: f64, tags: &[&str]) -> Order<'static> {
    Order {
        customer_id: 7,
        total,
        kind: "retail",
        note: None,
        tags: tags.iter().map(|&t| t.to_owned()).collect(),
        labels: Vec::new(),
        address: Address {
            city: "Lyon".to_owned(),
        },
        shipping: Nullable::none(),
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

/// The real engine gives each record of a slice its outcome through the bound
/// rule set. `evaluate_one` gives one record the outcome that its row gets in
/// the slice.
#[test]
fn rules_over_a_slice_give_each_record_its_outcome() {
    let bound = BoundRules::<Order<'_>>::new(&[rule(1, "total > 10")]).expect("the rules bind");
    let orders = [order(5.0, &[]), order(12.5, &[]), order(40.0, &[])];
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

/// The real engine searches a list field of a struct through the bound rule
/// set.
#[test]
fn a_rule_searches_a_list_field() {
    let bound =
        BoundRules::<Order<'_>>::new(&[rule(1, r#""vip" in tags"#)]).expect("the rules bind");
    let orders = [
        order(1.0, &[]),
        order(1.0, &["vip"]),
        order(1.0, &["new", "vip"]),
    ];
    let outcomes = bound.evaluate(&orders);
    let got = (0..orders.len())
        .map(|row| outcomes.rules()[0].outcome(row))
        .collect::<Vec<_>>();
    assert_eq!(
        got,
        [Outcome::NotMatched, Outcome::Matched, Outcome::Matched]
    );
}

/// The real engine reads a field under a missing `Nullable` struct through the
/// bound rule set as missing, so a comparison with it does not match.
#[test]
fn a_rule_reads_a_field_under_a_missing_struct() {
    let bound = BoundRules::<Order<'_>>::new(&[rule(1, r#"shipping.city == "Lyon""#)])
        .expect("the rules bind");
    let shipped = Order {
        shipping: Nullable::some(Address {
            city: "Lyon".to_owned(),
        }),
        ..order(1.0, &[])
    };
    // The missing address holds "Lyon" as its filler, so an adapter that read
    // the filler as a value would match this order.
    let not_shipped = Order {
        shipping: Nullable::none_with(Address {
            city: "Lyon".to_owned(),
        }),
        ..order(1.0, &[])
    };
    let orders = [shipped, not_shipped];
    let outcomes = bound.evaluate(&orders);
    let got = (0..orders.len())
        .map(|row| outcomes.rules()[0].outcome(row))
        .collect::<Vec<_>>();
    assert_eq!(got, [Outcome::Matched, Outcome::NotMatched]);
}

/// Binding refuses a rule that reads a nested struct as a value, and the error
/// names the struct's path. Binding refuses a rule that the engine cannot
/// run, and the error names the rule. Binding refuses a rule that compares or
/// searches two fields whose types the engine cannot handle, and the error
/// names the paths of both fields.
#[test]
fn a_rule_set_that_cannot_run_is_refused() {
    let tags = || vec![Segment::Key("tags".to_owned())];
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
            // The planner has no step for arithmetic yet, and its refusal
            // names the expression by its JSON key, `add` for `+`.
            rule(2, "total + 1 > 2"),
            Refused::Unsupported(Unsupported {
                rule_id: Uuid::from_u128(2),
                key: "add",
            }),
        ),
        (
            "list_as_its_own_needle",
            // The rule searches `tags` for itself, so both paths are `tags`.
            rule(3, "tags in tags"),
            Refused::Unbindable(Unbindable {
                left: tags(),
                right: tags(),
            }),
        ),
        (
            "two_lists_compared",
            // Bind names the left operand of the comparison first.
            rule(4, "tags == labels"),
            Refused::Unbindable(Unbindable {
                left: tags(),
                right: vec![Segment::Key("labels".to_owned())],
            }),
        ),
    ];
    for (name, rule, refused) in cases {
        let got = BoundRules::<Order<'_>>::new(&[rule]).err();
        assert_eq!(got, Some(refused), "{name}");
    }
}
