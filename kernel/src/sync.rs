use core::arch::asm;
use core::cell::UnsafeCell;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, Ordering};

/// A spinlock that owns the data it protects.
///
/// The only way to reach the data is `lock()` (or `lock_irqsave()`), which
/// returns a guard; the lock is released when the guard is dropped.
/// Not reentrant: calling lock() twice on the same core deadlocks.
pub struct SpinLock<T> {
    locked: AtomicBool,
    data: UnsafeCell<T>,
}

// Safe to share between cores: the lock guarantees at most one guard (and so
// at most one &mut T) exists at a time. T: Send because the data effectively
// moves between whichever cores take the lock.
unsafe impl<T: Send> Sync for SpinLock<T> {}

impl<T> SpinLock<T> {
    pub const fn new(value: T) -> Self {
        Self {
            locked: AtomicBool::new(false),
            data: UnsafeCell::new(value),
        }
    }

    /// Spin until the lock is free, take it, and return a guard.
    ///
    /// Do NOT use for data an interrupt handler on the same core also locks;
    /// use lock_irqsave() for that.
    pub fn lock(&self) -> SpinLockGuard<'_, T> {
        self.acquire();
        SpinLockGuard { lock: self }
    }

    /// Mask IRQs on this core, then take the lock. The guard restores the
    /// previous IRQ mask (not unconditionally unmasking) when dropped.
    pub fn lock_irqsave(&self) -> SpinLockIrqGuard<'_, T> {
        let daif: u64;
        unsafe {
            asm!(
                "mrs {daif}, DAIF",      // save current mask state
                "msr DAIFSet, #2",       // mask IRQs (I bit)
                daif = out(reg) daif,
                // No `nomem`: the compiler must not move memory accesses
                // (the critical section) across the masking.
                options(nostack, preserves_flags),
            );
        }
        self.acquire();
        SpinLockIrqGuard {
            lock: self,
            saved_daif: daif,
        }
    }

    // Test-and-test-and-set: only attempt the (exclusive) compare_exchange
    // when a plain read says the lock looks free, so waiting cores share the
    // cache line instead of fighting over it.
    fn acquire(&self) {
        while self
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            while self.locked.load(Ordering::Relaxed) {
                core::hint::spin_loop();
            }
        }
    }

    /// Take the lock away from whoever holds it.
    ///
    /// # Safety
    /// Only when the kernel is about to stop for good. If this core holds the
    /// lock, waiting for it would be for ever; if another does, both now have
    /// the data.
    pub unsafe fn break_open(&self) {
        self.release();
    }

    // Release pairs with the next holder's Acquire: everything written while
    // holding the lock is visible to whoever takes it next.
    fn release(&self) {
        self.locked.store(false, Ordering::Release);
    }
}

/// Proof that the lock is held. Use it like &T / &mut T.
pub struct SpinLockGuard<'a, T> {
    lock: &'a SpinLock<T>,
}

impl<T> Deref for SpinLockGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        unsafe { &*self.lock.data.get() }
    }
}

impl<T> DerefMut for SpinLockGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        unsafe { &mut *self.lock.data.get() }
    }
}

impl<T> Drop for SpinLockGuard<'_, T> {
    fn drop(&mut self) {
        self.lock.release();
    }
}

/// Like SpinLockGuard, but also restores this core's IRQ mask on drop.
pub struct SpinLockIrqGuard<'a, T> {
    lock: &'a SpinLock<T>,
    saved_daif: u64,
}

impl<T> Deref for SpinLockIrqGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        unsafe { &*self.lock.data.get() }
    }
}

impl<T> DerefMut for SpinLockIrqGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        unsafe { &mut *self.lock.data.get() }
    }
}

impl<T> Drop for SpinLockIrqGuard<'_, T> {
    fn drop(&mut self) {
        // Release the lock first, THEN restore the IRQ mask: if we unmasked
        // first, a pending IRQ could run while we still hold the lock.
        self.lock.release();
        unsafe {
            asm!(
                "msr DAIF, {daif}",
                daif = in(reg) self.saved_daif,
                options(nostack, preserves_flags),
            );
        }
    }
}

// TODO(test, P2): two cores adding to one counter under a SpinLock lose no
// updates; and lock_irqsave puts back the mask it found, so taking it with
// interrupts already masked must not unmask them.
//
// TODO(test, P2): a panic while this core holds UART_LOCK hangs silently. The
// panic handler prints, printing takes the lock, and the lock isn't reentrant.
// The same goes for a fault inside println!. Make the handler write to the UART
// without the lock (or break it), then test it by panicking in a print.
