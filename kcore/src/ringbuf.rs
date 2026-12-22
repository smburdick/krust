use core::cell::UnsafeCell;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicUsize, Ordering};

/// Lock-free single-producer / single-consumer ring buffer of N elements.
///
/// Exactly one context may call `push` and exactly one may call `pop`.
/// `head` is written only by the producer, `tail` only by the consumer;
/// both grow without wrapping and are reduced mod N to find a slot.
pub struct RingBuffer<T: Copy, const N: usize> {
    // Slots start uninitialized: for a generic T there is no "zero" value to
    // fill them with in a const fn. A slot is only read after push wrote it.
    data: UnsafeCell<MaybeUninit<[T; N]>>,
    head: AtomicUsize, // next slot to write (producer)
    tail: AtomicUsize, // next slot to read (consumer)
}

impl<T: Copy, const N: usize> RingBuffer<T, N> {
    pub const fn new() -> Self {
        Self {
            data: UnsafeCell::new(MaybeUninit::uninit()),
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
        }
    }

    /// Raw pointer to slot `index % N`.
    fn slot(&self, index: usize) -> *mut T {
        (self.data.get() as *mut T).wrapping_add(index % N)
    }

    /// Producer side. Returns false (and drops `value`) if the buffer is full.
    pub fn push(&self, value: T) -> bool {
        let head = self.head.load(Ordering::Relaxed); // our own index
        let tail = self.tail.load(Ordering::Acquire); // consumer's: has it finished reading the slot?
        if head.wrapping_sub(tail) == N {
            return false; // full
        }
        unsafe { core::ptr::write(self.slot(head), value) };
        self.head.store(head + 1, Ordering::Release); // publish the element
        true
    }

    /// Consumer side. Returns None if the buffer is empty.
    pub fn pop(&self) -> Option<T> {
        let head = self.head.load(Ordering::Acquire); // producer's: element is visible
        let tail = self.tail.load(Ordering::Relaxed); // our own index
        if head == tail {
            return None; // empty
        }
        // Safe: slots in [tail, head) were written by push before head was published.
        let value = unsafe { core::ptr::read(self.slot(tail)) };
        self.tail.store(tail + 1, Ordering::Release); // free the slot
        Some(value)
    }
}

// Safety: single producer, single consumer (see each static's declaration for
// who they are). The Acquire/Release pairs on head/tail order every slot
// access, so the producer and consumer never touch the same slot at once.
unsafe impl<T: Copy + Send, const N: usize> Sync for RingBuffer<T, N> {}

impl<T: Copy, const N: usize> Default for RingBuffer<T, N> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fifo_full_and_empty() {
        let q: RingBuffer<u8, 3> = RingBuffer::new(); // N needn't be a power of two
        assert_eq!(q.pop(), None);
        for i in 0..3 {
            assert!(q.push(i));
        }
        assert!(!q.push(99), "a full buffer refuses");
        for i in 0..3 {
            assert_eq!(q.pop(), Some(i), "and a refused push changes nothing");
        }
        assert_eq!(q.pop(), None);
    }

    /// Many times around, at every fill level.
    #[test]
    fn many_laps() {
        let q: RingBuffer<u32, 7> = RingBuffer::new();
        let (mut next_in, mut next_out) = (0, 0);
        for round in 0..5_000 {
            for _ in 0..round % 9 {
                next_in += q.push(next_in) as u32;
            }
            for _ in 0..round % 5 {
                if let Some(v) = q.pop() {
                    assert_eq!(v, next_out);
                    next_out += 1;
                }
            }
            assert!(next_in - next_out <= 7);
        }
        while let Some(v) = q.pop() {
            assert_eq!(v, next_out);
            next_out += 1;
        }
        assert_eq!(next_in, next_out);
    }

    /// How the kernel uses it: one core pushes while another pops. Every
    /// value arrives once, whole, and in order. (On x86 this can't show a
    /// missing Acquire or Release; on ARM, such as the Mac, it can.)
    #[test]
    fn one_producer_one_consumer() {
        const N: u64 = 200_000;
        static Q: RingBuffer<[u64; 4], 16> = RingBuffer::new();
        let consumer = std::thread::spawn(|| {
            for i in 0..N {
                let v = loop {
                    match Q.pop() {
                        Some(v) => break v,
                        None => std::thread::yield_now(),
                    }
                };
                assert_eq!(v, [i, !i, i * 3, i ^ 0xff]);
            }
        });
        for i in 0..N {
            while !Q.push([i, !i, i * 3, i ^ 0xff]) {
                std::thread::yield_now();
            }
        }
        consumer.join().unwrap();
        assert!(Q.pop().is_none());
    }
}
