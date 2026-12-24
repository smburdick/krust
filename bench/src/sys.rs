//! Linux system calls the bench needs, declared by hand (no libc crate).
//! On other systems (e.g. macOS) the tuning calls report "unsupported" and
//! the bench runs untuned.

use std::io;

#[cfg(target_os = "linux")]
mod imp {
    use std::ffi::{c_char, c_int, c_long, c_ulong, c_void};
    use std::io;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::FileExt;

    #[repr(C)]
    struct SchedParam {
        sched_priority: c_int,
    }

    /// The beginning of `struct perf_event_attr`; the kernel takes what is
    /// missing for 0. See perf_event_open(2).
    #[repr(C)]
    #[derive(Default)]
    struct PerfEventAttr {
        kind: u32,
        size: u32,
        config: u64,
        sample_period: u64,
        sample_type: u64,
        read_format: u64,
        flags: u64,
        wakeup_events: u32,
        bp_type: u32,
        config1: u64,
        config2: u64,
    }

    extern "C" {
        fn getpid() -> c_int;
        fn mount(
            source: *const c_char,
            target: *const c_char,
            fstype: *const c_char,
            flags: c_ulong,
            data: *const c_void,
        ) -> c_int;
        fn sched_setaffinity(pid: c_int, size: usize, mask: *const u8) -> c_int;
        // pthread_t is a pointer (musl) or unsigned long (glibc): 64 bits either way
        fn pthread_self() -> usize;
        fn pthread_setschedparam(thread: usize, policy: c_int, param: *const SchedParam) -> c_int;
        fn pthread_getschedparam(
            thread: usize,
            policy: *mut c_int,
            param: *mut SchedParam,
        ) -> c_int;
        fn sched_getcpu() -> c_int;
        fn mlockall(flags: c_int) -> c_int;
        fn sync();
        fn reboot(cmd: c_int) -> c_int;
        fn syscall(number: c_long, ...) -> c_long;
        fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
        fn close(fd: c_int) -> c_int;
        fn getrusage(who: c_int, usage: *mut c_long) -> c_int;
        fn sysconf(name: c_int) -> c_long;
        fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
        fn mmap(
            addr: *mut c_void,
            len: usize,
            prot: c_int,
            flags: c_int,
            fd: c_int,
            offset: i64,
        ) -> *mut c_void;
    }

    const SCHED_FIFO: c_int = 1;
    const MCL_CURRENT: c_int = 1;
    const MCL_FUTURE: c_int = 2;
    const RB_POWER_OFF: c_int = 0x4321_fedc_u32 as c_int;

    #[cfg(target_arch = "aarch64")]
    const SYS_PERF_EVENT_OPEN: c_long = 241;
    #[cfg(target_arch = "x86_64")]
    const SYS_PERF_EVENT_OPEN: c_long = 298;
    const PERF_FLAG_FD_CLOEXEC: c_ulong = 8;
    const PERF_FORMAT_TOTAL_TIME_ENABLED: u64 = 1;
    const PERF_FORMAT_TOTAL_TIME_RUNNING: u64 = 2;
    const PERF_FORMAT_GROUP: u64 = 8;
    const ATTR_PINNED: u64 = 1 << 2; // on the processor all the time, or not at all
    const ATTR_EXCLUDE_HV: u64 = 1 << 6;

    /// Event counters of the calling thread, all read at one moment. They
    /// count the kernel's work on its behalf too, interrupts included: that is
    /// part of what running on Linux costs.
    pub struct Counters {
        fds: Vec<c_int>, // the first leads the group
    }

    impl Counters {
        /// `kind` is one of perf's PERF_TYPE_ numbers, and `events` are
        /// numbers in it. At most `MAX`.
        pub fn open(kind: u32, events: &[u64]) -> io::Result<Self> {
            assert!((1..=Self::MAX).contains(&events.len()));
            let mut counters = Counters { fds: Vec::new() };
            for &config in events {
                let leader = counters.fds.first().copied();
                let attr = PerfEventAttr {
                    kind,
                    size: size_of::<PerfEventAttr>() as u32,
                    config,
                    read_format: PERF_FORMAT_GROUP
                        | PERF_FORMAT_TOTAL_TIME_ENABLED
                        | PERF_FORMAT_TOTAL_TIME_RUNNING,
                    flags: ATTR_EXCLUDE_HV | if leader.is_none() { ATTR_PINNED } else { 0 },
                    ..Default::default()
                };
                let (this_thread, any_cpu): (c_int, c_int) = (0, -1);
                let fd = unsafe {
                    syscall(
                        SYS_PERF_EVENT_OPEN,
                        &attr as *const PerfEventAttr,
                        this_thread,
                        any_cpu,
                        leader.unwrap_or(-1),
                        PERF_FLAG_FD_CLOEXEC,
                    )
                };
                if fd < 0 {
                    return Err(io::Error::last_os_error()); // drop closes the others
                }
                counters.fds.push(fd as c_int);
            }
            Ok(counters)
        }

        pub const MAX: usize = 7;

        /// The counts so far, in the order of `events`.
        pub fn read(&self) -> io::Result<[u64; Self::MAX]> {
            // how many, time enabled, time counting, and the counts
            let mut buf = [0u64; 3 + Self::MAX];
            let len = (3 + self.fds.len()) * 8;
            let got = unsafe { read(self.fds[0], buf.as_mut_ptr().cast(), len) };
            if got < 0 {
                return Err(io::Error::last_os_error());
            }
            // Nothing to read: the processor doesn't have this many counters.
            // Less time counting than enabled: something else used them.
            if got as usize != len || buf[1] != buf[2] {
                return Err(io::Error::other(
                    "the counters weren't counting all the time",
                ));
            }
            Ok(std::array::from_fn(|i| buf[3 + i]))
        }
    }

    impl Drop for Counters {
        fn drop(&mut self) {
            for &fd in &self.fds {
                unsafe { close(fd) };
            }
        }
    }

    fn check(ret: c_int) -> io::Result<()> {
        if ret == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub fn is_pid1() -> bool {
        unsafe { getpid() == 1 }
    }

    pub fn mount_proc() -> io::Result<()> {
        let s = c"proc".as_ptr();
        check(unsafe { mount(s, c"/proc".as_ptr(), s, 0, std::ptr::null()) })
    }

    pub fn pin_to_cpu(cpu: usize) -> io::Result<()> {
        let mut mask = [0u8; 128]; // cpu_set_t: 1024 bits
        if cpu >= mask.len() * 8 {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        mask[cpu / 8] |= 1 << (cpu % 8);
        check(unsafe { sched_setaffinity(0, mask.len(), mask.as_ptr()) })
    }

    /// Make the calling thread SCHED_FIFO. Not sched_setscheduler(): musl
    /// implements that as a stub that always fails with ENOSYS (POSIX gives
    /// it a per-process meaning Linux doesn't have). The pthread call sets
    /// the calling thread's policy on both musl and glibc, and we read it
    /// back to be sure.
    pub fn set_fifo(priority: i32) -> io::Result<()> {
        let p = SchedParam {
            sched_priority: priority,
        };
        let err = unsafe { pthread_setschedparam(pthread_self(), SCHED_FIFO, &p) };
        if err != 0 {
            return Err(io::Error::from_raw_os_error(err)); // returned, not errno
        }
        let (mut policy, mut got) = (-1, SchedParam { sched_priority: -1 });
        let err = unsafe { pthread_getschedparam(pthread_self(), &mut policy, &mut got) };
        if err != 0 {
            return Err(io::Error::from_raw_os_error(err));
        }
        if policy != SCHED_FIFO || got.sched_priority != priority {
            return Err(io::Error::other(format!(
                "policy reads back as {policy}, priority {}",
                got.sched_priority
            )));
        }
        Ok(())
    }

    /// Make the calling thread an ordinary one again (SCHED_OTHER). A thread
    /// starts with the policy of the one that made it.
    pub fn set_ordinary() -> io::Result<()> {
        let p = SchedParam { sched_priority: 0 };
        match unsafe { pthread_setschedparam(pthread_self(), 0, &p) } {
            0 => Ok(()),
            err => Err(io::Error::from_raw_os_error(err)),
        }
    }

    pub fn lock_memory() -> io::Result<()> {
        check(unsafe { mlockall(MCL_CURRENT | MCL_FUTURE) })
    }

    /// `struct dma_heap_allocation_data`, see linux/dma-heap.h.
    #[repr(C)]
    struct HeapAllocation {
        len: u64,
        fd: u32,
        fd_flags: u32,
        heap_flags: u64,
    }

    /// `len` bytes of contiguous physical memory, for the rest of the program.
    /// They come from the area that Linux keeps for devices that need such
    /// memory, through the heap that hands it out to programs. It's ordinary
    /// cached memory in ordinary pages, so only the place differs.
    pub fn contiguous(len: usize) -> io::Result<*mut u8> {
        const NAMES: [&str; 3] = ["linux,cma", "default_cma_region", "reserved"];
        const DMA_HEAP_IOCTL_ALLOC: c_ulong = 0xC018_4800; // _IOWR('H', 0, HeapAllocation)
        const O_RDWR_CLOEXEC: u32 = 0o2 | 0o2000000;
        const PROT_READ_WRITE: c_int = 1 | 2;
        const MAP_SHARED: c_int = 1;

        let heap = NAMES
            .iter()
            .map(|name| std::fs::File::open(format!("/dev/dma_heap/{name}")))
            .reduce(|found, next| found.or(next))
            .unwrap()?;
        let mut data = HeapAllocation {
            len: len as u64,
            fd: 0,
            fd_flags: O_RDWR_CLOEXEC,
            heap_flags: 0,
        };
        // Safety: the struct is the one that the request takes, and the file
        // descriptor stays open, as the memory is for the whole program.
        unsafe {
            check(ioctl(heap.as_raw_fd(), DMA_HEAP_IOCTL_ALLOC, &mut data))?;
            let (none, fd) = (std::ptr::null_mut(), data.fd as c_int);
            let p = mmap(none, len, PROT_READ_WRITE, MAP_SHARED, fd, 0);
            if p as isize == -1 {
                return Err(io::Error::last_os_error());
            }
            // Write to every page now. mlockall doesn't do that for this memory, and
            // the run must not stop for a page fault.
            std::ptr::write_bytes(p as *mut u8, 0, len);
            Ok(p as *mut u8)
        }
    }

    /// How many contiguous pieces of physical memory the pages of `at..at + len`
    /// lie in. `None` if Linux doesn't tell (only root may know).
    pub fn physical_pieces(at: usize, len: usize) -> Option<usize> {
        const SC_PAGESIZE: c_int = 30;
        let page = unsafe { sysconf(SC_PAGESIZE) } as usize;
        let (first, last) = (at / page, (at + len - 1) / page);
        let mut entries = vec![0u8; (last - first + 1) * 8]; // one u64 per page
        let map = std::fs::File::open("/proc/self/pagemap").ok()?;
        map.read_exact_at(&mut entries, first as u64 * 8).ok()?;
        let frame = |e: &[u8]| {
            let e = u64::from_le_bytes(e.try_into().unwrap());
            // bit 63: in memory; bits 0 to 54: the page frame's number, 0 if hidden
            (e >> 63 == 1)
                .then_some(e & ((1 << 55) - 1))
                .filter(|&f| f != 0)
        };
        let frames: Option<Vec<u64>> = entries.chunks_exact(8).map(frame).collect();
        let frames = frames?;
        Some(1 + frames.windows(2).filter(|w| w[1] != w[0] + 1).count())
    }

    pub fn current_cpu() -> Option<usize> {
        let c = unsafe { sched_getcpu() };
        (c >= 0).then_some(c as usize)
    }

    /// How often the calling thread has been taken off its CPU for another one.
    pub fn times_preempted() -> u64 {
        // struct rusage: two struct timeval, then 14 numbers, of which this is the
        // last. (musl adds 16 that are reserved.)
        const RUSAGE_THREAD: c_int = 1;
        const RU_NIVCSW: usize = 17;
        let mut usage: [c_long; 34] = [0; 34];
        // Safety: `usage` is at least as large as either C library's struct.
        match unsafe { getrusage(RUSAGE_THREAD, usage.as_mut_ptr()) } {
            0 => usage[RU_NIVCSW] as u64,
            _ => 0,
        }
    }

    pub fn power_off() -> ! {
        unsafe {
            sync();
            reboot(RB_POWER_OFF);
        }
        loop {
            std::thread::park(); // reboot only fails without CAP_SYS_BOOT
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use std::io;

    fn unsupported() -> io::Result<()> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
    pub fn is_pid1() -> bool {
        false
    }
    pub fn mount_proc() -> io::Result<()> {
        unsupported()
    }
    pub fn pin_to_cpu(_cpu: usize) -> io::Result<()> {
        unsupported()
    }
    pub fn set_fifo(_priority: i32) -> io::Result<()> {
        unsupported()
    }
    pub fn set_ordinary() -> io::Result<()> {
        unsupported()
    }
    pub fn lock_memory() -> io::Result<()> {
        unsupported()
    }
    pub fn contiguous(_len: usize) -> io::Result<*mut u8> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
    pub fn physical_pieces(_at: usize, _len: usize) -> Option<usize> {
        None
    }
    pub fn current_cpu() -> Option<usize> {
        None
    }
    pub fn times_preempted() -> u64 {
        0
    }
    pub fn power_off() -> ! {
        std::process::exit(0)
    }

    pub struct Counters(());
    impl Counters {
        pub const MAX: usize = 7;
        pub fn open(_kind: u32, _events: &[u64]) -> io::Result<Self> {
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }
        pub fn read(&self) -> io::Result<[u64; Self::MAX]> {
            Err(io::Error::from(io::ErrorKind::Unsupported))
        }
    }
}

pub use imp::*;

/// Counters for the calling thread of what `decoder::counters` lists: cycles,
/// then its `EVENTS`. The numbers are ARM's.
pub fn arm_counters() -> io::Result<Counters> {
    if !cfg!(target_arch = "aarch64") {
        return Err(io::Error::from(io::ErrorKind::Unsupported));
    }
    const PERF_TYPE_RAW: u32 = 4; // the processor's own numbers
    const CPU_CYCLES: u64 = 0x11;
    let mut events = [CPU_CYCLES; Counters::MAX];
    for (e, (number, _)) in events[1..].iter_mut().zip(decoder::counters::EVENTS) {
        *e = number as u64;
    }
    Counters::open(PERF_TYPE_RAW, &events)
}

/// Real-time throttling stops SCHED_FIFO tasks for 50 ms out of every
/// second by default, which would show up as a huge latency tail. Turn it
/// off (needs root; this is what `sched_rt_runtime_us = -1` means).
pub fn disable_rt_throttling() -> io::Result<()> {
    std::fs::write("/proc/sys/kernel/sched_rt_runtime_us", "-1")
}

/// Per-IRQ, per-CPU interrupt counts from /proc/interrupts.
pub struct Interrupts {
    pub ncpu: usize,
    pub rows: Vec<(String, Vec<u64>, String)>, // (irq, counts per cpu, description)
}

pub fn interrupts() -> Option<Interrupts> {
    let text = std::fs::read_to_string("/proc/interrupts").ok()?;
    let mut lines = text.lines();
    let ncpu = lines.next()?.split_whitespace().count();
    let mut rows = Vec::new();
    for line in lines {
        let mut tok = line.split_whitespace();
        let Some(irq) = tok.next() else { continue };
        let mut counts = Vec::with_capacity(ncpu);
        let mut rest = Vec::new();
        for t in tok {
            match t.parse::<u64>() {
                Ok(v) if counts.len() < ncpu && rest.is_empty() => counts.push(v),
                _ => rest.push(t),
            }
        }
        counts.resize(ncpu, 0);
        rows.push((
            irq.trim_end_matches(':').to_string(),
            counts,
            rest.join(" "),
        ));
    }
    Some(Interrupts { ncpu, rows })
}

/// (voluntary, involuntary) context switches of this process so far.
pub fn context_switches() -> Option<(u64, u64)> {
    let text = std::fs::read_to_string("/proc/self/status").ok()?;
    let field = |name: &str| -> Option<u64> {
        text.lines()
            .find(|l| l.starts_with(name))?
            .split_whitespace()
            .nth(1)?
            .parse()
            .ok()
    };
    Some((
        field("voluntary_ctxt_switches")?,
        field("nonvoluntary_ctxt_switches")?,
    ))
}

// TODO(test, P2): split `interrupts` into reading the file and parsing the
// text, then test the parsing on /proc/interrupts saved from the Pi: rows with
// fewer columns than CPUs (Err:), IPI rows, and descriptions with numbers in
// them. The paper's claim about which cores were interrupted rests on it.

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::Counters;

    /// Events that Linux counts itself, so any machine has them: page faults,
    /// and those of them that needed no disk. Here that's all.
    #[test]
    fn a_group_of_counters() {
        const PERF_TYPE_SOFTWARE: u32 = 1;
        const PAGE_FAULTS: u64 = 2;
        const PAGE_FAULTS_MIN: u64 = 5;
        let events = [PAGE_FAULTS, PAGE_FAULTS_MIN];
        let counters = match Counters::open(PERF_TYPE_SOFTWARE, &events) {
            Ok(c) => c,
            Err(e) => return eprintln!("skipped: no perf events here ({e})"),
        };
        let before = counters.read().unwrap();
        let mut pages = vec![0u8; 4096 * 1000];
        for p in pages.chunks_mut(4096) {
            p[0] = 1; // touches it for the first time
        }
        std::hint::black_box(&pages);
        let after = counters.read().unwrap();
        assert!(after[0] > before[0], "no page faults");
        assert_eq!(after[0] - before[0], after[1] - before[1]);
        assert_eq!(after[2..], [0; 5]);
    }
}
