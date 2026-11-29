//! The SIMD levels of the CPU, and the copy of `pack` that is compiled for
//! each.
//!
//! A build targets the default CPU of its architecture. Each level above that
//! baseline adds target features that newer CPUs have. `pack` and every
//! helper it calls inline into one wrapper per level, and the wrapper is
//! compiled with the features of its level. `Program::bind` detects the level
//! once, so the run of a batch tests no feature of the CPU.

use super::marking::{Present, Source, Test, pack};

/// Implemented by one zero-sized type per SIMD level. Holding a value of such
/// a type proves that this CPU has the level's features, and only
/// `Level::detect` makes one.
// `Send` and `Sync` let a boxed loop that holds the value be shared between
// threads, and `'static` lets `Bound` keep that loop, which borrows nothing.
pub(crate) trait Instructions: Copy + Send + Sync + 'static {
    /// Runs `pack` as it is compiled for this level.
    fn pack<S: Source, X: Test<S>>(
        self,
        source: S,
        start: usize,
        rows: usize,
        out: &mut Present,
        test: &X,
    );
}

/// Returns the place in `Level` of the highest level that the CPU runs. Entry
/// `i` of `has_row` says whether the CPU has the features that row `i` of the
/// table adds. Place 0 is the baseline.
fn highest_level(has_row: &[bool]) -> usize {
    // A level has the features of every row before it, so a row that holds
    // after a missing one does not count.
    has_row.iter().take_while(|&&has| has).count()
}

/// Writes the levels of the target from a table of rows grouped by
/// architecture. A group names the macro of `std::arch` that detects a
/// feature there, and each of its rows names a level above the baseline and
/// the features that the level adds to the row before it.
macro_rules! levels {
    // Writes the wrapper of each row of one group. The list in brackets holds
    // the features of the rows before it in the group, which the wrapper
    // enables too.
    (@wrappers #[$cfg:meta] [$($before:tt)*]) => {};
    (
        @wrappers #[$cfg:meta] [$($before:tt)*]
        $level:ident: [$($feature:tt),*];
        $($rest:tt)*
    ) => {
        #[$cfg]
        impl $level {
            /// Runs `pack` compiled with the features of this level.
            $(#[target_feature(enable = $before)])*
            $(#[target_feature(enable = $feature)])*
            fn pack_with_features<S: Source, X: Test<S>>(
                source: S,
                start: usize,
                rows: usize,
                out: &mut Present,
                test: &X,
            ) {
                pack(source, start, rows, out, test);
            }
        }
        levels!(@wrappers #[$cfg] [$($before)* $($feature)*] $($rest)*);
    };
    (
        // The table starts with a `$` token, and the `with_level!` written
        // below uses it for its own variables. A `$` typed in this body would
        // refer to the variables of `levels!` instead.
        $d:tt
        $(
            #[$cfg:meta]
            $detect:ident {
                // Each feature is a string token of its own, because
                // `is_x86_feature_detected!` accepts only a literal name. The
                // same tokens write the `#[target_feature]` of the wrapper.
                $($level:ident: [$($feature:tt),*];)*
            }
        )*
    ) => {
        // The macro writes, from the table, every item that must agree about
        // a level. A level has the features of its own row and of every row
        // before it in its group.
        //
        // 1. It writes the type of each level, `Baseline` first. Each type
        //    has a private field, so no code outside this module makes a
        //    value of it.
        // 2. It writes the `Instructions` impl of each type. The baseline
        //    runs `pack` as the build compiled it, and every other level runs
        //    its wrapper. The baseline has no row and no wrapper, because
        //    `#[target_feature(enable = "")]` does not compile.
        // 3. It writes the wrapper of each level above the baseline, with one
        //    `#[target_feature]` per feature of the level, so the inlined
        //    `pack` is compiled with those features.
        // 4. It writes the enum `Level`, whose variants hold the values of the
        //    types, and `with_level!`, which matches on it.
        // 5. It writes `Level::detect`, which tests the features of each row
        //    at run time and makes the value of the level that
        //    `highest_level` picks.

        // 1. the types
        /// Runs on every CPU of the target, with the features of the target's
        /// default CPU only.
        #[derive(Debug, Clone, Copy)]
        pub(crate) struct Baseline(());

        $($(
            #[$cfg]
            #[derive(Debug, Clone, Copy)]
            pub(crate) struct $level(());
        )*)*

        // 2. the impls
        impl Instructions for Baseline {
            #[inline(always)]
            fn pack<S: Source, X: Test<S>>(
                self,
                source: S,
                start: usize,
                rows: usize,
                out: &mut Present,
                test: &X,
            ) {
                pack(source, start, rows, out, test);
            }
        }

        $($(
            #[$cfg]
            impl Instructions for $level {
                #[inline(always)]
                fn pack<S: Source, X: Test<S>>(
                    self,
                    source: S,
                    start: usize,
                    rows: usize,
                    out: &mut Present,
                    test: &X,
                ) {
                    // SAFETY: `self` exists only because `Level::detect`
                    // found every feature of the level on this CPU.
                    unsafe { Self::pack_with_features(source, start, rows, out, test) }
                }
            }
        )*)*

        // 3. the wrappers
        $(levels!(@wrappers #[$cfg] [] $($level: [$($feature),*];)*);)*

        // 4. the enum and `with_level!`
        /// The SIMD level that `Level::detect` found, holding the value of that
        /// level's type.
        #[derive(Debug, Clone, Copy)]
        pub(crate) enum Level {
            Baseline(Baseline),
            $($(
                #[$cfg]
                $level($level),
            )*)*
        }

        /// Turns a `Level`, which is known only at run time, into the value
        /// of a level type. `with_level!(level, |l| body)` expands to a
        /// `match` with one arm per level, and each arm compiles `body` with
        /// `l` bound to that level's value. A loop that is generic over
        /// `Instructions` thus gets one compiled copy per level.
        // `column/mod.rs` re-exports `Level`, so the arms name it by that path
        // from any module.
        macro_rules! with_level {
            ($d level:expr, |$d l:ident| $d body:expr) => {
                match $d level {
                    $crate::column::Level::Baseline($d l) => $d body,
                    $($(
                        #[$cfg]
                        $crate::column::Level::$level($d l) => $d body,
                    )*)*
                }
            };
        }
        pub(crate) use with_level;

        // 5. the test of the CPU
        impl Level {
            /// Returns the highest level whose features this CPU has.
            pub(crate) fn detect() -> Self {
                // `true` starts the chain of `&&`, so the repetition writes one
                // expression for a row whatever the number of its features.
                let has_row: &[bool] = &[$($(
                    #[$cfg]
                    (true $(&& std::arch::$detect!($feature))*),
                )*)*];
                // Only the closure at the place that `highest_level` returns
                // runs, so no other level gets a value.
                let make: &[fn() -> Self] = &[
                    || Self::Baseline(Baseline(())),
                    $($(
                        #[$cfg]
                        || Self::$level($level(())),
                    )*)*
                ];
                // `highest_level` returns at most the number of rows, and
                // `make` has one entry more than `has_row`.
                make[highest_level(has_row)]()
            }
        }
    };
}

// The levels above the baseline, from the lowest to the highest, with the
// features that each adds. The amd64 features are those that rustc turns on
// for the x86-64 psABI levels and that std can detect, so `lahfsahf` is left
// out. The FP16 levels add the instructions that compare `f16` values without
// widening them to `f32`.
// macOS aarch64 has no row, because the build already turns on `fp16` there,
// so the baseline copy has its instructions.
levels! {
    $
    #[cfg(target_arch = "x86_64")]
    is_x86_feature_detected {
        X86V3: [
            "sse3", "ssse3", "sse4.1", "sse4.2", "popcnt", "cmpxchg16b", "avx", "avx2", "bmi1",
            "bmi2", "f16c", "fma", "lzcnt", "movbe", "xsave"
        ];
        X86V4: ["avx512f", "avx512bw", "avx512cd", "avx512dq", "avx512vl"];
        X86V4Fp16: ["avx512fp16"];
    }
    #[cfg(all(target_arch = "aarch64", not(target_feature = "fp16")))]
    is_aarch64_feature_detected {
        Aarch64Fp16: ["fp16"];
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::highest_level;

    proptest! {
        #[test]
        fn highest_level_counts_the_rows_before_the_first_missing_one(
            k in 0usize..8,
            rest in prop::collection::vec(any::<bool>(), 0..8),
        ) {
            // `k` rows that hold, then one that is missing, then drawn rows,
            // so the expected place is `k`. A drawn row that holds counts for
            // nothing, because a level has the features of every row before
            // it.
            let has_row: Vec<bool> = std::iter::repeat_n(true, k)
                .chain([false])
                .chain(rest)
                .collect();
            prop_assert_eq!(highest_level(&has_row), k);
        }
    }

    #[test]
    fn highest_level_of_all_rows_is_the_last() {
        assert_eq!(highest_level(&[true; 3]), 3);
    }
}
