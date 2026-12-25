//! QEC decoding experiments on krust. The experiment itself (sampling,
//! union-find, checking, timing) is `decoder::sim`, shared with the Linux
//! bench so both run identical code; krust supplies the clock and memory.

use crate::board::{PAGE_SIZE, RAM_BASE, RAM_SIZE};
use crate::mmu;
use crate::pmm::CACHE_COLORS;
use crate::pmu::Pmu;
use crate::stats::Histogram;
use crate::sync::SpinLock;
use crate::{print, println};
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use decoder::counters::Counts;
use decoder::dem::Dem;
use decoder::load::Load;
use decoder::moving::{self, Baton};
use decoder::options::{self, Layout, Sched, SCHED};
use decoder::pool::{self, Pool, Times};
use decoder::rounds::{self, Clock, Feed, Punctuality, Tally, MAX_FEEDS};
use decoder::shared;
use decoder::sim::Scratch;
use decoder::stream::{self, Channel, ProducerReport};
use decoder::window::Windows;
use kcore::pages::Colors;

pub use decoder::sim::Code;

/// The experiment's working memory (~1.6 MB: graph, decoder workspace,
/// per-shot buffers). Far too big for a 16 KB kernel stack, so it lives
/// here. One run at a time; a run on core 1 would get its own.
static SCRATCH: SpinLock<Scratch> = SpinLock::new(Scratch::new());

/// Run `n` shots of `code` at distance `d` and error rate `p_ppm` parts per
/// million, after `warmup` untimed ones, timing each decode with the
/// generic timer. Returns the number of logical failures; per-decode times
/// go into `hist`.
pub fn run(
    code: Code,
    d: usize,
    p_ppm: u64,
    n: u64,
    seed: u64,
    warmup: u64,
    hist: &mut Histogram,
) -> u64 {
    let mut scratch = SCRATCH.lock();
    decoder::sim::run(
        code,
        d,
        p_ppm,
        n,
        seed,
        warmup,
        &mut scratch,
        hist,
        crate::timer::now,
    )
}

/// Syndromes on their way from core 0 to core 1 in a `stream` run: 64
/// shots of ~4 KB (the defect list has room for every check).
pub static CHANNEL: Channel<64> = Channel::new();

/// Core 1's working memory for `stream` (core 0's is SCRATCH).
static CONSUMER_SCRATCH: SpinLock<Scratch> = SpinLock::new(Scratch::new());

/// The hardware side of a `stream` run (core 0): publish `warmup` + `n`
/// shots on CHANNEL, one every `period` counter ticks.
#[allow(clippy::too_many_arguments)]
pub fn produce(
    code: Code,
    d: usize,
    p_ppm: u64,
    n: u64,
    seed: u64,
    warmup: u64,
    period: u64,
) -> ProducerReport {
    let mut scratch = SCRATCH.lock();
    stream::produce(
        code,
        d,
        p_ppm,
        n,
        seed,
        warmup,
        period,
        &mut scratch,
        &CHANNEL,
        crate::timer::now,
    )
}

/// The decoder side of a `stream` run (core 1): decode shots from CHANNEL
/// as they arrive. Returns the number of logical failures.
pub fn consume(
    code: Code,
    d: usize,
    n: u64,
    warmup: u64,
    latency: &mut Histogram,
    decode_time: &mut Histogram,
) -> u64 {
    let mut scratch = CONSUMER_SCRATCH.lock();
    stream::consume(
        code,
        d,
        n,
        warmup,
        &mut scratch,
        &CHANNEL,
        latency,
        decode_time,
        crate::timer::now,
    )
}

// -- mstream: one producer, several decoder cores ------------------------

/// Shots of an `mstream` run: 64 in flight at most, decoded in place by
/// whichever decoder core takes each one.
pub static POOL: Pool<64> = Pool::new();

/// Working memory of the decoder cores 1, 2 and 3 in an `mstream` run,
/// used only for a core whose arena couldn't be mapped at boot.
static WORKER_SCRATCH: [SpinLock<Scratch>; 3] = [const { SpinLock::new(Scratch::new()) }; 3];

/// Where each decoder core's Scratch lives in its cache-colored arena
/// (virtual address), set at boot by `use_arena`; 0 = no arena.
static ARENA_SCRATCH: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Put decoder core `core`'s (1..=3) mstream Scratch at `va`, the start of
/// its arena, which must be at least `size_of::<Scratch>()` bytes. Call once
/// per core, at boot, before the secondary cores start.
pub fn use_arena(core: usize, va: u64) {
    // Safety: the arena is mapped, page-aligned, big enough (checked by the
    // caller) and used by nothing else; only core `core` touches it later.
    unsafe { Scratch::init_at(va as *mut Scratch) };
    ARENA_SCRATCH[core - 1].store(va, Ordering::Release);
}

/// The `mstream`, `wstream` or `noise` run cores 2 and 3 should join: core 0 fills
/// it in and changes `order`; each idle core sees the new order and, if the run
/// uses it, decodes until the run ends, then counts itself `exited`.
///
/// The order is a single word, so that a core can't read half of one and half
/// of the next: the number of the run, what it is, and how many decoder cores are
/// in it, `number << 8 | what << 4 | cores`. A core that isn't in a run doesn't
/// report back, so core 0 may announce the next one while it is still reading.
struct Run {
    order: AtomicU64,
    code: AtomicU64, // 0: repetition, 1: surface; code and d are only for MSTREAM
    d: AtomicU64,
    exited: AtomicU64,
}

const MSTREAM: u64 = 0;
const WSTREAM: u64 = 1;
const NOISE: u64 = 2;
/// WSTREAM, and the core after the last decoder runs LOAD.
const WSTREAM_BUSY: u64 = 3;

/// What keeps a core busy in a `wstream ... busy` run.
pub static LOAD: Load = Load::new();

static RUN: Run = Run {
    order: AtomicU64::new(0),
    code: AtomicU64::new(0),
    d: AtomicU64::new(0),
    exited: AtomicU64::new(0),
};

/// The decoder side of an `mstream` run on `core` (1..=3): decode shots
/// from POOL until core 0 says stop. Returns the shots this core decoded.
pub fn pool_decode(core: usize, code: Code, d: usize) -> u64 {
    with_scratch(core, |scratch| decode_shots(core, code, d, scratch))
}

/// Call `f` with decoder core `core`'s own working memory: its colored arena,
/// or a static if that couldn't be mapped. Only from that core.
fn with_scratch<R>(core: usize, f: impl FnOnce(&mut Scratch) -> R) -> R {
    let va = ARENA_SCRATCH[core - 1].load(Ordering::Acquire);
    if va != 0 {
        // Safety: only core `core` ever uses its arena, and it does one run at
        // a time, so this is the only reference to it.
        f(unsafe { &mut *(va as *mut Scratch) })
    } else {
        f(&mut WORKER_SCRATCH[core - 1].lock())
    }
}

fn decode_shots(core: usize, code: Code, d: usize, scratch: &mut Scratch) -> u64 {
    pool::decode_worker(
        code,
        d,
        core - 1,
        scratch,
        &POOL,
        crate::timer::now,
        core::hint::spin_loop,
    )
}

/// Cores 2 and 3, for good: sleep (WFE, no interrupts) until core 0
/// announces a run, join it if it uses this core, repeat.
pub fn worker_loop(core: usize) -> ! {
    let mut seen = RUN.order.load(Ordering::Acquire);
    loop {
        let order = RUN.order.load(Ordering::Acquire);
        if order == seen {
            // Core 0 sends an event (SEV) after each announcement; a
            // spurious wake-up just loops.
            unsafe { core::arch::asm!("wfe", options(nomem, nostack)) };
            continue;
        }
        seen = order;
        let (what, cores) = (order >> 4 & 0xF, order & 0xF);
        if what == WSTREAM_BUSY && core as u64 == cores + 1 {
            LOAD.run(crate::timer::now);
            continue; // no decoder, so it isn't counted as one
        }
        if core as u64 <= cores {
            match what {
                WSTREAM | WSTREAM_BUSY => decode_windows(core),
                NOISE => crate::noise::run(core),
                _ => {
                    let code = if RUN.code.load(Ordering::Relaxed) == 0 {
                        Code::Repetition
                    } else {
                        Code::Surface
                    };
                    pool_decode(core, code, RUN.d.load(Ordering::Relaxed) as usize);
                }
            }
            RUN.exited.fetch_add(1, Ordering::Release);
        }
    }
}

/// Announce an `mstream` run of `code` at distance `d` to cores 2..=cores
/// (core 1 is started separately, through the job queue).
pub fn start_workers(code: Code, d: usize, cores: usize) {
    RUN.code
        .store((code == Code::Surface) as u64, Ordering::Relaxed);
    RUN.d.store(d as u64, Ordering::Relaxed);
    announce(MSTREAM, cores);
}

/// Announce a `wstream` run to cores 2..=cores, and if `busy`, to the core after
/// them, which gets LOAD to run.
pub fn start_window_workers(cores: usize, busy: bool) {
    announce(if busy { WSTREAM_BUSY } else { WSTREAM }, cores);
}

/// Announce a `noise` run to cores 2..=cores.
pub fn start_noise_workers(cores: usize) {
    announce(NOISE, cores);
}

/// Send the run described in RUN to cores 2..=cores.
fn announce(what: u64, cores: usize) {
    RUN.exited.store(0, Ordering::Relaxed);
    let number = (RUN.order.load(Ordering::Relaxed) >> 8) + 1; // only core 0 writes it
    let order = number << 8 | what << 4 | cores as u64;
    RUN.order.store(order, Ordering::Release); // publishes the above
                                               // No `nomem`: the compiler must not move the store past the event, or a core
                                               // could wake up, find nothing new and sleep through the run.
    unsafe { core::arch::asm!("dsb ish", "sev", options(nostack)) };
}

/// Cores 2 and up that have finished the current run.
pub fn workers_exited() -> u64 {
    RUN.exited.load(Ordering::Acquire)
}

/// The hardware side of an `mstream` run (core 0): publish `warmup` + `n`
/// shots into POOL, one every `period` counter ticks, and release them in
/// order as the decoder cores finish them. Returns the producer's report
/// and the logical failures.
#[allow(clippy::too_many_arguments)]
pub fn produce_pool(
    code: Code,
    d: usize,
    p_ppm: u64,
    n: u64,
    seed: u64,
    warmup: u64,
    period: u64,
    latency: &mut Histogram,
    decoded: &mut Histogram,
    decode_time: &mut Histogram,
) -> (ProducerReport, u64) {
    let mut scratch = SCRATCH.lock();
    pool::produce(
        code,
        d,
        p_ppm,
        n,
        seed,
        warmup,
        period,
        &mut scratch,
        &POOL,
        Times {
            latency,
            decoded,
            decode_time,
        },
        crate::timer::now,
    )
}

// -- wstream: windows of a detector error model, round by round -----------

/// The DEM that kernel/build.rs put into the image (a small repetition code without KRUST_DEM),
/// and its file name.
static DEM_TEXT: &str = include_str!(concat!(env!("OUT_DIR"), "/dem.txt"));
pub const DEM_NAME: &str = env!("KRUST_DEM_NAME");

/// Something that core 0 fills in before a run, and that every decoder core
/// only reads during one.
struct Table<T> {
    /// Where it is unless `moved_to` says otherwise.
    here: UnsafeCell<T>,
    /// With KRUST_LAYOUT: its address in memory that was mapped for it at boot. 0: not
    /// moved.
    moved_to: AtomicU64,
}

impl<T> Table<T> {
    const fn new(empty: T) -> Self {
        Self {
            here: UnsafeCell::new(empty),
            moved_to: AtomicU64::new(0),
        }
    }

    fn get(&self) -> *mut T {
        match self.moved_to.load(Ordering::Relaxed) {
            0 => self.here.get(),
            address => address as *mut T,
        }
    }
}

// Safety: `load` is the only place that writes, on core 0, between runs, when
// the decoder cores are idle. They are told about the run afterwards, through
// the job queue (core 1) or RUN.generation (cores 2 and 3), both of which are
// Release/Acquire, so they see everything that was written before.
unsafe impl<T: Sync> Sync for Table<T> {}

static DEM: Table<Dem> = Table::new(Dem::new());
static WINDOWS: Table<Windows> = Table::new(Windows::new());

/// Each logical qubit's rounds, and the clock they share.
static FEEDS: [Feed; MAX_FEEDS] = [const { Feed::new() }; MAX_FEEDS];
static CLOCK: Clock = Clock::new();

/// What each decoder core found, for core 0 to add up.
static WINDOW_LATENCY: [SpinLock<Histogram>; 3] = [const { SpinLock::new(Histogram::new()) }; 3];
static WINDOW_ONTIME: [SpinLock<Histogram>; 3] = [const { SpinLock::new(Histogram::new()) }; 3];
static WINDOW_DECODE: [SpinLock<Histogram>; 3] = [const { SpinLock::new(Histogram::new()) }; 3];
static WINDOW_TALLY: [SpinLock<Tally>; 3] = [const {
    SpinLock::new(Tally {
        fails: 0,
        windows: 0,
        waited: 0,
        counts: Counts::ZERO,
    })
}; 3];
/// Only filled if KRUST_SCHED is set (see decoder/src/options.rs).
static WINDOW_REACTION: [SpinLock<Histogram>; 3] = [const { SpinLock::new(Histogram::new()) }; 3];
/// What goes with each qubit from core to core, for KRUST_SCHED=shared or urgent and
/// for `wstream ... move`. For the latter also what each core found. Its times are in
/// WINDOW_LATENCY (stayed) and WINDOW_DECODE (moved).
static BATONS: [Baton; MAX_FEEDS] = [const { Baton::new() }; MAX_FEEDS];
static MOVE_TALLY: [SpinLock<Option<moving::Tally>>; 3] = [const { SpinLock::new(None) }; 3];
/// The run's seed if the qubits should change cores, or 0.
static MOVES: AtomicU64 = AtomicU64::new(0);
/// Whether the run's decoder cores should count events (see pmu.rs).
static COUNT: AtomicBool = AtomicBool::new(false);
/// The run's decoder cores, and logical qubits: qubit q is core q % CORES's.
static CORES: AtomicUsize = AtomicUsize::new(0);
static QUBITS: AtomicUsize = AtomicUsize::new(0);

/// The layout that this boot drew (KRUST_LAYOUT), for the shell to print.
static LAYOUT_SEED: AtomicU64 = AtomicU64::new(0);

/// Give the experiment, its windows and the decoder cores' working memory the places
/// that KRUST_LAYOUT asks for, or KRUST_COLORS, or neither. Once, at boot, before the
/// other cores start.
pub fn place_tables() {
    let pages = |bytes: usize| bytes.div_ceil(PAGE_SIZE as usize);
    let scratch = pages(core::mem::size_of::<Scratch>());
    let layout = options::LAYOUT.map(|layout| {
        // How long the firmware took is never quite the same.
        let seed = options::LAYOUT_SEED.unwrap_or_else(crate::timer::now);
        LAYOUT_SEED.store(seed, Ordering::Relaxed);
        move |table| Colors::new(layout, seed, table, CACHE_COLORS)
    });
    for core in 1..=3 {
        let place = if let Some(colors) = &layout {
            let mut colors = colors(core);
            mmu::map_arena(core, scratch, || colors.next_mask())
        } else {
            // Which of the 16 page colors the core's memory may have. By default all
            // of them, so the cores compete for the whole L2, as they do on Linux.
            // `make COLORS=1` gives each core a quarter of it.
            let mask = match options::COLORS {
                true => 0xF << (4 * core),
                false => 0xFFFF,
            };
            mmu::map_arena(core, scratch, || mask)
        };
        match place {
            Some(va) => {
                use_arena(core, va);
                println!("arena: core {} at {:#x}, {} pages", core, va, scratch);
                let name = ["core 1", "core 2", "core 3"][core - 1];
                PLACED.lock()[core - 1] = Some((name, va, scratch));
            }
            None => println!("arena: core {} failed (out of colored pages)", core),
        }
    }
    let Some(colors) = layout else {
        return;
    };
    for (table, name, moved_to, bytes) in [
        (0, "experiment", &DEM.moved_to, size_of::<Dem>()),
        (1, "windows", &WINDOWS.moved_to, size_of::<Windows>()),
    ] {
        let mut colors = colors(4 + table);
        // Zeroed pages are an empty `Dem`, and empty `Windows` (see their `init_at`).
        match mmu::map_shared(table, pages(bytes), || colors.next_mask()) {
            Some(va) => {
                moved_to.store(va, Ordering::Relaxed);
                PLACED.lock()[3 + table] = Some((name, va, pages(bytes)));
                println!("{}: at {:#x}, {} pages", name, va, pages(bytes));
            }
            None => println!("{}: not moved (out of pages)", name),
        }
    }
    print_layout();
}

/// What `place_tables` mapped: each table's name, address and pages.
static PLACED: SpinLock<[Option<(&str, u64, usize)>; 5]> = SpinLock::new([None; 5]);

/// The shell's `tables`: where each of those tables really is, page by page, as the MMU
/// sees it. A digit for each page, its color in hexadecimal. smoke.py checks them.
pub fn print_tables() {
    const WORDS: usize = (RAM_SIZE / PAGE_SIZE) as usize / 64;
    static SEEN: SpinLock<[u64; WORDS]> = SpinLock::new([0; WORDS]);
    let mut seen = SEEN.lock();
    seen.fill(0);
    for (name, va, pages) in PLACED.lock().iter().flatten() {
        print!("{}: {} pages, colors", name, pages);
        for p in 0..*pages {
            if p % 64 == 0 {
                print!("\r\n  ");
            }
            let va = va + p as u64 * PAGE_SIZE;
            let Ok(there) = mmu::translate(va, mmu::Access::Write) else {
                println!("\r\n{:#x} is not mapped!", va);
                return;
            };
            let page = ((there.pa - RAM_BASE) / PAGE_SIZE) as usize;
            if seen[page / 64] >> (page % 64) & 1 == 1 {
                println!("\r\n{:#x} is there twice!", there.pa);
                return;
            }
            seen[page / 64] |= 1 << (page % 64);
            print!("{:x}", crate::pmm::color_of(there.pa));
        }
        print!("\r\n");
    }
    print_layout();
}

/// Say which layout this is, if it's a random one: with every run, so that a log has it.
pub fn print_layout() {
    let what = match options::LAYOUT {
        None => return,
        Some(Layout::Shift) => "shift (each table in one piece, from a random place on)",
        Some(Layout::Scatter) => "scatter (every page at a random place)",
    };
    let seed = LAYOUT_SEED.load(Ordering::Relaxed);
    println!("layout: {}, seed {}", what, seed);
}

/// Get the tables ready for a `wstream` run: parse the DEM, the first time, and
/// cut it into windows. Prints what is wrong if it can't. Core 0 only, with no
/// run going on.
pub fn load(commit: usize, buffer: usize) -> Option<(&'static Dem, &'static Windows)> {
    // Safety: see `Table`. The references made here end before the shared ones
    // returned below begin.
    unsafe {
        let dem = &mut *DEM.get();
        if dem.n_detectors() == 0 {
            if let Err(e) = dem.parse(DEM_TEXT) {
                crate::println!("{}: {}", DEM_NAME, e);
                return None;
            }
        }
        if let Err(e) = (*WINDOWS.get()).build(dem, commit, buffer) {
            crate::println!("windows of {} + {} rounds: {}", commit, buffer, e);
            return None;
        }
        Some((&*DEM.get(), &*WINDOWS.get()))
    }
}

/// Before a `wstream` run, and before any of its `cores` decoder cores starts.
/// They share out `qubits` logical qubits between them, unless `moves` holds the run's
/// seed: then each has one, and which one changes at random.
pub fn prepare_windows(cores: usize, qubits: usize, count: bool, moves: Option<u64>) {
    // published with the run, like DEM
    COUNT.store(count, Ordering::Relaxed);
    MOVES.store(moves.unwrap_or(0), Ordering::Relaxed);
    BATONS.iter().for_each(Baton::reset);
    CORES.store(cores, Ordering::Relaxed);
    QUBITS.store(qubits, Ordering::Relaxed);
    CLOCK.prepare();
}

/// The decoder side of a `wstream` run on `core` (1..=3): decode the windows of
/// this core's logical qubits until core 0 says stop.
pub fn decode_windows(core: usize) {
    if MOVES.load(Ordering::Relaxed) != 0 {
        return decode_moving(core);
    }
    // Safety: see `Table`; a run is on.
    let (dem, windows) = unsafe { (&*DEM.get(), &*WINDOWS.get()) };
    let mut latency = WINDOW_LATENCY[core - 1].lock();
    let mut on_time = WINDOW_ONTIME[core - 1].lock();
    let mut decode_time = WINDOW_DECODE[core - 1].lock();
    let mut reaction = WINDOW_REACTION[core - 1].lock();
    latency.reset();
    on_time.reset();
    decode_time.reset();
    reaction.reset();
    let mut pmu = COUNT.load(Ordering::Relaxed).then(Pmu::start);
    let count = || pmu.as_mut().map_or(Counts::ZERO, Pmu::read);
    let qubits = QUBITS.load(Ordering::Relaxed);
    let cores = CORES.load(Ordering::Relaxed);
    let tally = with_scratch(core, |scratch| match SCHED {
        None | Some(Sched::Pinned) => rounds::decode_feeds(
            dem,
            windows,
            &FEEDS[..qubits],
            core - 1,
            cores,
            &CLOCK,
            scratch,
            &mut latency,
            &mut on_time,
            &mut decode_time,
            &mut reaction,
            crate::timer::now,
            core::hint::spin_loop,
            count,
        ),
        Some(sched) => shared::decode_shared(
            dem,
            windows,
            &FEEDS[..qubits],
            &BATONS[..qubits],
            core - 1,
            cores,
            sched == Sched::Urgent,
            &CLOCK,
            scratch,
            &mut latency,
            &mut on_time,
            &mut decode_time,
            &mut reaction,
            crate::timer::now,
            core::hint::spin_loop,
            count,
        ),
    });
    *WINDOW_TALLY[core - 1].lock() = tally;
}

/// The decoder side of a `wstream ... move` run on `core` (1..=3): decode windows
/// of whichever qubit it gets, and time them.
fn decode_moving(core: usize) {
    // Safety: see `Table`; a run is on.
    let (dem, windows) = unsafe { (&*DEM.get(), &*WINDOWS.get()) };
    let qubits = QUBITS.load(Ordering::Relaxed);
    let mut stayed = WINDOW_LATENCY[core - 1].lock();
    let mut moved = WINDOW_DECODE[core - 1].lock();
    stayed.reset();
    moved.reset();
    let tally = with_scratch(core, |scratch| {
        moving::decode_moving(
            dem,
            windows,
            &FEEDS[..qubits],
            &BATONS[..qubits],
            core - 1,
            &CLOCK,
            MOVES.load(Ordering::Relaxed),
            scratch,
            &mut stayed,
            &mut moved,
            crate::timer::now,
            core::hint::spin_loop,
        )
    });
    *MOVE_TALLY[core - 1].lock() = Some(tally);
}

/// After a `wstream ... move` run on `cores` decoder cores: add up what they
/// counted, and put their times together in the histograms.
pub fn collect_moves(cores: usize, stayed: &mut Histogram, moved: &mut Histogram) -> moving::Tally {
    stayed.reset();
    moved.reset();
    let mut tally = moving::Tally::default();
    for c in 0..cores {
        stayed.merge(&WINDOW_LATENCY[c].lock());
        moved.merge(&WINDOW_DECODE[c].lock());
        tally.add(MOVE_TALLY[c].lock().take().unwrap_or_default());
    }
    tally
}

/// The hardware side of a `wstream` run (core 0), as `prepare_windows` was told.
pub fn produce_rounds(
    dem: &Dem,
    windows: &Windows,
    n: u64,
    seed: u64,
    warmup: u64,
    period: u64,
) -> Punctuality {
    let mut scratch = SCRATCH.lock();
    rounds::produce(
        dem,
        windows,
        &FEEDS[..QUBITS.load(Ordering::Relaxed)],
        CORES.load(Ordering::Relaxed),
        &CLOCK,
        n,
        seed,
        warmup,
        period,
        &mut scratch,
        crate::timer::now,
    )
}

/// After a `wstream` run on `cores` decoder cores: add up what they counted,
/// and put their times together in the histograms.
pub fn collect_windows(
    cores: usize,
    latency: &mut Histogram,
    on_time: &mut Histogram,
    decode_time: &mut Histogram,
    reaction: &mut Histogram,
) -> Tally {
    latency.reset();
    on_time.reset();
    decode_time.reset();
    reaction.reset();
    let mut tally = Tally::default();
    for c in 0..cores {
        latency.merge(&WINDOW_LATENCY[c].lock());
        on_time.merge(&WINDOW_ONTIME[c].lock());
        decode_time.merge(&WINDOW_DECODE[c].lock());
        reaction.merge(&WINDOW_REACTION[c].lock());
        tally.add(*WINDOW_TALLY[c].lock());
    }
    tally
}
