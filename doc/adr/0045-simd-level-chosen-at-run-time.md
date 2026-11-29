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

- on amd64, the baseline, `x86-64-v3`, `x86-64-v4`, and `x86-64-v4` with
  AVX-512 FP16;
- on Linux and Windows aarch64, the baseline and `fp16`;
- on macOS aarch64, the baseline alone, because the build already turns on
  `fp16` there.

Bind detects the highest level of the CPU once, and binds every step and the
presence pass of every field at that level (owner, 2026-11-29). The run of a
batch checks no feature of the CPU. A step that reads no `f16` gains nothing
from a lower level, because every loop compiles at every level anyway.

The loops stay on `std::simd` with 64 lanes, so one compare still gives one
word of a chunk's bitmap. A macro of the engine writes, from one table, the
type of each level, its wrapper of `pack` with the level's target features,
and its test of the CPU.

## Rejected alternatives

`x86-64-v3` as the target of every amd64 build, because the engine would not
run on an older amd64 CPU.

The baseline and `x86-64-v3` alone, and the list of levels without the FP16
copies, because they leave AVX-512 or the native `f16` compare unused on the
CPUs that have them (owner, 2026-11-29).

The FP16 level only for the steps that read an `f16` column, because it needs
a test per step and misses a list of `f16` elements (owner, 2026-11-29).

The presence pass at the baseline, or dispatched on each call from a cached
level, because the NaN pass of every float column then runs without the wide
registers (owner, 2026-11-29).

Tests that force each level the CPU has, through a crate-private override,
because the owner wants no test hook (owner, 2026-11-29).

fearless_simd, because it has no `f16` vectors and stops at 512-bit vectors.
The `multiversion` crate, because it dispatches on every call, gives the
caller no way to make the choice, and needs a `--cfg` in `RUSTFLAGS` for
AVX-512 on Skylake-SP and Cascade Lake.

## Consequences

The engine runs on every amd64 CPU. An amd64 build holds every loop four
times, which costs compile time and binary size.

Each CI runner tests the copy that its own CPU picks. The baseline copy, and
likely the FP16 copies, run in no CI job.

A `RUSTFLAGS` in the shell needs no target CPU.

Miri runs the engine's tests on Linux amd64 (`.github/workflows/miri.yml`).
Under Miri, std reports every feature that the build did not turn on as
missing, so Miri runs the baseline copy.
