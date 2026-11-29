# engine/src/column/

**What**: the module is the engine's own description of a column: the type of
its values, where they lie in the source's memory, how far apart they lie, and
how the source marks "no value". It also holds the loops that turn a marking
into the bitmap of a chunk, and the pass that clears the rows whose float is a
NaN. It also describes text columns and list columns, which share the offsets
and the fixed-width layouts of `layout.rs`. A record is a row of a list column.
The elements of all records are one column of their own, or each record is a
column of its own. The executor uses three things from here. `Column::present`
gives one bit per row saying whether the row has a value. `Instructions::pack`
runs the loop that asks a question of each row of a chunk, such as `x > 5`, and
writes one bit per answer. Both run at the SIMD level that `Program::bind`
detected, the highest that the CPU has. `Level::detect` finds that level.
`level.rs` defines a type for each level, and `with_level!` hands the code it
wraps a value of that type.

**Map**:

| File         | What                                                                                                                                                                                                                                                                                                                                                                                | When to read                                                                                                                                                                                       |
| ------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `values.rs`  | where the values lie: a run with a stride, a run of bits, the number and boolean types, the trait `Number`, and the one list of number types that writes `NumberType` and the macros `with_int!`, `with_float!` and `with_number!`                                                                                                                                                  | what a stride is; building a run from raw memory and what the adapter promises; which number and boolean types a column holds; which number types a loop can be generic over; adding a number type |
| `marking.rs` | the markings, the chunk size, the bitmap of a chunk, the loops that make it from a source bitmap and for a column without a marking, the tests of a byte mask and of a NaN, and `pack`, the loop that all of them use. `pack` reads its rows from a `Source`: one column, a `Pair` of two columns read side by side, or text rows through `TextRows` and `TextRowPair` of `text.rs` | how a source says "no value"; the bit order of a chunk's bitmap; why a NaN row has no value; adding a marking; how `pack` reads 64 rows at a time                                                  |
| `level.rs`   | the SIMD levels of the target, a type for each level, and the copy of `pack` for each level                                                                                                                                                                                                                                                                                         | which instruction sets the loops compile for; how a loop gets the copy of a level; adding a level                                                                                                  |
| `layout.rs`  | the offsets and the fixed-width layouts, generic over what their rows point into                                                                                                                                                                                                                                                                                                    | which offset types are supported; what an adapter promises about offsets; how a numpy view with a step, such as `a[::2]`, is described; adding a layout of rows                                    |
| `text.rs`    | the trait `Texts`, the layouts of a text column, `TextRows`, through which `pack` reads one text layout, `TextRowPair`, through which it reads two side by side, and `with_texts!`                                                                                                                                                                                                  | writing a loop over text; what an adapter promises about text bytes and pieces; the layout of a view; why a numpy cell loses its trailing zeros; why UTF-32 is read as units; adding a text layout |
| `list.rs`    | the trait `Lists`, the layouts of a list column, the shape of a column (its scalar type and how deep its lists nest) and the layout in which each record is a column of its own                                                                                                                                                                                                     | writing a loop over a list; which lists may overlap; lists of texts, lists of lists and masked arrays of masked arrays; adding a list layout                                                       |
| `mod.rs`     | `Column`, its kinds, the check that a marking covers as many rows as the values, `Column::present`, and the presence functions `present_from_mask` and `clear_nan`, with their `_at` forms that run at a given level                                                                                                                                                                | building a column; adding a kind of column; the rows of a chunk that have a value; why a NaN row has no value                                                                                      |

**Invariants**:

- A constructor whose caller promises something that the constructor does
  not check, such as raw memory that is readable, offsets in order or bytes
  that are UTF-8, is `unsafe` and states the promise under `# Safety`. A debug
  build checks the parts of the promise that it can check, such as order,
  bounds and UTF-8. A safe function bounds every read itself.
- Every `unsafe` block says why it is sound, and the workspace lint
  `undocumented_unsafe_blocks` fails the build otherwise.
- A loop that makes the bitmap of a chunk writes all its words, and sets no
  bit at or past the chunk's row count `rows`, because a later step counts
  and combines whole words.
- The engine owns the closed list of cases, so a public trait of this module,
  such as `Float`, is sealed.
- A layout reads each text and each element where the source holds it, and
  copies none.
- A loop over text is written against `Texts`.
- A list borrows its element column, and no description allocates.
- The element column of a list has its own marking for the elements without
  a value, and the list column's marking says which records have no list.
- The records of a column-per-record list share one shape, the scalar type
  and the depth of their lists, because a column has one type. Each record may
  have its own layout and marking, so a loop dispatches once per record.
- `Text::Utf32` is the one layout that is not UTF-8, and no function gives a
  `&str` or a `char` for it.
- The markings, the NaN pass and every comparison of the executor run
  through `pack`. A change to `pack` changes how the engine reads memory, so it is
  a case for the Miri workflow, which the root `AGENTS.md` says when an agent
  may start.
- A value of a level type exists only where `Level::detect` found the level's
  features on this CPU. Each level type has a private field, so only
  `level.rs` makes a value of it. Every wrapper of `pack` relies on this to be
  sound.
- Every helper that `pack` calls on the way to a SIMD instruction, or to the
  comparison of one row, is `#[inline(always)]`, because a helper left out of
  line compiles with the features of the default target CPU.
- A new layout or loop gets a property in `engine/tests/column.rs` that builds
  it from generated data and reads the data back. The property runs under
  Miri in the nightly workflow `miri.yml`.

**Why**:

- The description, and why no framework is a model for it:
  `doc/adr/0036-column-descriptions-and-adapters.md`.
- The adapter promises that the memory it describes is valid, and a release
  build does not validate it: `doc/adr/0038-one-rust-core-for-every-sdk.md`.
- The text layouts, the layouts that text and lists share, one trait per kind
  and no copies: `doc/adr/0036-column-descriptions-and-adapters.md`.
- The list layouts: `doc/adr/0036-column-descriptions-and-adapters.md`.
- The lists of the offset-and-size layout may lie in any order and share
  elements, so a loop cannot assume that a record's elements follow those of
  the record before it: `doc/adr/0036-column-descriptions-and-adapters.md`.
- A column per record nests to any depth and copies no value or mask, at the
  cost of one dispatch per record:
  `doc/adr/0036-column-descriptions-and-adapters.md`.
- The cells of numpy's `U` type are UTF-32, an exception to UTF-8 everywhere
  else: `doc/adr/0041-the-rule-language.md`.
- A stride is positive, every value is aligned, and the rows of a fixed-width
  layout do not overlap:
  `doc/adr/0036-column-descriptions-and-adapters.md`.
- A bitmap marks a present value with a set bit and may start at any bit, a
  byte mask marks a missing value with a byte that is not zero, and no flag
  turns either meaning around:
  `doc/adr/0036-column-descriptions-and-adapters.md`.
- The chunk of 2048 rows, and one loop per marking that makes the bitmap of a
  chunk: `doc/adr/0035-vectorized-evaluation-with-a-planner.md`.
- A set bit means present. A comparison on a row whose bit is clear gives
  unknown, the null of a boolean:
  `doc/adr/0005-one-vocabulary-for-failure-behavior.md`.
- The loops over values that lie one after the other use `std::simd`:
  `doc/adr/0035-vectorized-evaluation-with-a-planner.md`.
- Each loop compiles once per SIMD level, and bind picks the copy:
  `doc/adr/0045-simd-level-chosen-at-run-time.md`.
- A NaN is a null in every source, so every float column gets a NaN pass after
  its marking: `doc/adr/0005-one-vocabulary-for-failure-behavior.md`.

**How to**:

- `cargo test -p trapperkeeper-engine --test column` runs the properties.
- The workflow `.github/workflows/miri.yml` runs them under Miri, nightly
  and on demand. The root `AGENTS.md` says when an agent may start it.
