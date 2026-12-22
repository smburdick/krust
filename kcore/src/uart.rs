//! Arithmetic for the PL011 UART. The registers are in the kernel's uart.rs.

/// PL011 divisors for `baud` from a `clock` Hz UART clock:
/// clock / (16 * baud), as (integer part, fraction in 64ths), rounded.
/// Pi 4 (48 MHz, 115200 baud): (26, 3).
pub const fn baud_divisors(clock: u32, baud: u32) -> (u32, u32) {
    let div64 = (4 * clock as u64 + baud as u64 / 2) / baud as u64;
    ((div64 >> 6) as u32, (div64 & 63) as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_boards() {
        assert_eq!(baud_divisors(48_000_000, 115_200), (26, 3)); // Pi 4
        assert_eq!(baud_divisors(24_000_000, 115_200), (13, 1)); // QEMU virt
        assert_eq!(baud_divisors(48_000_000, 3_000_000), (1, 0)); // as fast as it goes
    }

    /// The baud rate that comes out is within 0.5% of the one asked for (a
    /// UART link starts to fail at around 2 to 3%), and the fraction fits in
    /// its 6-bit register.
    #[test]
    fn close_to_the_rate_asked_for() {
        for clock in [24_000_000u32, 48_000_000] {
            for baud in [9_600u32, 38_400, 57_600, 115_200, 230_400, 460_800, 921_600] {
                let (int, frac) = baud_divisors(clock, baud);
                assert!(int >= 1 && frac < 64);
                let real = clock as f64 / (16.0 * (int as f64 + frac as f64 / 64.0));
                let error = (real / baud as f64 - 1.0).abs();
                assert!(error < 0.005, "{clock} Hz, {baud} baud: off by {error}");
            }
        }
    }
}
