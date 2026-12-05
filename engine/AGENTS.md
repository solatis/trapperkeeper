# engine/

**What**: the rule engine crate, `trapperkeeper-engine`, with the library
`trapperkeeper_engine`, which a pipeline can embed. It holds the rule model, the
tree of a rule's expression, their JSON form and the validation of a rule.
Validation checks the rule's own fields, holds its expression to a depth and a
printed length, checks its patterns, and refuses the literal `None` beside an
operator that cannot take it. The crate also parses a rule's text into the tree
and prints a tree as text. It evaluates rules: it plans a rule set into one
program, specializes the program for the column types of a schema, and runs
it over the columns of each batch, which it describes in `src/column/`. It
evaluates comparisons of numbers, booleans and texts, null tests, membership
in a list that the rule writes, substring search in a text, the search of a
list for an element, and `not`, `and` and `or`. It depends on no
server, store or HTTP code.

**Map**:

| File                   | What                                                                                                                                                                                                                                                                        | When to read                                                                                                                                                                                                              |
| ---------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `Cargo.toml`           | the package name; the dependencies and their features                                                                                                                                                                                                                       | changing a dependency; why floats parse exactly; why no UUID generator; why the package name ends in `-engine`; why regex                                                                                                 |
| `src/lib.rs`           | the modules, what the crate exports, and `number_types!`, the one list of number types                                                                                                                                                                                      | what a user of the crate can reach; why `text::Reason` and `column` are not exported at the crate root; which unstable features the crate turns on                                                                        |
| `src/expr.rs`          | the expression tree, a path segment, the type names, and the table `parts!` with the JSON key and the operands of each kind                                                                                                                                                 | the JSON key of a kind of node; the JSON pointer of a node; adding a function or a method                                                                                                                                 |
| `src/rule.rs`          | the rule and the action types                                                                                                                                                                                                                                               | the JSON form of a rule; the value of a field that JSON omits; why a rule holds the tree and no text                                                                                                                      |
| `src/limits.rs`        | the limits as constants, each with where its number came from                                                                                                                                                                                                               | how many scope tags, how long a tag; how long a rule's text may be and how deep it may nest; how deep a tree may be; the cap on token tests in one parse; why the limits are constants                                    |
| `src/validate.rs`      | `validate`, the refusal reasons and the JSON pointer of a refusal                                                                                                                                                                                                           | which fields of a rule and what of its expression are checked, and in which order; how a pattern is checked; where the literal `None` is refused; why a rule was refused; adding a check of the expression                |
| `src/plan/`            | the planner: `plan`, the program and the tree of the fields that the rules read                                                                                                                                                                                             | how a rule set becomes a program; which fields a caller hands over and in which order; see `src/plan/AGENTS.md`                                                                                                           |
| `src/exec/`            | bind and the executor: `Bound`, a run over the columns of a batch, the outcomes and the faults                                                                                                                                                                              | how a rule set runs over a batch; what a run returns; see `src/exec/AGENTS.md`                                                                                                                                            |
| `src/column/`          | the description of a column, the loops that make the bitmap of a chunk, the NaN pass, and the SIMD levels that the loops compile for                                                                                                                                        | how a column's values and its marking of "no value" are described; how a text column is described; the bitmap of a chunk; how a NaN becomes no value; which SIMD levels the loops compile for; see `src/column/AGENTS.md` |
| `src/text/`            | the parser and the printer of rule text                                                                                                                                                                                                                                     | parsing or printing rule text; a syntax error and its sentence; see `src/text/AGENTS.md`                                                                                                                                  |
| `tests/common/mod.rs`  | the strategies for any tree, for a tree that validates and for rules, and the strategy that puts an expression that validation refuses under generated nodes; the helpers that build and check the bitmap of a chunk; the texts and buffers of a text column in each layout | generating trees or rules in another test; adding a kind of node to the generated trees; checking a bitmap in another test; building a text column of any layout in a test                                                |
| `tests/batch/mod.rs`   | the fields and batches of the evaluation tests: the values of a field in each column type and layout with its marking of nulls, a batch of such fields, the batch of one of its records, and the bind and the run of a program over a batch                                 | building the columns of a batch in a test; why the module is apart from `tests/common/mod.rs`                                                                                                                             |
| `tests/tree.rs`        | the round trip and the refusals of the tree's JSON, as properties over generated trees                                                                                                                                                                                      | how the JSON form of the tree is tested                                                                                                                                                                                   |
| `tests/text.rs`        | valid and faulty rule texts, the sentence of every reason but `TooComplex`, the round trip and the limits of the parser                                                                                                                                                     | what an error says for a mistake; adding a faulty text                                                                                                                                                                    |
| `tests/model.rs`       | the defects of the fields and of the expression, the round-trip and refusal properties of a rule, the edges of the depth and the printed length, and the read-back, from JSON and from text, of deep trees that validate                                                    | how the JSON form of a rule and validation are tested; adding a refusal reason and its defect; how the limits of an expression are tested                                                                                 |
| `tests/column.rs`      | the properties of the column description, which also run under Miri nightly                                                                                                                                                                                                 | how a layout or a marking loop is tested; what runs under Miri                                                                                                                                                            |
| `tests/plan.rs`        | the properties of the field tree, the refusal of an expression the planner does not support, and the sharing of a comparison that two rules both make                                                                                                                       | how the planner is tested                                                                                                                                                                                                 |
| `tests/evaluation.rs`  | the tests of the executor that a fixture cannot express, a reference interpreter that the executor must agree with on generated rules and batches, and the property that a batch gives each record its outcome alone                                                        | how evaluation is tested                                                                                                                                                                                                  |
| `tests/conformance.rs` | the runner of the fixtures in `conformance/`, which runs each column form of each field of an entry, as a batch and as single records                                                                                                                                       | how a fixture runs; which forms an entry runs in; why the runner refuses an entry                                                                                                                                         |

**Invariants**:

- The code that stores a rule, sends it to a sensor or evaluates it assumes that
  `validate` accepted the rule. `validate` checks the id, the sample rate and
  the scope tags. It holds the expression to `MAX_DEPTH` and its printed text to
  `MAX_TEXT_LENGTH`. It refuses a pattern that the `regex` crate does not
  compile, and the literal `None` beside an ordering, an arithmetic operator or
  a minus, or after `in` and `not in`. It returns the first refusal.
- A new kind of node gets a row in the table `parts!` of `src/expr.rs`, with
  its JSON key and its operands. The compiler asks for the row but does not
  check the key. The property
  `a_node_past_the_depth_cap_is_refused_at_its_place` in `tests/model.rs`
  checks the key of every kind that has an operand.
- The library depends on serde, uuid and regex only. serde_json is a
  dependency of the tests.
- Every struct of the model and every node of the tree refuses an unknown
  JSON property.
- A new kind of node is added to the strategy `tree` in
  `tests/common/mod.rs`, so the properties of the tree cover it.
- A strategy that feeds `validate` takes its trees from `valid_expr()`. The
  JSON tests take theirs from `expr()`, which also builds trees that
  `validate` refuses.
- The engine never generates a `rule_id`.
- A new refusal reason of `validate` about a field gets a variant of `Defect`
  in `tests/model.rs`. The property `a_defect_is_refused_at_its_place` checks
  that a valid rule with this defect is refused for it, at its place. A new
  refusal reason about a node of the expression gets a property that places
  its defect under generated nodes with the strategy `around` of
  `tests/common/mod.rs`, and finds the expected place in the JSON of the rule
  with `pointer_to` of `tests/model.rs`.

**Why**:

- The rule format, the form of the tree, how validation answers and the
  limits of an expression: `doc/adr/0033-rule-format.md`.
- The rule language, its kinds of expression and the closed list of functions
  and methods, and how a pattern is checked:
  `doc/adr/0041-the-rule-language.md`.
- The scope tags, their caps and the seen-scope index:
  `doc/adr/0034-scope-tags-and-the-seen-scope-index.md`.
- The id of a rule is a version 7 UUID that the server generates, and the
  title has the `_title` form:
  `doc/adr/0020-internal-ids-and-unique-names.md`.
- The caps on the length and the nesting of a rule's text, and what the parser
  refuses and what it leaves to validation:
  `doc/adr/0042-the-parser-of-the-rule-language.md`.
- A missing value is a null, a NaN is a null, and `==` and `!=` with `None`
  test for it:
  `doc/adr/0005-one-vocabulary-for-failure-behavior.md`.
- Property, behavioral and data-driven tests are preferred:
  `doc/adr/0018-unit-integration-and-end-to-end-tests.md`.
- Column descriptions and adapters:
  `doc/adr/0036-column-descriptions-and-adapters.md`.
- The planner, bind and the executor:
  `doc/adr/0035-vectorized-evaluation-with-a-planner.md`.
- An adapter promises that the memory it describes is valid, and the core
  does not check it in a release build:
  `doc/adr/0038-one-rust-core-for-every-sdk.md`.
- The crate's directory:
  `doc/adr/0010-one-top-level-directory-per-component.md`.

**How to**: build, lint and test with the commands in the root `AGENTS.md`,
How to. `cargo test -p trapperkeeper-engine` runs this crate alone.
