use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, Ordering, compiler_fence};


static PROBE_ACTIVE: AtomicBool = AtomicBool::new(false);
static PROBE_FAULTED: AtomicBool = AtomicBool::new(false);

// Try to read from the address. Return None if faults
pub fn probe_read_u32(addr: usize) -> Option<u32> {
    PROBE_FAULTED.store(false, Ordering::SeqCst);
    PROBE_ACTIVE.store(true, Ordering::SeqCst); // fault is expected
    compiler_fence(Ordering::SeqCst);
    let val = unsafe {
        read_volatile(addr as *const u32)
    };
    compiler_fence(Ordering::SeqCst);
    PROBE_ACTIVE.store(false, Ordering::SeqCst);
    if PROBE_FAULTED.load(Ordering::SeqCst) {
        None
    } else {
        Some(val)
    }
}

pub fn probe_write_u32(addr: usize, val: u32) -> bool {
    PROBE_FAULTED.store(false, Ordering::SeqCst);
    PROBE_ACTIVE.store(true, Ordering::SeqCst); // fault is expected
    compiler_fence(Ordering::SeqCst);
    unsafe {
        write_volatile(addr as *mut u32, val as u32)
    };
    compiler_fence(Ordering::SeqCst);
    PROBE_ACTIVE.store(false, Ordering::SeqCst);
    if PROBE_FAULTED.load(Ordering::SeqCst) {
        false
    } else {
        true
    }
}

pub fn handle_fault() -> bool {
    if PROBE_ACTIVE.load(Ordering::SeqCst) {
        PROBE_FAULTED.store(true, Ordering::SeqCst);
        true
    } else {
        false
    }
}
