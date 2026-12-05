//! The Rust sensor library. A struct type describes its fields through
//! `Fields`, and the crate builds the engine's columns over a slice of such
//! structs. A struct that holds its optional numbers and booleans as
//! `Nullable` costs no copy per batch, where `Option` costs one.
