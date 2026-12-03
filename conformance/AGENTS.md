# conformance/

**What**: the language-neutral fixtures that specify how a rule evaluates a
record (ADR-0006). Each file covers one subject. Every SDK must give the
outcome that an entry expects for each of its records. Each SDK reads these
files in a test runner of its own, in the test framework of its language. The
engine's runner is `engine/tests/conformance.rs`, which `cargo test` runs.

**Map**:

| File              | What                                                                                      | When to read                                              |
| ----------------- | ----------------------------------------------------------------------------------------- | --------------------------------------------------------- |
| `numbers.json`    | comparisons of ints and floats, with literals and between two fields                      | how numbers of different types compare                    |
| `booleans.json`   | a boolean field as a condition, comparisons of booleans, and values that are no condition | what a non-boolean does as a condition                    |
| `nulls.json`      | null tests, missing keys, and fields that no record holds                                 | when a value is a null, and what a null test gives        |
| `texts.json`      | equality and ordering of texts                                                            | how texts compare, and why an ordering of texts faults    |
| `membership.json` | `in` and `not in` with a written list                                                     | what a list with `None` matches                           |
| `search.json`     | `in` and `not in` with a field on the right, over texts and lists                         | substring search, and the search of a list for an element |
| `logic.json`      | `and`, `or` and `not`, and which fault counts                                             | which operand's fault decides an `and` or an `or`         |

**Invariants**:

- A file is a JSON array of entries. An entry has three properties. `note`
  says in words what the entry pins. `rule` is a whole rule in its JSON form,
  with the expression as a tree (ADR-0033). `records` lists the records.
- A record has two properties. `values` is a JSON object with the record's
  fields. `outcome` is `"matched"`, `"not matched"` or `{"fault": "<kind>"}`,
  where the kind is `incompatible`, `unordered` or `not_boolean`. A runner
  refuses any other property.
- A key that a record leaves out is a missing value, and a missing value is a
  null, as `null` is (ADR-0005). A field that no record holds has no column.
- `5` is an int and `5.0` is a float. An int and a float are two types.
- A runner reads a number exactly: an int stays an int, and a float stays a
  float, such as with `UseNumber` in Go's `encoding/json`. A zero int is
  written `0`, because the JSON reader of the engine's tests reads `-0` as a
  float. An int that fits neither a signed nor an unsigned 64-bit int, such as
  18446744073709551616, reads as a float for the same reason.
- A field holds one type in all records of an entry, such as ints or texts.
  Its nulls do not count as a type. A runner refuses an entry whose field
  mixes types, because no column holds two types yet (ADR-0006).
- A rule that gives unknown counts as not matched. Every entry whose rule
  gives unknown on a record has a sibling entry with the negated rule, which
  shows that the record gave unknown and not false (ADR-0006).
- Each rule uses the id `00000000-0000-7000-8000-000000000000`, a sample rate
  of 1 and no scope.
- An entry that pins a difference from SQL says so in its `note` (ADR-0005).

**Why**:

- The fixtures are the specification of evaluation, and their outcomes and
  the runner's checks: ADR-0006.
- The vocabulary of null, unknown, fault and off: ADR-0005.
- The JSON form of a rule: ADR-0033.
- Single records and a batch give the same outcome: ADR-0037.
- On a host engine that runs the rules itself, such as Spark, the fixtures
  hold its outcome to the engine's outcome: ADR-0040.

**How to**: add an entry to the file of its subject. Run the fixtures with
`cargo test -p trapperkeeper-engine --test conformance`. A new kind of
expression gets a file or entries when the planner evaluates it.
