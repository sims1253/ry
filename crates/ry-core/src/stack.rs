//! On-demand stack growth for recursion the syntax nesting limit does not
//! bound.
//!
//! An `else if` arm keeps its parent's syntax depth (R code writes the chain
//! flat), but lowering, inference, and cloning still recurse once per arm,
//! at several KiB a step in debug builds. Those recursions call [`grow`] at
//! their entry points, so a long chain, or deep code inside one, moves to a
//! heap-allocated stack segment instead of overflowing a 2 MiB worker.

/// Stack that must remain before a step runs on the current segment. It
/// covers the frames between two `grow` calls.
const RED_ZONE: usize = 256 * 1024;

/// Size of each segment added when less than [`RED_ZONE`] remains.
const STACK_PER_GROW: usize = 2 * 1024 * 1024;

/// Bitmask selecting which recursion depths check the remaining stack in
/// [`grow_depth`]. Debug frames are much larger than release frames, so debug
/// builds check every 4 frames while release builds check every 16 frames
/// (keeping frame growth far below [`RED_ZONE`]).
#[cfg(debug_assertions)]
const DEPTH_MASK: usize = 3;
#[cfg(not(debug_assertions))]
const DEPTH_MASK: usize = 15;

/// Run `f`, first switching to a fresh stack segment when the current one
/// is nearly used up.
pub fn grow<R>(f: impl FnOnce() -> R) -> R {
    stacker::maybe_grow(RED_ZONE, STACK_PER_GROW, f)
}

/// Depth-gated [`grow`]: checks remaining stack only every 16 recursion levels
/// in release builds (every 4 in debug builds), amortizing `stacker` checks
/// across ordinary shallow AST traversals while still protecting deep chains.
#[inline(always)]
pub fn grow_depth<R>(depth: usize, f: impl FnOnce() -> R) -> R {
    if (depth & DEPTH_MASK) == 0 {
        grow(f)
    } else {
        f()
    }
}

/// Run `f` with at least `bytes` of stack, switching to a fresh segment of
/// that size when less remains. For recursion that a depth cap bounds but
/// whose debug-build frames still outgrow a small thread stack, such as
/// the 1 MiB main thread on Windows.
pub fn with_at_least<R>(bytes: usize, f: impl FnOnce() -> R) -> R {
    stacker::maybe_grow(bytes, bytes, f)
}
