// kernel/src/board/mod.rs
#[cfg(all(feature = "qemu", feature = "pi4"))]
compile_error!("pick one board: --features qemu or --no-default-features --features pi4");
#[cfg(not(any(feature = "qemu", feature = "pi4")))]
compile_error!("no board selected: build with --features qemu or pi4");

#[cfg(feature = "qemu")]
mod qemu;
#[cfg(feature = "qemu")]
pub use qemu::*;

#[cfg(feature = "pi4")]
mod pi4;
#[cfg(feature = "pi4")]
pub use pi4::*;
