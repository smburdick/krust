pub struct Histogram {
    buckets: [u32; 1024],   // buckets[t] = number of samples that took t ticks
    overflow: u32,          // samples >= 1024 ticks
    count: u32,
    min: u64,
    max: u64,
}

