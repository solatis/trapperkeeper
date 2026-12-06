# 0046. The Rust struct adapter

Date: 2026-12-06.

## Context

A Rust pipeline holds its records as a slice of structs. The engine reads
columns (`adr/0036`), and an adapter builds them over the memory of a source.
Rust fixes the layout of a number and of a `bool`, but it fixes no layout for
`String`, `&str` or `Option<T>`. An adapter promises that the memory it
describes is valid, and a debug build checks the parts of that promise that it
can check (`adr/0038`).

## Decision

The adapter lives in the crate `trapperkeeper` in `sdk/rust/`, a member of the
workspace that depends on the engine (owner, 2026-12-05). The sensor code of a
later milestone goes into the same crate.

A struct type lists its fields through the unsafe trait `Fields`. Each entry
gives the key that rules use for the field, its byte offset from
`core::mem::offset_of!` and its Rust type (owner, 2026-12-05). The key may
differ from the Rust field name, because a rule written for another SDK names
a field such as `customerId`, and a Rust keyword such as `type` cannot be a
field name. A later derive macro sets the key to the Rust name unless
`#[trapperkeeper(rename = "...")]` gives another (owner, 2026-12-05).

The entry names the field's type as a type parameter, such as
`StructField::plain::<u64>`, and each type that a field can hold implements a
sealed trait whose constant holds its size, its alignment and the functions
that read it. An impl then promises, for each field, that the field at its
offset has type `T`. The compiler writes one reader per type, so the adapter
reads each field as its own type and needs no table from a tag to a type.

The contract requires every listed field to be aligned for its type, because
the engine requires every value to be aligned (`adr/0036`). A
`#[repr(packed)]` struct can therefore implement the trait only when each
field it lists has an alignment of 1. A debug build
checks, for each field that the rules read, that the field lies inside the
struct and that its offset and the struct's alignment suit its type. A wrong
offset that stays aligned passes every check of `Strided::from_raw`, which
cannot see the size of the struct.

A field holds an int of 8 to 64 bits, signed or unsigned, `isize`, `usize`,
`f16`, `f32`, `f64`, `bool`, `String` or `&str`, an `Option` of each of these,
or a nested struct (owner, 2026-12-05). A field may also hold a list of one of
these leaf types `T` as `Vec<T>` or `&[T]`, and either form as an `Option` of
the list or with `Option<T>` elements (owner, 2026-12-06). The crate turns on the unstable
feature `f16` for the half-precision float, as `adr/0009` asks (owner,
2026-12-05). The adapter reads `isize` and `usize` in place as the int of the
same width, which is `i64` and `u64` where pointers have 64 bits (owner,
2026-12-05). It reads a `bool` in place as a byte column, which the engine
reads as "not zero is true".

Numbers and booleans are read in place, a stride of the struct's size apart.
For a `String` or `&str` field, the adapter writes a pointer and a length per
record once per batch, and the text's bytes stay where they are. It copies an
`Option` field once per batch into an array, with a byte mask that marks each
`None`. The adapter writes copied numbers one after the other, each at its
own size, into a buffer of 64-bit words. Such a buffer is aligned for every
number type, so one function writes any number type.

The adapter copies the elements of every list of a batch into one buffer, end
to end, with one offset per record, and builds an offsets list column over it
(owner, 2026-12-06). The engine evaluates a batch in chunks of `CHUNK_ROWS`
rows (`adr/0035`), and a search such as `"vip" in tags` then prepares its
comparison with `"vip"` once per chunk, where a column per record would
prepare it once per record. The offsets are `u64`. The adapter sums the list
lengths with checked arithmetic, because records can borrow one slice many
times, so the element count is not bounded by memory.

The crate also offers `Nullable<T>`, `#[repr(C)] { missing: u8, value: T }`,
for a number or a boolean that may be missing. The adapter reads its flag
byte as the engine's byte mask, where a byte that is not zero means no value,
so it reads a `Nullable` field in place. The docs recommend `Nullable` over
`Option` for that reason (owner, 2026-12-05). `Nullable` offers `some`,
`none`, `none_with`, `get` and `as_ref`, and no conversion from or to
`Option`, because no pipeline asks for one yet.

A nested struct may be missing as a `Nullable<S>` (owner, 2026-12-06), with
the same `Nullable` type as a number, so a user learns one wrapper for one
idea. A missing `Nullable<S>` still holds a valid `S`, because the adapter
reads the fields under it where they lie. A struct without `Default` builds a
missing value with `none_with(filler)`, and two missing values compare equal
whatever their fillers hold (owner, 2026-12-06). The adapter reads the
numbers and booleans under a `Nullable` struct in place and marks them
missing where the struct's flag is set. A field under one flag takes the flag
bytes of the records, read where they lie, as its byte mask. A field
under two or more flags, such as a `Nullable` number in a `Nullable` struct,
gets a byte mask that the batch writes as the OR of the flags (owner,
2026-12-06).

A nested struct may also be missing as an `Option<S>` (owner, 2026-12-06).
Rust fixes no offset of the `S` inside an `Option<S>`, so the adapter finds the
`S` of each record through `Option::as_ref`. It copies each field that the
rules read under the `Option` each time it reads a slice of structs, and a
field is missing where any struct between the record and the field is
missing. For each such field, the adapter finds per record the address of the
struct that holds the field, through every `Nullable` and `Option` struct
above it. Fields under one `Option` struct do not share these addresses, so a
rule set that reads k such fields finds them k times per record. Sharing them
would need a cache of the addresses keyed by the path to the `Option` struct,
and the adapter keeps no such cache (owner, 2026-12-06).

A rule path through nested structs reaches a field by adding the offsets
along the path. The adapter walks the rule set's field tree from its root
beside the struct's list of fields, so a shared prefix such as `user` in
`user.name` and `user.age` is looked up once (`adr/0035`). The walk gives the
offset and the type of each field that the rules read, once per struct type.
The adapter keeps these offsets and types under the struct's type, so the
offsets found for one struct type cannot read a slice of another.

A rule that reads a nested struct itself as a value is refused, with the path
in the error, because the engine has no column type for an object (owner,
2026-12-05). A path whose key the struct lacks, a path that runs past a
number, a text or a `Nullable`, and a path with an index segment get no
column. The engine then reads that field as missing on every record, because a
value that is not there is a null (`adr/0005`). An index below a list field,
such as `tags[0]`, gets no column either, so it reads as missing (owner,
2026-12-06).

The engine's bind refuses some pairs of fields, such as two list fields under
`==`, and names the two fields by their numbers. The crate turns the numbers
into the paths of the two fields and refuses the rule set with a case of its
own, `Refused::Unbindable`, because a rule set from the server can hold such a
rule. A pipeline's author can find a path in the rule set, and a field number
means nothing to them (owner, 2026-12-06).

The column builder is private to the crate, because no planned caller outside
the crate needs the columns (owner, 2026-12-05). The SDK's tests do not run
under Miri, because Miri is already slow and times out (owner, 2026-12-05).

The engine builds a number column of any of its number types through one
constructor, `Column::numbers`. The engine's macro `number_types!` hands its
list of number types to another macro, and both the engine's number code and
the SDK's impls for each number type are written from it. A number type added
to the engine then reaches the SDK with no change in the SDK.

## Rejected alternatives

We rejected a module of the engine crate for the adapter, because the engine
stays the core that every SDK embeds, and the sensor code does not belong
there (owner, 2026-12-05).

We rejected a safe trait of accessor functions, because it copies every field
of every record per batch (owner, 2026-12-05).

We rejected keys that are always the Rust field names (owner, 2026-12-05).

A leaf type is the type of a field with no fields of its own. We rejected an
enum with one case per leaf type and a macro that turns each case into its
Rust type. Code that reads numbers would then compile once for
each case, also for the text types, and it does not compile for a text type.
So each use would need a match of its own over the cases.

We rejected reading `String` through its private layout, because Rust does
not promise that layout.

We rejected `Option` alone, because the fast path would copy, and `Nullable`
alone, because a struct that holds `Option` today could not describe the field
(owner, 2026-12-05).

We rejected a null column for a rule that reads a nested struct as a value,
because `user is None` would then be true where another SDK answers false
(owner, 2026-12-05).

We rejected an error for a path that the struct does not have, because a
record without the field is an ordinary case of a schema that varies.

We rejected a separate `NullableStruct` wrapper, because a user would then
learn two wrappers for one idea (owner, 2026-12-06). We rejected `MaybeUninit`
inside `Nullable`, because the adapter would read uninitialized memory under a
missing struct. We rejected a written mask for every field under a `Nullable`
struct, because it writes a byte per record where one flag column read in
place serves (owner, 2026-12-06).

We rejected a public column builder (owner, 2026-12-05), and running the SDK's
tests under Miri (owner, 2026-12-05).

We rejected a second list of number types in the SDK, because a number type
added to the engine would be missing in the SDK until someone added it there
too. We also rejected one impl for every type that implements the engine's
`Number`, because Rust then refuses the impls for `bool`, `String` and `&str`
beside it. `Number` belongs to another crate, which could implement it for
those types later.

We rejected a column per record for a list field, the engine's
`List::PerRecord`, because the engine's search then builds the test of a
literal once per record.

We rejected a column of the indexed element for a path such as `tags[0]`,
because the meaning of an index path needs language-neutral fixtures first,
and the conformance runner refuses index paths.

We rejected one buffer per number type for the copies. The buffer would be an
enum with a case for each of the engine's eleven number types, and every match
over it would list the types again.

## Consequences

Until the derive macro exists, a user writes an `unsafe impl` of `Fields` by
hand, and a wrong offset is undefined behavior in a release build.

A user who keeps `Option` pays one copy per such field per batch. A source
for Rust that holds columns, as a dataframe does, would avoid every copy, and
it is out of scope, because the owner does not expect Rust to become a major
target (owner, 2026-12-05).

A typo in a rule's path reads as null with no warning.

A struct cannot yet describe a list of lists, a list of structs, an `i128` or
a `char`.

The adapter finds the struct that holds a field under an `Option` struct once
per record for each such field, so a rule set that reads k fields under one
`Option` struct does that work k times per record.

Every list field costs one copy of its elements per batch, also where a rule
only tests the list with `is None`.

A rule such as `tags[0] == "vip"` is false or unknown on every record.

The SDK crate turns on a second unstable feature beside the engine's.

The adapter's offset arithmetic is checked by debug assertions and by property
tests only, and not under Miri.
