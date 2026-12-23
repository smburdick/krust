//! Print a small surface code experiment as a DEM file, for tests that need one
//! where Stim isn't installed (kernel/integ.py):
//!
//!     cargo run --release -p bench --example surface_dem -- 5 14 0.02 > small.dem

include!("../../decoder/surface_dem.rs");

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let [d, rounds, p] = &a[..] else {
        eprintln!("usage: surface_dem <d> <rounds> <p>");
        std::process::exit(2);
    };
    let number = |s: &String| s.parse().expect("a whole number");
    let p: f64 = p.parse().expect("a probability");
    print!("{}", surface_dem(number(d), number(rounds), p));
}
