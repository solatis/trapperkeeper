# sdk/rust/

**What**: the Rust sensor library, crate `trapperkeeper`. A pipeline's struct
type describes its fields through the unsafe trait `Fields`, and the crate
builds the engine's columns over a slice of such structs. The adapter is the
code that builds these columns, and a batch is one slice that it reads.
`BoundRules` binds a rule set once per struct type and evaluates a slice of
structs, or one struct, with it. The crate re-exports the engine types that
its results use, and it depends on the engine and on nothing of the server.

**Map**:

| File             | What                                                                                                                                                                                                                                                                                                              | When to read                                                                                                                                                                                                                                                        |
| ---------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `Cargo.toml`     | the package and its dependencies                                                                                                                                                                                                                                                                                  | why the crate depends on the engine                                                                                                                                                                                                                                 |
| `src/lib.rs`     | the modules, the exports, the re-exports of the engine, the feature `f16`                                                                                                                                                                                                                                         | what a user of the crate can reach; why the crate re-exports engine types                                                                                                                                                                                           |
| `src/rules.rs`   | the rule set bound for a struct type, its call for a slice, and `Refused`                                                                                                                                                                                                                                         | how a pipeline runs rules over its structs; why binding needs no records; the call for one struct; which rule sets binding refuses                                                                                                                                  |
| `src/leaf.rs`    | the leaf types and their readers, the list types and the copy of their elements, the buffers that a batch writes, `Nullable`, and the test of the size check of `Words::write`                                                                                                                                    | which field types a struct can hold; how `usize` and `bool` are read; why `Nullable` costs no copy where `Option` costs one; why a number type added to the engine needs no change here; how a list field is copied; why a missing `Nullable` struct holds a filler |
| `src/fields.rs`  | the trait `Fields` and the constructors of a `StructField`                                                                                                                                                                                                                                                        | how a struct describes its fields; the safety contract of an impl                                                                                                                                                                                                   |
| `src/layout.rs`  | finding the struct field of each rule field, the debug checks of each offset, and the test of the checks                                                                                                                                                                                                          | how a rule path reaches a nested struct; how a path passes a `Nullable` or an `Option` struct; which paths get no column; why a struct read as a value is refused                                                                                                   |
| `src/batch.rs`   | the columns over a slice of structs, and the tests of the reads in place and of the masks                                                                                                                                                                                                                         | which fields are read in place and which are written per batch; why the columns are built inside a closure                                                                                                                                                          |
| `src/tests.rs`   | the test struct, the property that each column holds the value of each record's field, also over a slice of one record, the property that a slice field reads as the `Vec` it borrows, the tests of how a rule path finds its struct field, the test of `find` over a wrong impl, and the test of the empty slice | how the adapter is tested; why one struct gets the outcome it gets inside a batch; the list fields of each form, and the property that a slice field reads as the `Vec` it borrows; the test structs under `Nullable` and `Option`                                  |
| `tests/rules.rs` | rules over structs through the bound rule set, and its refusals                                                                                                                                                                                                                                                   | how the public calls are tested                                                                                                                                                                                                                                     |

**Invariants**:

- A `Fields` impl promises the offset, the type and the alignment of every
  field it lists. The adapter trusts it, and only a debug build checks that
  each field lies inside the struct and is aligned.
- A number or boolean field, plain or `Nullable`, is read in place where no
  `Option` struct lies above it, also under a `Nullable` struct. Every text
  and every `Option` field, and every field under an `Option` struct, is
  written once per batch. Every list field is copied once per batch, with the
  elements of all records end to end in one buffer.
- The adapter reads the flag byte of `Nullable` as the engine's byte mask,
  the marking in which one byte per row says whether the row has a value. A
  byte that is not zero means missing. A field under `Nullable` structs gets
  the OR of their flags and its own where it has more than one.
- `BoundRules::new` expects rules that `validate` accepted, as the engine's
  planner does. A rule that `validate` refuses may panic in the planner.

**Why**:

- The adapter, its trait and its field types: ADR-0046.
- Column descriptions and adapters: ADR-0036. An adapter promises its memory:
  ADR-0038.
- The call for one record wraps the batch call: ADR-0037.

**How to**: build, lint and test with the commands in the root `AGENTS.md`.
`cargo test -p trapperkeeper` runs this crate alone. The engine's macro
`number_types!` hands its list of number types to `engine_numbers!` in
`src/leaf.rs`, which writes the impls of `LeafValue`, `CopyLeaves`,
`InPlaceValue` and `ListValue` for each type, so a new number type needs no
line in `src/leaf.rs`. The tests in `src/tests.rs` need the type too: its case
in `read_back`, its `TestValue` impl, through `test_ints!` for an int, and its
line in `test_record!`. To add a leaf type that is no number, implement
`sealed::Sealed`, `LeafValue` and `CopyLeaves` for it in `src/leaf.rs` and
call `list_values!` for it. Where the adapter reads the type in place, as it
reads `bool`, also write a reader in place and an impl of `InPlaceValue`. In
`src/tests.rs`, write its `TestValue` impl, its case in `read_back` where its
column has a layout of its own, and a line in `test_record!` with its plain,
`Option` and four list fields.
