# Krust

**This project is in early development, and should not be used in its current state.**

Fault-tolerant quantum computing requires real-time decoding on a classical
coprocessor. Software decoders on general-purpose CPUs usually run on Linux,
which adds unpredictable latency (scheduling, interrupts, page faults). Krust
is a bare-metal AArch64 kernel for measuring how much of a decoder's tail
latency comes from the OS, and how much a minimal kernel can remove, on
inexpensive off-the-shelf boards.

The target is superconducting architectures, where syndrome rounds arrive
about every microsecond, so a decoder must keep pace at that rate with bounded
tail latency.

### Features

#### Working:

* Exception handling
* GICv2 interrupt handling (timer, UART receive)
* Interactive shell
    * memory peeking and poking
    * memory layout and address translation
* Memory management unit with identity mapping and caches

#### In progress:

* Per-section memory permissions (W^X)
* Stack guard page

#### Planned:

* Page allocator
* Dedicated core(s) for decoder
* Cycle-accurate timing
* Raspberry Pi 4 port (planned testbed)

### Toolchain

Requirements:

* `rustc` with the `aarch64-unknown-none-softfloat` target (`rustup target add aarch64-unknown-none-softfloat`) (FP/SIMD not touched)
* `clang` (for boot.S)
* `aarch64-elf-binutils` and `aarch64-elf-binutils-gcc` (for linking; on macOS via Homebrew)
* `qemu-system-aarch64`

Build & run: `make qemu`

### AI usage disclosure

This work was conducted with assistance from Claude Code and ChatGPT. Most of
the code was written by the author.

### License

Licensed under the Apache License, Version 2.0. See LICENSE.

### References and further reading

* Y. Chen et al., "Real-Time Quantum Error Correction System Stack: Architecture, Algorithms, and Engineering Practice," (2026), arXiv:2605.30765.
* M. Ye, A. Maksymov and N. Delfosse, "Real-Time Decoder for a MegaQuOp Quantum Computer Using a Single CPU," (2026), arXiv:2608.25027.
* F. Battistel et al., "Real-Time Decoding for Fault-Tolerant Quantum Computing: Progress, Challenges and Outlook," (2023), arXiv:2303.00054.
* Google Quantum AI and Collaborators, "Quantum error correction below the surface code threshold," Nature (2025), arXiv:2408.13687.
* O. Higgott and C. Gidney, "Sparse Blossom: correcting a million errors per core second with minimum-weight matching," Quantum 9, 1600 (2025), arXiv:2303.15933.
