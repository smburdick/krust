use crate::println;
use crate::ringbuf::RingBuffer;

#[derive(Clone, Copy)]
pub enum JobKind {
    Nop,       // do nothing: measures pure queue overhead
    Spin(u32), // busy-loop n iterations: a known amount of work
    PrintTest(u32),
}

#[derive(Clone, Copy)]
pub struct Job {
    pub id: u32,
    pub kind: JobKind,
}

#[derive(Clone, Copy)]
pub struct JobResult {
    pub id: u32,
    pub start: u64, // counter value when core 1 began the job
    pub end: u64,   // counter value when it finished
}

// Producer: core 0 (shell). Consumer: core 1 (worker loop).
pub static JOBS: RingBuffer<Job, 64> = RingBuffer::new();
// Producer: core 1. Consumer: core 0.
pub static RESULTS: RingBuffer<JobResult, 64> = RingBuffer::new();

pub fn submit(job: Job) -> bool {
    JOBS.push(job)
} // false = queue full
pub fn collect() -> Option<JobResult> {
    RESULTS.pop()
}

pub fn run(kind: JobKind) {
    match kind {
        JobKind::Nop => {}
        JobKind::Spin(n) => {
            for i in 0..n {
                core::hint::black_box(i);
            }
        }
        JobKind::PrintTest(n) => {
            for i in 0..n {
                println!("core 1: line {}", i);
            }
        }
    }
}
