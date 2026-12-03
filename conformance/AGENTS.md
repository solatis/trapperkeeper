# conformance/

**What**: the language-neutral fixtures that specify how a rule evaluates a
record (ADR-0006). Each file covers one subject. Every SDK must give the
outcome that an entry expects for each of its records. Each SDK reads these
files in a test runner of its own, in the test framework of its language. The
engine is the Rust core that serves every SDK (ADR-0038), and its runner is
`engine/tests/conformance.rs`, which `cargo test` runs.

The fixtures use the words of ADR-0005, and the invariants below say what
each word means in a fixture.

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
- A file puts each record and each property of a rule on one line of its
  own, so that a reader sees an entry's records as a table. A JSON formatter
  such as prettier spreads them over many lines, and no formatter runs on
  these files.
- A record has two properties. `values` is a JSON object with the record's
  fields. `outcome` is `"matched"`, `"not matched"` or `{"fault": "<kind>"}`,
  where the kind is one of the three faults of ADR-0005. A runner fails on any
  other property.
- A null is a value that is not there. A comparison with a null is unknown,
  and a rule whose result is unknown does not match. A fault means that the
  rule cannot be evaluated on a record, and the record's outcome names it:
  - `incompatible`: `in` with a value it cannot search, such as `5 in "abc"`.
  - `unordered`: an ordering with a value that is no number, such as `x < 1`
    where `x` holds a text.
  - `not_boolean`: a value that is no boolean used as a condition.
- A key that a record leaves out is a missing value, and a missing value is a
  null, as `null` is (ADR-0005). A field that no record holds has no column,
  and a rule that reads it reads a null on every record. A field is a path of
  keys, so `{"field": ["a", "b"]}` reads `b` inside the object `a`.
- The expression is the tree of ADR-0033: each node is an object whose one key
  names its kind, such as `{"int": 5}`, except the literal `None`, which is
  the bare string `"none"`.
- The engine reads each field of a batch of records as a column. A column
  form is one way to store that column. It has a type, such as `u8` or `f16`,
  a layout, such as Arrow string views, and a marking, the bitmap or byte mask
  that says which records have no value.
- An entry declares no column types. A runner builds every column form that
  holds the values of a field, such as each int type from `u8` up for the
  values 0 and 255, and runs the records in each form, as one batch and one by
  one. A field whose every value is null runs in every scalar type.
- `5` is an int and `5.0` is a float. An int and a float are two types of
  column, although a rule compares them as numbers.
- A runner reads a number exactly: an int stays an int, and a float stays a
  float, such as with `UseNumber` in Go's `encoding/json`. A zero int is
  written `0`, because the JSON reader of the engine's tests reads `-0` as a
  float. An int that fits neither a signed nor an unsigned 64-bit int, such as
  18446744073709551616, reads as a float for the same reason. These limits
  are those of the engine's JSON reader, and the runner of an SDK has the
  limits of its own reader.
- A field holds one type in all records of an entry, such as ints or texts.
  Its nulls do not count as a type. A runner refuses an entry whose field
  mixes types, because no column holds two types yet (ADR-0006).
- A rule that gives unknown counts as not matched, so the outcome alone does
  not tell unknown from false. Every entry whose rule gives unknown on a
  record has a sibling entry with the negated rule, the next entry in the
  file. The negation
  of false matches, and the negation of unknown does not (ADR-0006).
- Each rule uses the id `00000000-0000-7000-8000-000000000000`, the action
  `observe`, no sample rate, which means a rate of 1, and no scope. The JSON
  form of a rule needs an id and an action, and neither changes the outcome. A
  sample rate and a scope decide whether a sensor applies a rule at all, so a
  runner refuses a rate below 1 and any scope tag.
- An entry that pins a difference from SQL says so in its `note` (ADR-0005).

**Why**:

- Why the fixtures specify evaluation, which outcomes a record can have and
  what the runner checks: ADR-0006.
- The vocabulary of null, unknown, fault and off: ADR-0005.
- The JSON form of a rule: ADR-0033.
- Single records and a batch give the same outcome: ADR-0037.
- On a host engine that runs the rules itself, such as Spark, the fixtures
  hold its outcome to the engine's outcome: ADR-0040.

**How to**: add an entry to the file of its subject. Run the fixtures with
`cargo test -p trapperkeeper-engine --test conformance`. A new kind of
expression gets a file or entries when the planner evaluates it.
