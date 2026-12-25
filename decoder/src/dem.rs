//! Decoding graphs from Stim detector error models (phase 1 of the windows
//! plan).
//!
//! A detector error model (DEM) lists a circuit's detectors and its error
//! mechanisms: each mechanism fires with some probability and flips a set of
//! detectors and, possibly, the logical observable. After Stim decomposes
//! every mechanism into graphlike pieces (at most two detectors each), the
//! pieces are edges of a decoding graph, and union-find decodes it as it
//! decodes the code-capacity graphs today.
//!
//! `tools/dem_export.py` turns a Stim DEM into a plain-text file (format in
//! its docstring). This module, which works in `no_std`, parses that file
//! into a `Dem`, builds a `DecodingGraph` from it, samples shots from it
//! (each mechanism fires independently), and runs the experiment, so krust,
//! Linux and FreeRTOS decode identical shots without Stim.

use crate::hist::Histogram;
use crate::rng::XorShift64;
use crate::sim::{warmup_seed, Scratch, MAX_QUBITS, MAX_VERTICES};
use crate::{decode, defects, flip, words, DecodingGraph};
use core::fmt;

/// Most error mechanisms a DEM may have. A d = 11, 43-round circuit-level
/// surface code memory has 116,634; d = 25 over 74 rounds, 1,100,261.
pub const MAX_MECHANISMS: usize = if crate::LARGE { 5 << 18 } else { 1 << 17 };
/// Most edge references across all mechanisms (each mechanism flips one or
/// more edges; decomposed hyperedges flip two or three).
pub const MAX_MECHANISM_EDGES: usize = 2 * MAX_MECHANISMS;

/// A detector error model, parsed. Every field is valid as zero bytes, so a
/// zeroed `Dem` is an empty one (see `init_at`); about 1.3 MB, so build it
/// in place (a static on krust, the heap on Linux), never on a stack.
pub struct Dem {
    /// Detectors are vertices 0..n_detectors; vertex n_detectors is the
    /// (single) boundary.
    n_detectors: usize,
    n_edges: usize,
    n_mechanisms: usize,
    n_mechanism_edges: usize,

    /// Edge e joins edges[e][0] and edges[e][1] (the latter may be the
    /// boundary, n_detectors).
    edges: [[u32; 2]; MAX_QUBITS],
    /// Whether edge e flips the logical observable.
    edge_logical: [bool; MAX_QUBITS],
    /// The round each detector belongs to (its last Stim coordinate). Not
    /// used to decode whole experiments; phase 2 cuts windows with it.
    round: [u32; MAX_VERTICES],

    /// Mechanism m fires when a 32-bit random number is below threshold[m]
    /// (its probability times 2^32, see `threshold`)...
    threshold: [u32; MAX_MECHANISMS],
    /// ...and then flips the edges mech_edges[start[m]..start[m + 1]].
    start: [u32; MAX_MECHANISMS + 1],
    mech_edges: [u32; MAX_MECHANISM_EDGES],
}

/// Why a DEM file was rejected. `line` is 1-based.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DemError {
    /// A line that isn't a recognized record, or a field that doesn't parse.
    Syntax { line: usize },
    /// An index that refers to a detector or edge that doesn't exist (yet).
    BadIndex { line: usize },
    /// More detectors, edges or mechanisms than the limits above allow.
    TooLarge { line: usize, what: &'static str },
    /// The file ended without the records its header promised (e.g. fewer
    /// `D` lines than `detectors N` said), or with no header at all.
    Incomplete,
}

impl fmt::Display for DemError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            DemError::Syntax { line } => write!(f, "line {line}: not a valid record"),
            DemError::BadIndex { line } => write!(f, "line {line}: index out of range"),
            DemError::TooLarge { line, what } => write!(f, "line {line}: too many {what}"),
            DemError::Incomplete => write!(f, "file ended before all records were read"),
        }
    }
}

/// A probability as a 32-bit firing threshold: `p * 2^32`, so that a
/// uniformly random u32 is below it with probability p (to within 2^-32).
/// p = 1 maps to u32::MAX (fires with probability 1 - 2^-32: close enough).
pub fn threshold(p: f64) -> u32 {
    u32::try_from((p.clamp(0.0, 1.0) * 4294967296.0) as u64).unwrap_or(u32::MAX)
}

/// The next field of a record, parsed as a `T`; a missing or malformed
/// field is a syntax error on `line`.
fn field<T: core::str::FromStr>(tok: Option<&str>, line: usize) -> Result<T, DemError> {
    tok.and_then(|t| t.parse().ok())
        .ok_or(DemError::Syntax { line })
}

/// A probability field: a number in [0, 1]. Rejects NaN too (it fails the
/// range check), which would otherwise turn into "never fires".
fn probability(tok: Option<&str>, line: usize) -> Result<f64, DemError> {
    let p: f64 = field(tok, line)?;
    if (0.0..=1.0).contains(&p) {
        Ok(p)
    } else {
        Err(DemError::Syntax { line })
    }
}

impl Default for Dem {
    fn default() -> Self {
        Self::new()
    }
}

impl Dem {
    /// An empty DEM. `const`, so krust can keep one in a static.
    pub const fn new() -> Self {
        Self {
            n_detectors: 0,
            n_edges: 0,
            n_mechanisms: 0,
            n_mechanism_edges: 0,
            edges: [[0; 2]; MAX_QUBITS],
            edge_logical: [false; MAX_QUBITS],
            round: [0; MAX_VERTICES],
            threshold: [0; MAX_MECHANISMS],
            start: [0; MAX_MECHANISMS + 1],
            mech_edges: [0; MAX_MECHANISM_EDGES],
        }
    }

    /// Initialize an empty `Dem` in place at `p`, without building it on the
    /// stack. Every field is valid as zero bytes, so zeroing is enough.
    ///
    /// # Safety
    /// `p` must be valid for writes of `size_of::<Dem>()` bytes, suitably
    /// aligned, and not used by anything else for the returned lifetime.
    pub unsafe fn init_at<'a>(p: *mut Dem) -> &'a mut Dem {
        core::ptr::write_bytes(p, 0, 1);
        &mut *p
    }

    pub fn n_detectors(&self) -> usize {
        self.n_detectors
    }
    pub fn n_edges(&self) -> usize {
        self.n_edges
    }
    pub fn n_mechanisms(&self) -> usize {
        self.n_mechanisms
    }
    /// The two ends of edge `e`; `n_detectors()` is the boundary.
    pub fn edge(&self, e: usize) -> [u32; 2] {
        self.edges[e]
    }
    /// Whether edge `e` flips the logical observable.
    pub fn edge_logical(&self, e: usize) -> bool {
        self.edge_logical[e]
    }
    /// The round of detector `v`.
    pub fn round(&self, v: usize) -> u32 {
        self.round[v]
    }

    /// Parse a file written by `tools/dem_export.py` (format in its
    /// docstring) into this Dem, replacing what it held. Every record is
    /// checked: indices in range, edges defined before the mechanisms that
    /// use them, probabilities in [0, 1], and the counts the header promises.
    /// On an error, the Dem holds whatever was read up to that line.
    pub fn parse(&mut self, text: &str) -> Result<(), DemError> {
        self.n_detectors = 0;
        self.n_edges = 0;
        self.n_mechanisms = 0;
        self.n_mechanism_edges = 0;
        let mut header = false;
        let mut n_rounds = 0; // `D` records read so far

        for (i, raw) in text.lines().enumerate() {
            let line = i + 1;
            let s = raw.trim();
            if s.is_empty() || s.starts_with('#') {
                continue;
            }
            let mut tok = s.split_ascii_whitespace();
            let kind = tok.next().unwrap_or("");
            if !header && kind != "detectors" {
                return Err(DemError::Syntax { line }); // records before the header
            }
            match kind {
                "detectors" => {
                    if header {
                        return Err(DemError::Syntax { line }); // a second header
                    }
                    let n: usize = field(tok.next(), line)?;
                    if n >= MAX_VERTICES {
                        // vertex n is the boundary, so n + 1 vertices in all
                        return Err(DemError::TooLarge {
                            line,
                            what: "detectors",
                        });
                    }
                    self.n_detectors = n;
                    header = true;
                }
                "D" => {
                    let r: u32 = field(tok.next(), line)?;
                    if n_rounds >= self.n_detectors {
                        return Err(DemError::BadIndex { line }); // more D lines than detectors
                    }
                    self.round[n_rounds] = r;
                    n_rounds += 1;
                }
                "E" => {
                    let n = self.n_detectors;
                    let u: usize = field(tok.next(), line)?;
                    let v: usize = match tok.next() {
                        Some("B") => n,
                        t => {
                            let v = field(t, line)?;
                            if v >= n {
                                return Err(DemError::BadIndex { line });
                            }
                            v
                        }
                    };
                    probability(tok.next(), line)?; // unused until weighted growth
                    let flips_logical = match tok.next() {
                        Some("0") => false,
                        Some("1") => true,
                        _ => return Err(DemError::Syntax { line }),
                    };
                    if u >= n {
                        return Err(DemError::BadIndex { line });
                    }
                    if u == v {
                        return Err(DemError::Syntax { line }); // a loop flips nothing
                    }
                    let e = self.n_edges;
                    if e >= MAX_QUBITS {
                        return Err(DemError::TooLarge {
                            line,
                            what: "edges",
                        });
                    }
                    self.edges[e] = [u as u32, v as u32];
                    self.edge_logical[e] = flips_logical;
                    self.n_edges += 1;
                }
                "M" => {
                    let p = probability(tok.next(), line)?;
                    let m = self.n_mechanisms;
                    if m >= MAX_MECHANISMS {
                        return Err(DemError::TooLarge {
                            line,
                            what: "mechanisms",
                        });
                    }
                    self.start[m] = self.n_mechanism_edges as u32;
                    let mut count = 0;
                    for t in tok.by_ref() {
                        let e: usize = field(Some(t), line)?;
                        if e >= self.n_edges {
                            return Err(DemError::BadIndex { line }); // edge not defined (yet)
                        }
                        if self.n_mechanism_edges >= MAX_MECHANISM_EDGES {
                            return Err(DemError::TooLarge {
                                line,
                                what: "mechanism edges",
                            });
                        }
                        self.mech_edges[self.n_mechanism_edges] = e as u32;
                        self.n_mechanism_edges += 1;
                        count += 1;
                    }
                    if count == 0 {
                        return Err(DemError::Syntax { line }); // a mechanism flips something
                    }
                    self.threshold[m] = threshold(p);
                    self.start[m + 1] = self.n_mechanism_edges as u32;
                    self.n_mechanisms += 1;
                }
                _ => return Err(DemError::Syntax { line }),
            }
            if tok.next().is_some() {
                return Err(DemError::Syntax { line }); // extra fields
            }
        }

        if !header || n_rounds < self.n_detectors {
            return Err(DemError::Incomplete);
        }
        Ok(())
    }

    /// The decoding graph, built in `scratch`'s arrays (as `sim::graph` does
    /// for the built-in codes), with its incidence lists.
    /// The borrow checker will want the Scratch split into its fields first
    /// (`let Scratch { edges, logical, inc_start, inc, .. } = scratch;`), as
    /// sim::run does, because the graph borrows some fields while the caller
    /// keeps using others (ws, errors, ...). That's why `run` below takes the
    /// fields apart and passes them in, rather than passing the whole Scratch.
    pub fn graph<'a>(
        &self,
        edges: &'a mut [[u32; 2]; MAX_QUBITS],
        logical: &'a mut [u32],
        inc_start: &'a mut [u32; MAX_VERTICES + 1],
        inc: &'a mut [u32; 2 * MAX_QUBITS],
    ) -> DecodingGraph<'a> {
        edges[..self.n_edges].copy_from_slice(&self.edges[..self.n_edges]);
        let mut n_logical: usize = 0;
        for e in 0..self.n_edges {
            if self.edge_logical[e] {
                logical[n_logical] = e as u32;
                n_logical += 1;
            }
        }
        let g = DecodingGraph {
            n_vertices: self.n_detectors + 1,
            n_checks: self.n_detectors,
            edges: &edges[..self.n_edges],
            logical: &logical[..n_logical],
            inc_start: &[],
            inc: &[],
        };
        let (nv, ne) = (g.n_vertices(), g.n_qubits());
        g.with_incidence(&mut inc_start[..nv + 1], &mut inc[..2 * ne])
    }

    /// One shot's errors: each mechanism fires independently with its
    /// probability; `errors` (a bitset over edges) gets every fired
    /// mechanism's edges flipped. Edges flipped twice cancel, as they should.
    ///
    /// The detection events and the logical's true parity then follow from
    /// `errors`, exactly as for code capacity: g.syndrome(errors, ..) and
    /// g.logical_parity(errors). Nothing downstream changes.
    ///
    /// One random draw per mechanism per shot (~10^4 at d = 13) makes this
    /// the producer's main cost. Fine for now; a known speed-up is to jump
    /// straight to the next mechanism that fires (geometric skipping), if
    /// the producer ever can't keep up.
    pub fn sample(&self, rng: &mut XorShift64, errors: &mut [u64]) {
        self.sample_noisy(1, rng, errors);
    }

    /// The same with every mechanism `times` as likely, though never more than sure.
    pub fn sample_noisy(&self, times: u32, rng: &mut XorShift64, errors: &mut [u64]) {
        errors[..words(self.n_edges())].fill(0);
        for m in 0..self.n_mechanisms {
            let r = (rng.next_u64() >> 32) as u32;
            if r < self.threshold[m].saturating_mul(times) {
                let a = self.start[m] as usize;
                let b = self.start[m + 1] as usize;
                let my_edges = &self.mech_edges[a..b]; // this mechanism's edge numbers
                for &e in my_edges {
                    flip(errors, e as usize);
                }
            }
        }
    }
}

/// Run `n` shots sampled from `dem`: sample, decode with union-find, check
/// the logical, time each decode into `hist`. Returns the number of logical
/// failures. The DEM counterpart of `sim::run`: same warm-up and seeding
/// rules (read its comment), so the two behave the same way.
pub fn run<F: FnMut() -> u64>(
    dem: &Dem,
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
        correction,
        defects: dl,
        ..
    } = scratch;
    let g = dem.graph(edges, logical, inc_start, inc);
    let errors = &mut errors[..words(g.n_qubits())];
    let correction = &mut correction[..words(g.n_qubits())];
    let syndrome = &mut syndrome[..words(g.n_vertices())];

    // One shot: returns (logical failure?, decode time in ticks).
    let mut shot = |rng: &mut XorShift64| -> (bool, u64) {
        // 1. sample
        dem.sample(rng, errors);
        // 2. syndrome bitset -> defect list
        g.syndrome(errors, syndrome);
        let k = defects(syndrome, g.n_checks(), dl);

        // 3. decode, timed
        let t0 = now();
        decode(&g, ws, &dl[..k], correction);
        let t1 = now();

        // 4. did error + correction flip the logical?
        (g.logical_flipped(errors, correction), t1 - t0)
    };

    let mut warm_rng = XorShift64::new(warmup_seed(seed));
    for _ in 0..warmup {
        shot(&mut warm_rng);
    }

    let mut rng = XorShift64::new(seed);
    let mut fails = 0;
    for _ in 0..n {
        let (failed, ticks) = shot(&mut rng);
        hist.record(ticks);
        fails += failed as u64;
    }
    fails
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A d = 3 repetition code with measurement errors, written by hand:
    /// 2 checks x 2 rounds = 4 detectors (0, 1 in round 0; 2, 3 in round 1).
    /// Data errors are space-like edges (boundary-0, 0-1, 1-boundary in each
    /// round); measurement errors are time-like (0-2, 1-3). The logical is
    /// the left boundary edge in each round. Each mechanism flips one edge.
    const TINY: &str = "\
# hand-written test DEM
detectors 4
D 0
D 0
D 1
D 1
E 0 B 0.01 1
E 0 1 0.01 0
E 1 B 0.01 0
E 2 B 0.01 1
E 2 3 0.01 0
E 3 B 0.01 0
E 0 2 0.01 0
E 1 3 0.01 0
M 0.01 0
M 0.01 1
M 0.01 2
M 0.01 3
M 0.01 4
M 0.01 5
M 0.01 6
M 0.01 7
";

    fn boxed_dem() -> Box<Dem> {
        let layout = std::alloc::Layout::new::<Dem>();
        unsafe {
            let p = std::alloc::alloc(layout) as *mut Dem;
            assert!(!p.is_null());
            Dem::init_at(p);
            Box::from_raw(p)
        }
    }

    #[test]
    fn thresholds() {
        assert_eq!(threshold(0.0), 0);
        assert_eq!(threshold(1.0), u32::MAX);
        assert_eq!(threshold(0.5), 1 << 31);
        assert_eq!(threshold(-1.0), 0);
        assert_eq!(threshold(2.0), u32::MAX);
    }

    /// TINY parses into what it says, mechanism by mechanism.
    #[test]
    fn parse_tiny() {
        let mut dem = boxed_dem();
        dem.parse(TINY).unwrap();
        assert_eq!(
            (dem.n_detectors(), dem.n_edges(), dem.n_mechanisms()),
            (4, 8, 8)
        );
        assert_eq!(dem.edges[0], [0, 4]); // detector 0 to the boundary
        assert!(dem.edge_logical[0] && dem.edge_logical[3]);
        assert!(!dem.edge_logical[1] && !dem.edge_logical[6]);
        assert_eq!(dem.edges[6], [0, 2]); // a measurement error: time-like
        assert_eq!((dem.round(0), dem.round(2)), (0, 1));
        for m in 0..8 {
            let (a, b) = (dem.start[m] as usize, dem.start[m + 1] as usize);
            assert_eq!(&dem.mech_edges[a..b], &[m as u32]);
            assert_eq!(dem.threshold[m], threshold(0.01));
        }
        // parsing again replaces, rather than appends
        dem.parse(TINY).unwrap();
        assert_eq!(dem.n_edges(), 8);
    }

    /// Each malformed file is rejected, with the line that's wrong.
    #[test]
    fn parse_errors() {
        use DemError::*;
        let mut dem = boxed_dem();
        let head = "detectors 2\nD 0\nD 0\n";
        let cases: &[(&str, DemError)] = &[
            ("D 0\n", Syntax { line: 1 }),                          // no header
            ("", Incomplete),                                       // nothing at all
            ("detectors 2\nD 0\n", Incomplete),                     // a D line short
            ("detectors 2\nD 0\nD 0\nD 1\n", BadIndex { line: 4 }), // one too many
            (
                "detectors 9999999\n",
                TooLarge {
                    line: 1,
                    what: "detectors",
                },
            ),
            ("detectors 2\ndetectors 2\n", Syntax { line: 2 }),
        ];
        for (text, want) in cases {
            assert_eq!(dem.parse(text), Err(*want), "{text:?}");
        }
        let body: &[(&str, DemError)] = &[
            ("E 0 9 0.1 0", BadIndex { line: 4 }), // no detector 9
            ("E 5 B 0.1 0", BadIndex { line: 4 }), // no detector 5
            ("E 0 0 0.1 0", Syntax { line: 4 }),   // a loop
            ("E 0 B notanumber 0", Syntax { line: 4 }),
            ("E 0 B 1.5 0", Syntax { line: 4 }), // not a probability
            ("E 0 B NaN 0", Syntax { line: 4 }),
            ("E 0 B 0.1 2", Syntax { line: 4 }), // logical flag not 0/1
            ("E 0 B 0.1 0 extra", Syntax { line: 4 }),
            ("M 0.1 0", BadIndex { line: 4 }), // edge 0 not defined yet
            ("E 0 B 0.1 0\nM 0.1 99", BadIndex { line: 5 }),
            ("E 0 B 0.1 0\nM 0.1", Syntax { line: 5 }), // flips nothing
            ("X 1 2", Syntax { line: 4 }),
        ];
        for (rest, want) in body {
            let text = format!("{head}{rest}\n");
            assert_eq!(dem.parse(&text), Err(*want), "{rest:?}");
        }
        // comments and blank lines are fine anywhere
        dem.parse("# hi\n\ndetectors 1\n  # indented\nD 3\nE 0 B 0.5 1\nM 0.5 0\n")
            .unwrap();
        assert_eq!((dem.n_edges(), dem.n_mechanisms()), (1, 1));
    }

    #[test]
    fn graph_tiny() {
        let mut dem = boxed_dem();
        dem.parse(TINY).unwrap();
        let mut s = Scratch::boxed();
        let Scratch {
            edges,
            logical,
            inc_start,
            inc,
            ws,
            errors,
            syndrome,
            correction,
            defects: dl,
            ..
        } = &mut *s;
        let g = dem.graph(edges, logical, inc_start, inc);
        assert_eq!(g.n_vertices, 5);
        assert_eq!(g.n_checks, 4);
        assert_eq!(g.n_qubits(), 8);
        assert_eq!(g.logical, [0, 3]);
        let errors = &mut errors[..words(g.n_qubits())];
        let correction = &mut correction[..words(g.n_qubits())];
        let syndrome = &mut syndrome[..words(g.n_vertices())];
        /*
           round 1:  B --e3-- 2 --e4-- 3 --e5-- B
                  |        |
                 e6       e7
                  |        |
           round 0:  B --e0-- 0 --e1-- 1 --e2-- B
        */
        // A measurement error: edge 6 lights detectors 0 and 2.
        errors.fill(0);
        flip(errors, 6); // the error happens
        g.syndrome(errors, syndrome); // which detectors light?
        let k = defects(syndrome, g.n_checks(), dl); // as a list, k long
        assert_eq!(&dl[..k], &[0, 2]);
        decode(&g, ws, &dl[..k], correction); // the decoder's guess
        assert!(!g.logical_flipped(errors, correction));

        // Data error: edge 0 lights detector
        errors.fill(0);
        flip(errors, 0); // the error happens
        g.syndrome(errors, syndrome); // which detectors light?
        let k = defects(syndrome, g.n_checks(), dl); // as a list, k long
        assert_eq!(&dl[..k], &[0]);
        decode(&g, ws, &dl[..k], correction); // the decoder's guess
        assert!(!g.logical_flipped(errors, correction));
    }

    #[test]
    fn sample_certain_and_impossible() {
        let mut dem = boxed_dem();
        dem.parse(
            "detectors 2\nD 0\nD 0\nE 0 B 0.1 1\nE 0 1 0.1 0\nE 1 B 0.1 0\nM 0.0 0\nM 1.0 1 2\n",
        )
        .unwrap();
        let mut rng = XorShift64::new(1);
        let mut errors = [u64::MAX; 1]; // start dirty, to check sample clears it
        for _ in 0..1000 {
            dem.sample(&mut rng, &mut errors);
            assert_eq!(errors[0], 0b110); // edges 1 and 2, never edge 0
        }
    }

    #[test]
    fn run_tiny() {
        let mut dem = boxed_dem();
        dem.parse(TINY).unwrap();

        // One experiment: 10,000 shots, seed 1. Returns the failure count.
        let count = |warmup: u64| {
            let mut s = Scratch::boxed();
            let mut h = Histogram::new();
            let mut t = 0u64; // a fake clock: goes up by 1 each time it's read
            let fails = run(&dem, 10_000, 1, warmup, &mut s, &mut h, || {
                t += 1;
                t
            });
            assert_eq!(h.count(), 10_000); // every shot was timed
            fails
        };

        let fails = count(0);
        assert!(fails > 0 && fails < 100, "{fails} failures");
        assert_eq!(count(1000), fails); // warm-up doesn't change the result
    }

    // TODO(test, P1): decode a file that Stim really wrote. Everything here uses
    // hand-made DEMs, so nothing checks that dem_export.py and `parse` agree, or
    // notices if either changes. Check in a small one (d = 3, 3 rounds; *.dem is
    // in .gitignore, so use another extension) and pin its failure count. By hand
    // on Dec 22, d5.dem gave 46 failures in 200,000 shots with seed 1.
    //
    // TODO(test, P1): once PyMatching's rate for that file is known, record it
    // here and check that ours is no better, and at most about 3 times worse.
    //
    // TODO(test, P2): `sample` fires each mechanism at its rate: p = 0.3 over
    // 100,000 shots, within a few standard deviations. And two certain mechanisms
    // that share an edge leave it clear.
    //
    // TODO(test, P3): TooLarge for edges, mechanisms and mechanism edges too (only
    // the detector limit is tested), and a file right at each limit still parses.
}
