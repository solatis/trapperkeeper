//! The rule engine. It holds the rule and the tree of its expression with
//! their JSON form, parses and prints a rule's text, and validates a rule. It
//! also evaluates rules:
//!
//! - `plan` turns a rule set into a program, a flat list of steps.
//! - `exec` specializes the program for the column types of a schema and runs
//!   it over the columns of each batch.
//! - `column` describes those columns.

// The half-precision float of numpy and pandas columns is nightly's `f16`,
// and ADR-0036 names this feature, as ADR-0009 asks.
#![feature(f16)]
// The loops over values that lie one after the other use `std::simd`, and
// ADR-0035 names this feature.
#![feature(portable_simd)]

// The crate root exports nothing of `column`, because its names, such as
// `Strided`, are general and read better as `column::Strided`.
pub mod column;
pub mod exec;
pub mod expr;
pub mod limits;
pub mod plan;
pub mod rule;
pub mod text;
pub mod validate;

pub use expr::{Expr, Segment, TypeName};
pub use rule::{Action, Rule};
// `text::Reason` stays in its module, because `validate::Reason` has that
// name here.
pub use text::{SyntaxError, parse};
pub use validate::{Error, Reason, validate};
