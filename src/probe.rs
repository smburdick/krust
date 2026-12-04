use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering, compiler_fence};


static PROBE_ACTIVE: AtomicBool = AtomicBool::new(false);
static PROBE_FAULTED: AtomicBool = AtomicBool::new(false);
static FAULT_DFSC: AtomicU64 = AtomicU64::new(0);

// Try to read from the address. Return None if faults
pub fn probe_read_u32(addr: usize) -> Result<u32, u64> {
    PROBE_FAULTED.store(false, Ordering::SeqCst);
    PROBE_ACTIVE.store(true, Ordering::SeqCst); // fault is expected
    compiler_fence(Ordering::SeqCst);
    let val = unsafe {
        read_volatile(addr as *const u32)
    };
    compiler_fence(Ordering::SeqCst);
    PROBE_ACTIVE.store(false, Ordering::SeqCst);
    if PROBE_FAULTED.load(Ordering::SeqCst) {
        Err(FAULT_DFSC.load(Ordering::SeqCst))
    } else {
        Ok(val)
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

pub fn handle_fault(esr: u64) -> bool {
    FAULT_DFSC.store(esr & 0x3F, Ordering::SeqCst);
    if PROBE_ACTIVE.load(Ordering::SeqCst) {
        PROBE_FAULTED.store(true, Ordering::SeqCst);
        true
    } else {
        false
    }
}
