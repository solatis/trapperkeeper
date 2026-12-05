# sdk/rust/

**What**: the Rust sensor library, crate `trapperkeeper`. A pipeline's struct
type describes its fields through the unsafe trait `Fields`, and the crate
builds the engine's columns over a slice of such structs. The adapter is the
code that builds these columns, and a batch is one slice that it reads.
`BoundRules` binds a rule set once per struct type and evaluates a slice of
structs, or one struct, with it. The crate re-exports the engine types of its results, and it
depends on the engine and on nothing of the server.

**Map**:

| File             | What                                                                                                                                                                                                                                                         | When to read                                                                                                                                                                            |
| ---------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `Cargo.toml`     | the package and its dependencies                                                                                                                                                                                                                             | why the crate depends on the engine                                                                                                                                                     |
| `src/lib.rs`     | the modules, the exports, the re-exports of the engine, the feature `f16`                                                                                                                                                                                    | what a user of the crate can reach; why only the bound rule set is public                                                                                                               |
| `src/rules.rs`   | the rule set bound for a struct type, its call for a slice, and `Refused`                                                                                                                                                                                    | how a pipeline runs rules over its structs; why binding needs no records; the call for one struct; why one struct gets its batch outcome                                                |
| `src/leaf.rs`    | the leaf types, their readers, the buffers that a batch writes, and `Nullable`                                                                                                                                                                               | which field types a struct can hold; how `usize` and `bool` are read; why `Nullable` costs no copy where `Option` costs one; why a number type added to the engine needs no change here |
| `src/fields.rs`  | the trait `Fields` and the constructors of a `StructField`                                                                                                                                                                                                   | how a struct describes its fields; the safety contract of an impl                                                                                                                       |
| `src/layout.rs`  | finding the struct field of each rule field, the debug checks of each offset, and the test of the checks                                                                                                                                                     | how a rule path reaches a nested struct; which paths get no column; why a struct read as a value is refused                                                                             |
| `src/batch.rs`   | the columns over a slice of structs, and the test of the reads in place                                                                                                                                                                                      | which fields are read in place and which are written per batch                                                                                                                          |
| `src/tests.rs`   | the test struct, the property that each column reads back the values of the fields of its records, the tests of the walk, the test of `find` over a wrong impl, the test of the empty slice, and the property that a slice of one has the columns of its row | how the adapter is tested; why one struct gets its batch outcome                                                                                                                        |
| `tests/rules.rs` | rules over structs through the bound rule set, and its refusals                                                                                                                                                                                              | how the public calls are tested                                                                                                                                                         |

**Invariants**:

- A `Fields` impl promises the offset, the type and the alignment of every
  field it lists. The adapter trusts it, and only a debug build checks that
  each field lies inside the struct and is aligned.
- A number or boolean field, plain or `Nullable`, is read in place, and every
  text and every `Option` field is written once per batch.
- The adapter reads the flag byte of `Nullable` as the engine's byte mask,
  the marking in which one byte per row says whether the row has a value. A
  byte that is not zero means missing.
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
`src/leaf.rs`, which writes the impls of `LeafValue` and `InPlaceValue` for
each type, so a new number type needs no line in `src/leaf.rs`. The tests in
`src/tests.rs` need the type too: its case in `read_back`, its `TestValue`
impl, through `test_ints!` for an int, and its line in `test_record!`. A new
leaf type of another kind is an impl of `LeafValue` in `src/leaf.rs` and a field in
the test struct of `src/tests.rs`.
