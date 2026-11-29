# 0045. The SIMD level is chosen at run time

Date: 2026-11-29.

## Context

The loops over values that lie one after the other use `std::simd`
(`adr/0035`). `std::simd` picks its instructions when the code compiles, for
the target features of the function that the code inlines into, and it checks
no CPU feature at run time. A loop compiled for the default amd64 target runs
SSE2 on every CPU, also on a CPU that has AVX2.

A half-precision float shows the cost most clearly. On rustc 1.102.0-nightly
of 2026-11-25, one comparison of 64 `f16` lanes compiled for the default amd64
target holds 129 calls to `__extendhfsf2`, about one for each lane of each
operand, which widen the half-precision values to single precision one at a
time. Compiled for `x86-64-v3`, it holds `vcvtph2ps` and no call.

## Decision

Every build targets the default CPU of its architecture, and the engine
compiles each loop once per SIMD level (owner, 2026-11-29). The levels are:

- on amd64, the baseline, `x86-64-v2`, `x86-64-v3`, `x86-64-v4`, and
  `x86-64-v4` with AVX-512 FP16
- on Linux and Windows aarch64, the baseline and `fp16`
- on macOS aarch64, the baseline alone, because the default CPU of that
  target already has `fp16`.

Bind detects the highest level of the CPU once (owner, 2026-11-29). It binds
every step of the program at that level, and also the presence pass of every
field, which marks the rows where the field has a value. The run of a batch
checks no feature of the CPU. Every loop compiles at every level, so binding a
step that reads no `f16` at the highest level costs nothing at run time.

The loops use `std::simd` with 64 lanes, so one compare gives one word of the
bitmap of a chunk, the group of up to 2048 rows that a step works on. `pack` is
the loop that asks a question of each row of a chunk. The engine's macro
`levels!` reads one table and writes, for each level, its type, its test of
the CPU, and a wrapper that compiles `pack` with the level's target features.

## Rejected alternatives

We rejected `x86-64-v3` as the target of every amd64 build, because the engine
would then not run on an older amd64 CPU.

We rejected `x86-64-v2` as the target of every amd64 build, because it brings
back a target CPU in `.cargo/config.toml`, which a `RUSTFLAGS` in the shell
replaces (owner, 2026-11-29). `x86-64-v2` is a level at run time instead. On
rustc 1.102.0-nightly of 2026-11-25, its SSE4.1 and SSE4.2 cut a compare of 64
`i64` lanes from 427 instructions to 138.

We rejected a list of only the baseline and `x86-64-v3`, and a list without
the FP16 levels. Each leaves AVX-512 or the native `f16` compare unused on the
CPUs that have them (owner, 2026-11-29).

We rejected the FP16 level only for the steps that read an `f16` column,
because it needs a test per step (owner, 2026-11-29). A list search also reads
`f16` values from the elements of a list column, which a test of the step's
field types does not see.

We rejected a presence pass at the baseline, because the pass that clears the
NaN rows of every float column then runs without the wide registers (owner,
2026-11-29). We also rejected a presence pass that picks its copy on each call
from a cached level, because one choice at bind is simpler (owner,
2026-11-29).

We rejected tests that force each level the CPU has through a crate-private
override, because the owner wants no hook for tests (owner, 2026-11-29).

We rejected fearless_simd, because it has no `f16` vectors and stops at
512-bit vectors, while a loop holds 64 lanes of values up to 64 bits wide. We
rejected the `multiversion` crate, because it dispatches on every call, gives
the caller no way to make the choice, and needs a `--cfg` in `RUSTFLAGS` for
AVX-512 on Skylake-SP and Cascade Lake.

## Consequences

The engine runs on every amd64 CPU. An amd64 build holds every loop five
times, which costs compile time and binary size.

Each CI runner tests the copy that its own CPU picks, so a copy below that
level runs in no CI job. The FP16 copies run only on a runner whose CPU has
the FP16 features, and no runner is known to have them.

A `RUSTFLAGS` in the shell needs no target CPU.

Miri runs the engine's tests on Linux amd64 (`.github/workflows/miri.yml`).
Under Miri, std reports every feature that the build did not turn on as
missing, so Miri runs the baseline copy.
