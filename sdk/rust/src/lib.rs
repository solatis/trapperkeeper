//! The Rust sensor library. A struct type describes its fields through
//! `Fields`, and the crate builds the engine's columns over a slice of such
//! structs. A struct that holds its optional numbers and booleans as
//! `Nullable` costs no copy each time the crate reads a slice, where `Option`
//! costs one.

// A struct can hold half-precision floats as nightly's `f16`, and ADR-0046
// names this feature, as ADR-0009 asks.
#![feature(f16)]

mod batch;
mod fields;
mod layout;
mod leaf;
#[cfg(test)]
mod tests;

pub use fields::{Fields, StructField};
pub use leaf::{InPlaceValue, LeafValue, Nullable};
