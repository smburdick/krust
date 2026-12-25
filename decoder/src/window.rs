//! Sliding-window decoding of a detector error model.
//!
//! # The problem
//!
//! `dem::run` waits for a whole experiment and decodes it in one piece. A real
//! computation never ends, so there is no "whole experiment" to wait for, and
//! the corrections are needed while it runs. A real decoder therefore works on
//! a *window*: a few rounds at a time, moving forward as new rounds arrive.
//!
//! # The idea
//!
//! Each window has two parts, the rounds it *commits* and a *buffer*:
//!
//! ```text
//!   rounds      0 1 2 | 3 4 5 | 6 7 8 | 9 10 11
//!   window 0   [commit][buffer]
//!   window 1           [commit][buffer]
//!   window 2                   [commit  commit ]   <- last: commits it all
//! ```
//!
//! The decoder sees the whole window but keeps only the corrections that touch
//! its commit rounds. What it guesses inside the buffer is thrown away, and
//! the next window decides those rounds again, with more of the future to go
//! on. Every round is committed exactly once.
//!
//! Why look at rounds only to throw the answer away? A lit detector in round 2
//! may be half of a measurement error whose other half is in round 3. Without
//! round 3, the decoder has to explain it some other way, and a wrong guess
//! can't be taken back. As a rule of thumb the buffer should be about as many
//! rounds as the code distance d, because it takes chains of about d/2 errors
//! to fool the decoder, in time as well as in space. The price is that most
//! rounds are decoded (commit + buffer) / commit times.
//!
//! Measured on Dec 22, 2026: d = 5, 50 rounds of circuit noise at p = 0.3%,
//! 20,000 shots, each window committing 5 rounds:
//!
//! ```text
//!   buffer                 0      1      2      3      5     10    (whole)
//!   logical failures    2143   1335   1197   1148   1106   1103      1070
//! ```
//!
//! # How one window tells the next what it decided
//!
//! Only through the syndrome. Committing an edge toggles the detectors at its
//! two ends, as if that error were undone. Here is one column of detectors,
//! where measurement errors hit twice in a row, on the edges 9-13 and 13-17.
//! Detector 13 was hit twice, so it is dark, and only 9 and 17 are lit
//! (`*` = lit):
//!
//! ```text
//!   round             lit at first     after window 0     after window 1
//!     4   detector 17      *                 *                  .
//!     3   detector 13      .                 *                  .
//!    ------------------------------- the seam: window 0 commits up to here
//!     2   detector  9      *                 .                  .
//! ```
//!
//! Window 0 sees all three rounds and finds the right chain, 9-13-17. It
//! commits 9-13, which touches round 2, and drops 13-17, which lies in its
//! buffer. Toggling both ends of 9-13 turns 9 off and 13 *on*. Detector 13
//! never fired in the experiment: it is an *artificial defect* (the papers'
//! name), a note to the next window that says "a chain comes in here". Window
//! 1 then sees 13 and 17 lit, matches them, and nothing is left over. (The
//! test `chain_over_the_seam` is this example.)
//!
//! # Two numberings
//!
//! The detectors of a DEM are numbered in round order, so a window's are a
//! contiguous range `first..end`. Inside the window they are renumbered from
//! 0, and the vertex after the last one is the window's single boundary:
//!
//! ```text
//!   global   ... first      first + 1  ...  end - 1       end ...
//!   local        0          1          ...  end-first-1   (boundary = end - first)
//! ```
//!
//! So `local = global - first`. `decode` works in local numbers; the syndrome
//! and the DEM are in global ones. Edges are renumbered too, but have no
//! formula: `ids[local]` is the edge's number in the DEM.
//!
//! # Why it works
//!
//! One invariant holds everything together: **when window k has committed,
//! every detector before the end of its commit rounds is dark.** Here is why.
//!
//! * `decode` returns edges that explain every lit detector it was shown: each
//!   lit one touches an odd number of them, and each dark one an even number.
//! * An edge that touches a detector in the commit rounds is committed, by
//!   definition. So those detectors get *all* the toggles they are due, and end
//!   up dark.
//! * No later window can light them again, because it doesn't see any edge with
//!   an end in the past (`local_edge` leaves those out).
//!
//! The last window commits everything, so at the end all detectors are dark:
//! the committed edges, taken together, explain the whole syndrome, just as a
//! correction from `dem::run` does. `commit` and `run` check both facts with
//! `debug_assert!`, which runs in the tests and costs nothing in a release
//! build.
//!
//! # Finding your way around
//!
//! In the order things happen:
//!
//! 1. `Windows::build` cuts the DEM into windows, once, before any shot. It
//!    asks `local_edge` what each window sees.
//! 2. `run` samples a shot, then calls `decode_window` on each window in turn.
//! 3. `decode_window` is the real-time work: `Window::defects` (which detectors
//!    are lit?), then `decode` (union-find, in uf.rs), then `Window::commit`.
//!
//! If you only read two functions, read `local_edge` and `Window::commit`.
//! Everything specific to windows is in those; the rest is bookkeeping.

use crate::dem::Dem;
use crate::hist::Histogram;
use crate::rng::XorShift64;
use crate::rounds::masks;
use crate::sim::{warmup_seed, LargestWorkspace, Scratch, MAX_QUBITS, MAX_VERTICES};
use crate::{decode_list, words, DecodingGraph};
use core::fmt;
use core::ops::Range;

/// Most windows one experiment may be cut into.
pub const MAX_WINDOWS: usize = 256;
/// Most edges, added up over all windows. Windows overlap, so an edge is
/// stored about (commit + buffer) / commit times: twice for commit = buffer.
pub const MAX_WINDOW_EDGES: usize = 4 * MAX_QUBITS;
/// Most rounds one experiment may have.
pub const MAX_ROUNDS: usize = 1024;
/// The same for vertices (plus two per window, for its incidence lists).
const MAX_WINDOW_STARTS: usize = 4 * MAX_VERTICES + 2 * MAX_WINDOWS;

/// Every window of one experiment, cut once by `build` and only read after
/// that, so decoder cores can share it. About 1.6 MB, all valid as zero
/// bytes: build it in place (`init_at`), never on a stack.
pub struct Windows {
    n_windows: usize,
    commit: usize, // rounds each window commits, and how far beyond it looks
    buffer: usize,
    n_rounds: usize,
    /// Round r's detectors are `round_start[r]..round_start[r + 1]`.
    round_start: [u32; MAX_ROUNDS + 1],
    spans: [Span; MAX_WINDOWS],
    // Each window's graph, one after another; `Span` says where each starts.
    edges: [[u32; 2]; MAX_WINDOW_EDGES], // in local numbers
    ids: [u32; MAX_WINDOW_EDGES],        // which edge of the DEM each one is
    inc_start: [u32; MAX_WINDOW_STARTS],
    inc: [u32; 2 * MAX_WINDOW_EDGES],
}

/// Where one window's detectors and edges are.
#[derive(Clone, Copy)]
struct Span {
    first: usize,      // global detectors first..end are in the window...
    commit_end: usize, // ...and first..commit_end are in its commit rounds
    end: usize,
    last_round: usize, // the last round it looks at
    edges_at: usize,   // its edges: edges[edges_at..edges_at + n_edges]
    n_edges: usize,
    starts_at: usize, // its incidence lists: inc_start[starts_at..]
}

/// One window, ready to decode.
pub struct Window<'a> {
    /// Its decoding graph, in local numbers.
    g: DecodingGraph<'a>,
    /// Global detectors `first..end` are local detectors `0..end - first`.
    first: usize,
    end: usize,
    /// Local detectors `0..n_commit` are in the commit rounds. In the last
    /// window that's all of them.
    n_commit: usize,
    /// Local edge i is edge `ids[i]` of the DEM.
    ids: &'a [u32],
}

/// How a window that covers the global detectors `first..end` sees one edge of
/// the DEM: its two ends in local numbers, or None if the edge isn't in the
/// window. The window's boundary is local vertex `end - first`.
///
/// What matters is where the edge's two ends are:
///
/// ```text
///         past    |  first ............ end  |  future, or the DEM's
///      (< first)  |        inside            |  boundary (>= end)
/// ```
///
/// For a window over detectors 4..8 (so its boundary is local vertex 4) of a
/// DEM with 12 detectors (so *its* boundary is vertex 12):
///
/// | edge   | its ends           | seen as | because                             |
/// |--------|--------------------|---------|-------------------------------------|
/// | 4 - 5  | inside, inside     | 0 - 1   |                                     |
/// | 5 - 12 | inside, boundary   | 1 - 4   | a boundary is a boundary            |
/// | 6 - 8  | inside, future     | 2 - 4   | the chain may continue out of sight |
/// | 3 - 4  | past, inside       | None    | an earlier window decided this one  |
/// | 8 - 9  | future, future     | None    | nothing here can see it             |
///
/// 6 - 8 is the interesting one. If detector 6 is lit because of an error on
/// that edge, its partner 8 hasn't arrived yet, and from here 6 looks lonely.
/// Leaving the edge out would force the decoder to pair 6 with something else
/// inside the window, which is wrong. Treating it as an edge to the boundary
/// gives the chain a way to leave.
fn local_edge(edge: [u32; 2], first: usize, end: usize) -> Option<[u32; 2]> {
    let [u, v] = edge.map(|x| x as usize);

    // One end in the past is enough: the window that committed that round has
    // decided this edge, and has toggled its other end if need be. This check
    // must come before the subtraction below, which would underflow.
    if u < first || v < first {
        return None;
    }
    // Here it takes both ends. (The DEM's own boundary is vertex n_detectors,
    // which is >= any window's `end`, so an edge from the future to the
    // boundary is left out here too.)
    if u >= end && v >= end {
        return None;
    }
    // An end inside becomes x - first. Any end >= `end`, whether it's a later
    // detector or the DEM's boundary, becomes end - first: `min` does both.
    Some([u, v].map(|x| (x.min(end) - first) as u32))
}

impl Windows {
    /// No windows at all. `const`, so krust can keep one in a static.
    pub const fn new() -> Self {
        const NOTHING: Span = Span {
            first: 0,
            commit_end: 0,
            end: 0,
            last_round: 0,
            edges_at: 0,
            n_edges: 0,
            starts_at: 0,
        };
        Self {
            n_windows: 0,
            commit: 0,
            buffer: 0,
            n_rounds: 0,
            round_start: [0; MAX_ROUNDS + 1],
            spans: [NOTHING; MAX_WINDOWS],
            edges: [[0; 2]; MAX_WINDOW_EDGES],
            ids: [0; MAX_WINDOW_EDGES],
            inc_start: [0; MAX_WINDOW_STARTS],
            inc: [0; 2 * MAX_WINDOW_EDGES],
        }
    }

    /// Initialize an empty `Windows` in place at `p`, without building it on
    /// the stack. Every field is valid as zero bytes, so zeroing is enough.
    ///
    /// # Safety
    /// `p` must be valid for writes of `size_of::<Windows>()` bytes, suitably
    /// aligned, and not used by anything else for the returned lifetime.
    pub unsafe fn init_at<'a>(p: *mut Windows) -> &'a mut Windows {
        core::ptr::write_bytes(p, 0, 1);
        &mut *p
    }

    pub fn n_windows(&self) -> usize {
        self.n_windows
    }

    pub fn n_rounds(&self) -> usize {
        self.n_rounds
    }

    /// Rounds that each window commits, and so the rounds from one to the next (the last
    /// may come sooner).
    pub fn commit(&self) -> usize {
        self.commit
    }

    /// The (global) detectors of round `r`.
    pub fn round(&self, r: usize) -> Range<usize> {
        self.round_start[r] as usize..self.round_start[r + 1] as usize
    }

    /// The last round that window `k` looks at: once that has arrived, the
    /// window can be decoded.
    pub fn last_round(&self, k: usize) -> usize {
        self.spans[k].last_round
    }

    /// Cut `dem` into windows of `commit` + `buffer` rounds, each starting
    /// `commit` rounds after the one before. The last window is the first one
    /// that reaches the end of the experiment, and it commits all it has.
    ///
    /// This runs once, before any shot, so it doesn't need to be fast: it goes
    /// through all the edges for every window.
    pub fn build(&mut self, dem: &Dem, commit: usize, buffer: usize) -> Result<(), &'static str> {
        self.n_windows = 0;
        let n = dem.n_detectors();
        if commit == 0 {
            return Err("a window must commit at least one round");
        }
        if n == 0 {
            return Err("the DEM has no detectors");
        }
        if (1..n).any(|v| dem.round(v) < dem.round(v - 1)) {
            return Err("the DEM's detectors aren't in round order");
        }
        let n_rounds = dem.round(n - 1) as usize + 1;
        // The first detector in round r or later (n if there is none). Since
        // detectors are in round order, it splits them into "before round r"
        // and "round r and after".
        let at_round = |r: usize| (0..n).find(|&v| dem.round(v) as usize >= r).unwrap_or(n);

        if n_rounds > MAX_ROUNDS {
            return Err("too many rounds");
        }
        for r in 0..=n_rounds {
            self.round_start[r] = at_round(r) as u32;
        }
        (self.commit, self.buffer, self.n_rounds) = (commit, buffer, n_rounds);

        let (mut n_edges, mut n_starts) = (0, 0); // used so far, over all windows
        for k in 0.. {
            if k == MAX_WINDOWS {
                return Err("too many windows");
            }
            // 1. Which rounds, and so which detectors? The last window takes
            //    everything that's left as commit rounds: there's no future to
            //    wait for.
            let start = k * commit;
            let last = start + commit + buffer >= n_rounds;
            let first = at_round(start);
            let (commit_end, end) = if last {
                (n, n)
            } else {
                (at_round(start + commit), at_round(start + commit + buffer))
            };

            // 2. Which edges? Append the ones it sees, in local numbers, and
            //    remember which edge of the DEM each one is.
            let edges_at = n_edges;
            for e in 0..dem.n_edges() {
                if let Some(uv) = local_edge(dem.edge(e), first, end) {
                    if n_edges == MAX_WINDOW_EDGES {
                        return Err("too many edges over all windows");
                    }
                    self.edges[n_edges] = uv;
                    self.ids[n_edges] = e as u32;
                    n_edges += 1;
                }
            }

            // 3. Incidence lists (which edges touch each vertex), which
            //    `decode` needs. `with_incidence` writes them through the
            //    slices it is given; the graph itself is only a view that is
            //    dropped here, and `window` makes it again.
            let n_vertices = end - first + 1; // the +1 is the boundary
            if n_starts + n_vertices + 1 > MAX_WINDOW_STARTS {
                return Err("too many detectors over all windows");
            }
            DecodingGraph {
                n_vertices,
                n_checks: end - first,
                edges: &self.edges[edges_at..n_edges],
                logical: &[],
                inc_start: &[],
                inc: &[],
            }
            .with_incidence(
                &mut self.inc_start[n_starts..n_starts + n_vertices + 1],
                &mut self.inc[2 * edges_at..2 * n_edges],
            );

            // 4. Note where it all went.
            self.spans[k] = Span {
                first,
                commit_end,
                end,
                last_round: if last {
                    n_rounds - 1
                } else {
                    start + commit + buffer - 1
                },
                edges_at,
                n_edges: n_edges - edges_at,
                starts_at: n_starts,
            };
            n_starts += n_vertices + 1;
            if last {
                self.n_windows = k + 1;
                break;
            }
        }
        Ok(())
    }

    /// Window `k`, in time order. Cheap: it copies nothing, only points into
    /// the arrays that `build` filled.
    pub fn window(&self, k: usize) -> Window<'_> {
        assert!(k < self.n_windows, "no such window");
        let s = &self.spans[k];
        let edges = s.edges_at..s.edges_at + s.n_edges;
        let n_vertices = s.end - s.first + 1;
        Window {
            g: DecodingGraph {
                n_vertices,
                n_checks: s.end - s.first,
                edges: &self.edges[edges.clone()],
                // unused: `commit` asks the DEM which edges are logical
                logical: &[],
                inc_start: &self.inc_start[s.starts_at..s.starts_at + n_vertices + 1],
                inc: &self.inc[2 * edges.start..2 * edges.end],
            },
            first: s.first,
            end: s.end,
            n_commit: s.commit_end - s.first,
            ids: &self.ids[edges],
        }
    }
}

/// The line that describes the windows in every report.
impl fmt::Display for Windows {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "windows: {} per shot, each commits {} and looks {} further",
            self.n_windows, self.commit, self.buffer
        )
    }
}

impl Default for Windows {
    fn default() -> Self {
        Self::new()
    }
}

impl Window<'_> {
    /// The first (global) detector that is too late for this window.
    pub fn end(&self) -> usize {
        self.end
    }

    /// The first (global) detector that this window looks at but doesn't commit.
    /// From here to `end` is all that the next window needs from this one.
    pub fn commit_end(&self) -> usize {
        self.first + self.n_commit
    }

    /// The lit detectors in this window, as the list `decode` wants: local
    /// numbers, in increasing order. Returns how many were written.
    ///
    /// The syndrome belongs to the whole experiment, in global numbers. Some of
    /// the bits read here may be artificial defects, lit by the window before
    /// this one (see the top of the file). They look just like real ones, and
    /// that's the point: the decoder doesn't need to know about windows.
    ///
    /// Most detectors are dark, so this doesn't look at them one by one. It
    /// goes through the 64-bit words, and in each one jumps from lit bit to lit
    /// bit: `trailing_zeros` is the position of the lowest one, and
    /// `bits & (bits - 1)` turns that one off. `masks` hides the detectors of other windows that
    /// share the first and the last word.
    fn defects(&self, syndrome: &[u64], out: &mut [u32]) -> usize {
        let mut k = 0;
        for (i, mask) in masks(self.first..self.end) {
            let mut bits = syndrome[i] & mask;
            while bits != 0 {
                let v = i * 64 + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                out[k] = (v - self.first) as u32;
                k += 1;
            }
        }
        k
    }

    /// Keep the part of `correction` that belongs to the commit rounds, and drop
    /// the rest. Returns whether the kept part flips the logical, and updates
    /// `syndrome` so that the next window sees what is left to explain.
    ///
    /// An edge belongs to the commit rounds if at least one end is in them. So
    /// an edge across the seam, from the last commit round into the buffer, is
    /// committed here, and the next window won't see it: one of its ends is in
    /// that window's past. Every edge is decided by exactly one window.
    ///
    /// `correction` is in local edge numbers, and `syndrome` in global detector
    /// numbers. This is where one is turned into the other.
    ///
    /// A window has a thousand edges or so, and a correction only a few of
    /// them, so `correction` is a list. The time this takes follows the size of
    /// the correction, not of the window.
    fn commit(&self, dem: &Dem, correction: &[u32], syndrome: &mut [u64]) -> bool {
        // Neither question asked here has an answer that a processor can guess, so
        // nothing branches on them: an edge that is dropped is gone through like
        // any other, and toggles nothing.
        let mut parity = false;
        for &i in correction {
            // The commit rounds are local detectors 0..n_commit. The boundary is
            // numbered end - first, which is never below n_commit, so it doesn't
            // count as one. In the last window n_commit is end - first, so every
            // edge has an end below it, and nothing is dropped.
            let [u, v] = self.g.edges[i as usize];
            let kept = (u.min(v) as usize) < self.n_commit; // else the next window decides
            let e = self.ids[i as usize] as usize; // its number in the DEM

            // The logical flips once for each committed edge that crosses it.
            // Parities add up (mod 2), so the windows' answers can be XORed.
            parity ^= kept & dem.edge_logical(e);

            // Undo the error: toggle the detectors at both ends. For an edge
            // between two commit rounds, this turns off what it explains. For one
            // that crosses the seam, the far end is what the next window needs to
            // know: lit if it was dark, dark if it was lit.
            //
            // These must be the *global* ends, from the DEM. Locally, an edge that
            // leaves the window ends in "the boundary", which doesn't say which
            // detector to toggle.
            for x in dem.edge(e) {
                let toggles = kept & ((x as usize) < dem.n_detectors()); // not the boundary
                let word = if toggles { x as usize / 64 } else { 0 };
                syndrome[word] ^= (toggles as u64) << (x % 64);
            }
        }
        // The invariant from the top of the file.
        debug_assert!(
            masks(self.first..self.first + self.n_commit).all(|(i, m)| syndrome[i] & m == 0),
            "a committed detector is still lit"
        );
        parity
    }
}

/// Decode one window: read its defects out of `syndrome`, decode them, commit.
/// Returns whether what it committed flips the logical, and leaves `syndrome`
/// ready for the next window.
///
/// The windows of a shot must be decoded in order, each after the one before
/// has committed, because each reads what the last one wrote into `syndrome`.
/// So one long experiment keeps only one core busy, however many there are.
/// (Parallel windows avoid that by decoding every other window first, then
/// the gaps between them.)
///
/// `dl` is scratch space for the defect list. It can be longer than the window
/// needs, and whatever is in it doesn't matter.
///
/// This is one unit of work for a decoder core, so it's what `run` times.
pub fn decode_window(
    w: &Window,
    dem: &Dem,
    ws: &mut LargestWorkspace,
    syndrome: &mut [u64],
    dl: &mut [u32],
) -> bool {
    let k = w.defects(syndrome, dl);
    let correction = decode_list(&w.g, ws, &dl[..k]);
    w.commit(dem, correction, syndrome)
}

/// Run `n` shots sampled from `dem`, decoding each window by window. Returns
/// the number of logical failures. `hist` gets the time of every
/// `decode_window` call, so n * windows.n_windows() samples, not n.
///
/// The same as `dem::run` except for the decoding, and with the same seed it
/// samples the same shots, so the two failure counts can be compared directly.
/// The difference between them is what the windows cost in accuracy.
///
/// Like `dem::run`, this samples a whole experiment and only then decodes it.
/// It measures the work per window, not yet the wait for rounds to arrive.
#[allow(clippy::too_many_arguments)]
pub fn run<F: FnMut() -> u64>(
    dem: &Dem,
    windows: &Windows,
    n: u64,
    seed: u64,
    warmup: u64,
    scratch: &mut Scratch,
    hist: &mut Histogram,
    mut now: F,
) -> u64 {
    let Scratch {
        edges,
        logical,
        inc_start,
        inc,
        ws,
        errors,
        syndrome,
        defects: dl,
        ..
    } = scratch;
    // The whole experiment's graph. Decoding uses the windows' graphs instead;
    // this one plays the hardware. It turns errors into a syndrome, and knows
    // the right answer.
    let g = dem.graph(edges, logical, inc_start, inc);
    let errors = &mut errors[..words(g.n_qubits())];
    let syndrome = &mut syndrome[..words(g.n_vertices())];

    // One shot. Returns whether it failed. There are several times per shot, so
    // it records them itself; `hist` is None during the warm-up.
    let mut shot = |rng: &mut XorShift64, mut hist: Option<&mut Histogram>| -> bool {
        // 1. The hardware's part: errors happen, detectors light up.
        dem.sample(rng, errors);
        g.syndrome(errors, syndrome);

        // 2. The decoder's part, window by window. From here on `syndrome` is
        //    what is still unexplained, and it shrinks as windows commit.
        let mut parity = false;
        for k in 0..windows.n_windows() {
            let w = windows.window(k);
            let t0 = now();
            parity ^= decode_window(&w, dem, ws, syndrome, dl);
            let t1 = now();
            if let Some(h) = hist.as_deref_mut() {
                h.record(t1 - t0);
            }
        }
        debug_assert!(
            syndrome.iter().all(|&w| w == 0),
            "something was left unexplained"
        );

        // 3. Was it right? The errors flipped the logical or they didn't
        //    (`logical_parity`), and the windows say whether their corrections
        //    did (`parity`). If the two agree, they cancel and the qubit is
        //    safe. There's no whole correction to compare any more, but one bit
        //    per logical is all that a real decoder has to report.
        g.logical_parity(errors) != parity
    };

    // The same warm-up and seeds as `dem::run`.
    let mut warm_rng = XorShift64::new(warmup_seed(seed));
    for _ in 0..warmup {
        shot(&mut warm_rng, None);
    }

    let mut rng = XorShift64::new(seed);
    let mut fails = 0;
    for _ in 0..n {
        fails += shot(&mut rng, Some(&mut *hist)) as u64;
    }
    fails
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{flip, get};

    pub(crate) fn boxed<T>(init_at: impl FnOnce(*mut T)) -> Box<T> {
        let layout = std::alloc::Layout::new::<T>();
        // Safety: every caller below initializes the fresh allocation.
        unsafe {
            let p = std::alloc::alloc(layout) as *mut T;
            assert!(!p.is_null());
            init_at(p);
            Box::from_raw(p)
        }
    }

    include!("../repetition_dem.rs");
    include!("../surface_dem.rs");

    /// The repetition code that `repetition_dem` describes.
    pub(crate) fn repetition(d: usize, rounds: usize, p: f64) -> Box<Dem> {
        let mut dem = boxed(|p| unsafe {
            Dem::init_at(p);
        });
        dem.parse(&repetition_dem(d, rounds, p)).unwrap();
        dem
    }

    pub(crate) fn windows(dem: &Dem, commit: usize, buffer: usize) -> Box<Windows> {
        let mut w = boxed(|p| unsafe {
            Windows::init_at(p);
        });
        w.build(dem, commit, buffer).unwrap();
        w
    }

    /// Failures in n shots decoded window by window (seed 1).
    pub(crate) fn windowed(dem: &Dem, commit: usize, buffer: usize, n: u64, warmup: u64) -> u64 {
        windowed_with(dem, commit, buffer, n, 1, warmup)
    }

    /// The same for another seed.
    pub(crate) fn windowed_seed(dem: &Dem, commit: usize, buffer: usize, n: u64, seed: u64) -> u64 {
        windowed_with(dem, commit, buffer, n, seed, 0)
    }

    fn windowed_with(
        dem: &Dem,
        commit: usize,
        buffer: usize,
        n: u64,
        seed: u64,
        warmup: u64,
    ) -> u64 {
        let ws = windows(dem, commit, buffer);
        let (mut s, mut h, mut t) = (Scratch::boxed(), Histogram::new(), 0u64);
        let fails = run(dem, &ws, n, seed, warmup, &mut s, &mut h, || {
            t += 1;
            t
        });
        assert_eq!(h.count() as u64, n * ws.n_windows() as u64);
        fails
    }

    /// Failures in the same shots decoded whole.
    fn batch(dem: &Dem, n: u64) -> u64 {
        let (mut s, mut h, mut t) = (Scratch::boxed(), Histogram::new(), 0u64);
        crate::dem::run(dem, n, 1, 0, &mut s, &mut h, || {
            t += 1;
            t
        })
    }

    /// A window over global detectors 4..8, so its boundary is local vertex
    /// 4. The DEM has 12 detectors, so its boundary is vertex 12.
    #[test]
    fn edges_as_a_window_sees_them() {
        let see = |u, v| local_edge([u, v], 4, 8);
        assert_eq!(see(4, 5), Some([0, 1])); // both inside
        assert_eq!(see(7, 6), Some([3, 2])); // the order of the ends is kept
        assert_eq!(see(5, 12), Some([1, 4])); // to the DEM's boundary
        assert_eq!(see(6, 8), Some([2, 4])); // into the next round: also the boundary
        assert_eq!(see(3, 4), None); // from the past: already decided
        assert_eq!(see(2, 12), None); // all in the past
        assert_eq!(see(8, 9), None); // all in the future
        assert_eq!(see(9, 12), None); // future to the DEM's boundary
    }

    /// The picture at the top of this file: 12 rounds, commit 3, buffer 3.
    #[test]
    fn windows_of_12_rounds() {
        let dem = repetition(3, 11, 0.01); // 2 detectors a layer
        let ws = windows(&dem, 3, 3);
        assert_eq!(ws.n_windows(), 3);
        let shape = |k| {
            let w = ws.window(k);
            (w.first, w.first + w.n_commit, w.end)
        };
        assert_eq!(shape(0), (0, 6, 12)); // commits rounds 0-2, sees 0-5
        assert_eq!(shape(1), (6, 12, 18));
        assert_eq!(shape(2), (12, 24, 24)); // the last commits all it sees
        assert_eq!([0, 1, 2].map(|k| ws.last_round(k)), [5, 8, 11]);
        assert_eq!(
            (ws.n_rounds(), ws.round(0), ws.round(11)),
            (12, 0..2, 22..24)
        );

        // 6 layers of 3 data errors, and 6 of 2 measurement errors: the top
        // layer's lead out of the window, except in the last window, where
        // there's nothing to lead to.
        assert_eq!(ws.window(0).ids.len(), 6 * 3 + 6 * 2);
        assert_eq!(ws.window(1).ids.len(), 6 * 3 + 6 * 2);
        assert_eq!(ws.window(2).ids.len(), 6 * 3 + 5 * 2);
        // window 1 starts at layer 3, whose first edge is number 3 * 5
        assert_eq!(ws.window(1).ids[0], 15);
        assert_eq!(ws.window(1).g.edges[0], [0, 12]); // detector 6 to the boundary
    }

    #[test]
    fn other_window_sizes() {
        let dem = repetition(3, 11, 0.01);
        let mut ws = windows(&dem, 3, 3);
        assert!(ws.build(&dem, 0, 3).is_err()); // would never advance
        assert_eq!(ws.n_windows(), 0);
        ws.build(&dem, 100, 0).unwrap(); // everything at once
        assert_eq!(ws.n_windows(), 1);
        ws.build(&dem, 1, 0).unwrap(); // a round at a time
        assert_eq!(ws.n_windows(), 12);
    }

    #[test]
    fn defects_in_local_numbers() {
        let dem = repetition(3, 11, 0.01);
        let ws = windows(&dem, 3, 3);
        let w = ws.window(1); // global detectors 6..18
        let mut syndrome = [0u64; 1];
        for v in [0, 5, 6, 9, 17, 18, 23] {
            flip(&mut syndrome, v);
        }
        let mut dl = [99; 24];
        let k = w.defects(&syndrome, &mut dl);
        assert_eq!(&dl[..k], &[0, 3, 11]); // 6, 9 and 17
        assert_eq!(w.defects(&[0], &mut dl), 0);
    }

    /// `defects` and `commit` jump over zeros. On random bits they must agree
    /// with looking at every detector and every edge in turn, in windows that
    /// don't begin or end with a word (window 1 is detectors 20..60, window 2 is
    /// 40..80) and whose edges take more than one.
    #[test]
    fn skipping_zeros_changes_nothing() {
        let dem = repetition(5, 29, 0.01); // 4 detectors a layer, 9 edges
        let ws = windows(&dem, 5, 5);
        let mut rng = XorShift64::new(7);
        for round in 0..2000 {
            for k in 0..ws.n_windows() {
                let w = ws.window(k);
                assert!(w.ids.len() > 64 || k == ws.n_windows() - 1);
                // From about half the bits set to only a few.
                let mut random = || (0..round % 6).fold(rng.next_u64(), |b, _| b & rng.next_u64());

                let syndrome = [random(), random()]; // 120 detectors
                let mut dl = [0; 120];
                let n = w.defects(&syndrome, &mut dl);
                let lit = (w.first..w.end).filter(|&v| get(&syndrome, v));
                assert!(lit
                    .map(|v| (v - w.first) as u32)
                    .eq(dl[..n].iter().copied()));

                // `commit` takes any set of edges, if every detector it commits
                // ends up dark: so light the ones that these edges touch.
                let chosen = [random(), random(), 0];
                let correction: Vec<u32> = (0..w.ids.len() as u32)
                    .filter(|&i| get(&chosen, i as usize))
                    .collect();
                let (mut start, mut end, mut parity) = ([0u64; 2], [0u64; 2], false);
                for (i, &[u, v]) in w.g.edges.iter().enumerate() {
                    if get(&chosen, i) && (u.min(v) as usize) < w.n_commit {
                        let e = w.ids[i] as usize;
                        parity ^= dem.edge_logical(e);
                        for x in dem.edge(e).map(|x| x as usize) {
                            if x < w.first + w.n_commit {
                                flip(&mut start, x); // lit now, dark afterwards
                            } else if x < dem.n_detectors() {
                                flip(&mut end, x); // dark now, lit afterwards
                            }
                        }
                    }
                }
                assert_eq!(w.commit(&dem, &correction, &mut start), parity);
                assert_eq!(start, end);
            }
        }
    }

    /// `decode_window` doesn't clear the defect list it is given, so what an earlier, larger window left there must not matter.
    #[test]
    fn scratch_can_be_dirty() {
        let dem = repetition(5, 29, 0.03);
        let ws = windows(&dem, 5, 5);
        let g_edges = dem.n_edges();
        let (mut clean, mut dirty) = (Scratch::boxed(), Scratch::boxed());
        let mut rng = XorShift64::new(3);
        for _ in 0..500 {
            let mut errors = vec![0u64; words(g_edges)];
            dem.sample(&mut rng, &mut errors);
            let mut syndrome = [0u64; 2];
            for e in (0..g_edges).filter(|&e| get(&errors, e)) {
                for x in dem.edge(e) {
                    if (x as usize) < dem.n_detectors() {
                        flip(&mut syndrome, x as usize);
                    }
                }
            }
            let mut other = syndrome;
            for k in 0..ws.n_windows() {
                dirty.defects.fill(u32::MAX);
                let go = |s: &mut Scratch, syndrome: &mut [u64]| {
                    let w = ws.window(k);
                    decode_window(&w, &dem, &mut s.ws, syndrome, &mut s.defects)
                };
                assert_eq!(go(&mut clean, &mut syndrome), go(&mut dirty, &mut other));
                assert_eq!(syndrome, other);
            }
            assert_eq!(syndrome, [0; 2]);
        }
    }

    /// Three edges of window 0 of a d = 3 code (commit 3, buffer 3; layer t's
    /// edges start at 5t, its detectors at 2t), one of each kind.
    #[test]
    fn commit_each_kind_of_edge() {
        let dem = repetition(3, 11, 0.01);
        let ws = windows(&dem, 3, 3);
        let w = ws.window(0);
        // Local and global edge numbers are the same in window 0.
        let commit = |edge: u32, lit: &[usize]| {
            let mut syndrome = [0u64; 1];
            for &v in lit {
                flip(&mut syndrome, v);
            }
            let parity = w.commit(&dem, &[edge], &mut syndrome);
            (parity, syndrome[0])
        };
        // Edge 6 joins detectors 2 and 3, both in layer 1: both go dark.
        assert_eq!(commit(6, &[2, 3]), (false, 0));
        // Edge 5 joins detector 2 to the left boundary: a logical edge.
        assert_eq!(commit(5, &[2]), (true, 0));
        // Edge 13 joins detector 4 (layer 2, committed) to detector 6 (layer
        // 3, buffer). Only 4 was lit, so 6 lights up for the next window.
        assert_eq!(commit(13, &[4]), (false, 1 << 6));
        // Edge 15 is a logical edge, but in layer 3: dropped, nothing changes.
        assert_eq!(commit(15, &[6]), (false, 1 << 6));
    }

    /// With no buffer, a committed edge can leave the window altogether. Its
    /// far end is the boundary in local numbers, but a real detector.
    #[test]
    fn commit_out_of_the_window() {
        let dem = repetition(3, 11, 0.01);
        let ws = windows(&dem, 3, 0); // window 0 is detectors 0..6
        let w = ws.window(0);
        assert_eq!(w.g.edges[13], [4, 6]); // 6 is the local boundary here
        let mut syndrome = [1u64 << 4];
        assert!(!w.commit(&dem, &[13], &mut syndrome));
        assert_eq!(syndrome[0], 1 << 6); // detector 6, in the next window
    }

    /// A measurement error across the seam between two windows: between layer
    /// 2 (committed by window 0) and layer 3 (committed by window 1). Window
    /// 0 sees both halves, thanks to its buffer, and nothing is left over.
    #[test]
    fn error_on_the_seam() {
        let dem = repetition(3, 11, 0.01);
        let ws = windows(&dem, 3, 3);
        let mut s = Scratch::boxed();
        let Scratch {
            ws: work,
            defects: dl,
            ..
        } = &mut *s;
        let mut syndrome = [0u64; 1];
        flip(&mut syndrome, 4); // edge 13's two ends
        flip(&mut syndrome, 6);
        for k in 0..3 {
            let flipped = decode_window(&ws.window(k), &dem, work, &mut syndrome, dl);
            assert!(!flipped);
            assert_eq!(syndrome[0], 0, "after window {k}");
        }
    }

    /// The example at the top of the file: two measurement errors in a row, 9-13
    /// and 13-17, across the seam. Window 0 commits only the first, and leaves
    /// an artificial defect on 13 for window 1.
    #[test]
    fn chain_over_the_seam() {
        let dem = repetition(5, 11, 0.01); // 4 detectors a layer, 9 edges
        let ws = windows(&dem, 3, 3);
        let mut s = Scratch::boxed();
        let Scratch {
            ws: work,
            defects: dl,
            ..
        } = &mut *s;
        assert_eq!(dem.edge(24), [9, 13]);
        assert_eq!(dem.edge(33), [13, 17]);
        let mut syndrome = [(1u64 << 9) | (1 << 17)];
        assert!(!decode_window(&ws.window(0), &dem, work, &mut syndrome, dl));
        assert_eq!(syndrome[0], (1 << 13) | (1 << 17));
        assert!(!decode_window(&ws.window(1), &dem, work, &mut syndrome, dl));
        assert_eq!(syndrome[0], 0);
    }

    /// Every window of `shots` shots, artificial defects included: `decode` must
    /// find the same correction as the full-graph method does. Returns how many
    /// artificial defects there were.
    fn check_every_window(dem: &Dem, commit: usize, buffer: usize, shots: usize) -> usize {
        let ws = windows(dem, commit, buffer);
        let mut s = Scratch::boxed();
        let mut rng = XorShift64::new(17);
        let mut artificial = 0;
        for shot in 0..shots {
            let mut errors = vec![0u64; words(dem.n_edges())];
            dem.sample(&mut rng, &mut errors);
            let mut syndrome = vec![0u64; words(dem.n_detectors())];
            for e in (0..dem.n_edges()).filter(|&e| get(&errors, e)) {
                for x in dem.edge(e).map(|x| x as usize) {
                    if x < dem.n_detectors() {
                        flip(&mut syndrome, x);
                    }
                }
            }
            let real = syndrome.clone();
            for k in 0..ws.n_windows() {
                let w = ws.window(k);
                let n = w.defects(&syndrome, &mut s.defects);
                let lit = &s.defects[..n];
                artificial += lit
                    .iter()
                    .filter(|&&v| !get(&real, w.first + v as usize))
                    .count();
                let list = decode_list(&w.g, &mut s.ws, lit);
                let got = crate::uf::tests::as_bits(list, w.g.n_qubits());
                let want = crate::uf::tests::decode_full(&w.g, lit);
                assert_eq!(got, want, "shot {shot}, window {k}");
                w.commit(dem, list, &mut syndrome);
            }
            assert!(syndrome.iter().all(|&w| w == 0));
        }
        artificial
    }

    #[test]
    fn every_window_matches_the_full_method() {
        check_every_window(&repetition(5, 29, 0.03), 5, 5, 300);
        check_every_window(&repetition(3, 40, 0.1), 2, 3, 300);
        // Without a buffer, windows leave a lot for the next one to finish.
        assert!(check_every_window(&repetition(9, 20, 0.05), 3, 0, 100) > 100);
    }

    /// The same on the experiment that the Pi runs, whose graph comes from a real
    /// circuit. `.dem` files aren't in the repository, so where this one hasn't
    /// been made (tools/dem_export.py), there's nothing to test.
    #[test]
    fn every_window_of_the_real_experiment() {
        let Ok(text) = std::fs::read_to_string("../d5r50.dem") else {
            eprintln!("skipped: there is no d5r50.dem");
            return;
        };
        let mut dem = boxed(|p| unsafe {
            Dem::init_at(p);
        });
        dem.parse(&text).unwrap();
        check_every_window(&dem, 5, 5, 200);
    }

    /// The answers that kernel/smoke.py expects of krust, which decodes the same
    /// experiment as `wstream` does (kernel/build.rs makes the same DEM): how many
    /// of 2000 shots fail, for each of the first six logical qubits.
    #[test]
    fn answers_for_the_boot_test() {
        let dem = repetition(5, 29, 0.03);
        let fails: Vec<u64> = (0..6)
            .map(|q| windowed_seed(&dem, 5, 5, 2000, crate::rounds::feed_seed(1, q)))
            .collect();
        assert_eq!(fails, [102, 104, 105, 113, 82, 111]);
    }

    /// Whether windows of `commit` + `buffer` rounds undo exactly these errors, given
    /// as edges of the DEM.
    fn corrected(dem: &Dem, ws: &Windows, s: &mut Scratch, errors: &[usize]) -> bool {
        let mut syndrome = vec![0u64; words(dem.n_detectors())];
        let mut flipped = false;
        for &e in errors {
            flipped ^= dem.edge_logical(e);
            for x in dem.edge(e).map(|x| x as usize) {
                if x < dem.n_detectors() {
                    flip(&mut syndrome, x);
                }
            }
        }
        for k in 0..ws.n_windows() {
            let w = ws.window(k);
            flipped ^= decode_window(&w, dem, &mut s.ws, &mut syndrome, &mut s.defects);
        }
        assert!(syndrome.iter().all(|&w| w == 0));
        !flipped
    }

    /// Union-find corrects any (d - 1)/2 errors, and cutting the experiment into
    /// windows must not lose that: every pair of errors at distance 5, wherever the
    /// seams are, and triples packed closely together at distance 7. One error more
    /// must fail sometimes, or this test couldn't see anything.
    #[test]
    fn as_many_errors_as_the_distance_allows() {
        let surface = |d, rounds| {
            let mut dem = boxed(|p| unsafe {
                Dem::init_at(p);
            });
            dem.parse(&surface_dem(d, rounds, 0.01)).unwrap();
            dem
        };
        let mut s = Scratch::boxed();
        let dem = surface(5, 14);
        for (commit, buffer) in [(5, 5), (3, 5), (15, 0)] {
            let ws = windows(&dem, commit, buffer);
            for a in 0..dem.n_edges() {
                for b in 0..a {
                    let ok = corrected(&dem, &ws, &mut s, &[a, b]);
                    assert!(ok, "windows of {commit} + {buffer}: edges {a} and {b}");
                }
            }
        }

        // Errors in a row, or nearly: each starts next to where the last one ended.
        let mut rng = XorShift64::new(23);
        let mut packed = |dem: &Dem, k: usize| -> Vec<usize> {
            let mut errors = vec![(rng.next_u64() >> 32) as usize % dem.n_edges()];
            while errors.len() < k {
                let e = (rng.next_u64() >> 32) as usize % dem.n_edges();
                let near = |f: &usize| {
                    let (a, b) = (dem.edge(e), dem.edge(*f));
                    let n = dem.n_detectors() as u32;
                    a.iter().any(|x| *x < n && b.contains(x))
                };
                if !errors.contains(&e) && errors.iter().any(near) {
                    errors.push(e);
                }
            }
            errors
        };
        let dem = surface(7, 20);
        let ws = windows(&dem, 7, 7);
        for _ in 0..30_000 {
            let errors = packed(&dem, 3);
            assert!(corrected(&dem, &ws, &mut s, &errors), "{errors:?}");
        }
        let failed = (0..30_000)
            .filter(|_| !corrected(&dem, &ws, &mut s, &packed(&dem, 4)))
            .count();
        assert!(failed > 0);
    }

    /// One window over the whole experiment is batch decoding, so it must
    /// give exactly the same failures, not just about as many.
    #[test]
    fn one_window_is_batch() {
        let dem = repetition(5, 14, 0.03);
        let b = batch(&dem, 20_000);
        assert!(b > 0);
        assert_eq!(windowed(&dem, 15, 0, 20_000, 0), b);
        assert_eq!(windowed(&dem, 5, 10, 20_000, 0), b); // also one window
    }

    /// The point of the buffer: with one as long as the code distance,
    /// windows do about as well as decoding everything at once, and without
    /// one they do much worse.
    #[test]
    fn buffer_matters() {
        let dem = repetition(5, 29, 0.03);
        let n = 20_000;
        let b = batch(&dem, n);
        let (none, full) = (windowed(&dem, 5, 0, n, 0), windowed(&dem, 5, 5, n, 0));
        println!("batch {b}, buffer 5: {full}, buffer 0: {none}");
        assert!(full.abs_diff(b) < b / 10, "batch {b}, buffer 5: {full}");
        assert!(none > b + b / 4, "batch {b}, buffer 0: {none}");
    }

    /// The same seed gives the same failures, whatever the warm-up.
    #[test]
    fn deterministic() {
        let dem = repetition(5, 29, 0.03);
        assert_eq!(
            windowed(&dem, 5, 5, 5_000, 0),
            windowed(&dem, 5, 5, 5_000, 1000)
        );
    }

    // TODO(test, P1): the last three checks on a real Stim file (see the TODO in
    // dem.rs). Its first and last rounds have half as many detectors as the
    // others, and its edges run diagonally between rounds; the repetition code
    // here has neither. By hand on Dec 22, d5.dem over 1,000,000 shots with seed
    // 1: 199 failures decoded whole, 199 in one window, 210 with commit 2 and
    // buffer 3.
    //
    // TODO(test, P2): more ways for `build` to refuse: detectors out of round
    // order, more than MAX_WINDOWS windows, more than MAX_WINDOW_EDGES edges. And
    // rounds without any detectors should work.
}
