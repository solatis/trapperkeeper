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

/// Hands the engine's list of number types to the macro `$callback`. Each
/// int entry has the type, the name of its case of `Ints` and whether it is
/// signed, such as `i8 => I8, true;`. Each float entry has the type and the
/// name of its case of `Floats`, such as `f16 => F16;`. The engine writes its
/// number code from the list, and an SDK writes its impls for each number
/// type from it, so a type added here reaches both.
#[macro_export]
macro_rules! number_types {
    ($callback:ident) => {
        $callback! {
            // A callback that writes macros of its own needs a `$` token for
            // their variables, and a `$` that it typed itself would refer to
            // its own variables. So the list starts with one.
            ($)
            ints {
                i8 => I8, true;
                i16 => I16, true;
                i32 => I32, true;
                i64 => I64, true;
                u8 => U8, false;
                u16 => U16, false;
                u32 => U32, false;
                u64 => U64, false;
            }
            floats {
                f16 => F16;
                f32 => F32;
                f64 => F64;
            }
        }
    };
}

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
