//! The Rust sensor library. A struct type describes its fields through
//! `Fields`, and the crate builds the engine's columns over a slice of such
//! structs. `BoundRules` binds a rule set once per struct type and evaluates a
//! slice of structs, or one struct. Hold an optional number, boolean or
//! nested struct as `Nullable`: the crate then reads its numbers and booleans
//! where they lie. An `Option` costs a copy each time the crate reads a slice.

// A struct can hold half-precision floats as nightly's `f16`, and ADR-0046
// names this feature, as ADR-0009 asks.
#![feature(f16)]

mod batch;
mod fields;
mod layout;
mod leaf;
mod rules;
#[cfg(test)]
mod tests;

pub use fields::{Fields, StructField};
pub use layout::StructValue;
pub use leaf::{InPlaceValue, LeafValue, ListValue, Nullable};
pub use rules::{BoundRules, Refused, Unbindable};
// A pipeline reads the outcomes and the errors of a bound rule set without
// naming the engine crate.
pub use trapperkeeper_engine::exec::{Fault, Outcome, Outcomes, RuleOutcome};
pub use trapperkeeper_engine::plan::Unsupported;
pub use trapperkeeper_engine::{Rule, Segment};
