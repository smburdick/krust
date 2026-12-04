pub fn parse_hex(s: &str) -> Option<usize> {
    let digits = s.strip_prefix("0x").unwrap_or(s);
    usize::from_str_radix(digits, 16).ok()
}

#[macro_export]
macro_rules! read_sysreg {
    ($reg:literal) => {{
        let v: u64;
        unsafe {
            core::arch::asm!(
                concat!("mrs {}, ", $reg),
                out(reg) v,
                options(nomem, nostack, preserves_flags),
            );
        }
        v
    }};
}
