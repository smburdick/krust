//! The parts of krust that can be tested without a Pi or QEMU.
//!
//! The `kernel` crate only builds for the bare-metal target, so it can't have
//! unit tests. But much of a kernel is ordinary logic: which page to hand out,
//! what permissions a page gets, whether a command's arguments make sense.
//! That lives here, and the kernel calls it. What stays in the kernel is what
//! needs the machine: assembly, system registers, device registers, and the
//! statics and locks around all of it.
//!
//! ```sh
//! cargo test -p kcore
//! ```
//!
//! When you write something new for the kernel, ask whether it needs the
//! hardware. If it doesn't, put it here with a test. If only part of it does,
//! split it: `pages` decides which page to hand out, and the kernel's `pmm`
//! adds the lock and zeroes the memory.
//!
//! The kernel's behaviour as a whole is tested by kernel/smoke.py, in QEMU.
#![cfg_attr(not(test), no_std)]

pub mod args;
pub mod layout;
pub mod pages;
pub mod paging;
pub mod ringbuf;
pub mod uart;
