use core::ptr::read_volatile;

pub static PROBE_ACTIVE: AtomicBool = AtomicBool::new(false);
pub static PROBE_FAULTED: AtomicBool = AtomicBool::new(false);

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
