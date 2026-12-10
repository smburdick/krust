# Krust

**This project is in early development, and should not be used in its current state.**

Fault-tolerant quantum computers require real-time decoding via classical
coprocessing. Software decoders on general-purpose CPUs usually run on Linux,
which adds unpredictable latency (scheduling, interrupts, page faults). Krust
is a bare-metal AArch64 kernel for measuring how much of a decoder's tail
latency comes from the OS, and how much a minimal kernel can remove, on
inexpensive off-the-shelf boards.

**Research question: How much of a quantum decoder's tail latency can a minimal
bare-metal kernel remove, compared to tuned Linux?**

The target is superconducting architectures, where syndrome rounds arrive
about every microsecond, so a decoder must keep pace at that rate with bounded
tail latency.

## Features

### Working:

* Exception handling
* GICv2 interrupt handling (timer, UART receive)
* Memory management unit with identity mapping and caches
* Per-section memory permissions (W^X)
* Stack guard page
* Page allocator
* Dedicated core(s) for decoder
* Shell commands:
    * Address peeking, poking, and translation
    * Memory layout
    * Allocate/free page
    * SMP info
* Spin locks
* Job queue

### In progress:

* Decoding job

### Planned:

* Custom BFS decoder
* Cycle-accurate timing
* Raspberry Pi 4/5 port
* Heap allocation
* C++ stdlib + pymatching port

## Toolchain

Requirements:

* `rustc` with the `aarch64-unknown-none-softfloat` target (`rustup target add aarch64-unknown-none-softfloat`) (FP/SIMD not touched)
* `clang` (for boot.S)
* `aarch64-elf-binutils` and `aarch64-elf-binutils-gcc` (for linking; on macOS via Homebrew)
* `qemu-system-aarch64`

Build & run: `make qemu`

## AI usage disclosure

This work was conducted with assistance from Claude Code and ChatGPT.

## License

Licensed under the Apache License, Version 2.0. See LICENSE.

## References and further reading

* Y. Chen et al., "Real-Time Quantum Error Correction System Stack: Architecture, Algorithms, and Engineering Practice," [arXiv:2605.30765](https://arxiv.org/abs/2605.30765) (2026).
* M. Ye, A. Maksymov and N. Delfosse, "Real-Time Decoder for a MegaQuOp Quantum Computer Using a Single CPU," [arXiv:2608.25027](https://arxiv.org/abs/2608.25027) (2026).
* F. Battistel et al., "Real-Time Decoding for Fault-Tolerant Quantum Computing: Progress, Challenges and Outlook," [arXiv:2303.00054](https://arxiv.org/abs/2303.00054) (2023).
* Google Quantum AI and Collaborators, "Quantum error correction below the surface code threshold," Nature (2025), [arXiv:2408.13687](https://arxiv.org/abs/2408.13687).
* O. Higgott and C. Gidney, "Sparse Blossom: correcting a million errors per core second with minimum-weight matching," Quantum 9, 1600 (2025) [arXiv:2303.15933](https://arxiv.org/abs/2303.15933).
* F. Petrini, D. J. Kerbyson, and S. Pakin, "The Case of the Missing Supercomputer Performance: Achieving Optimal Performance on the 8,192 Processors of ASCI Q," SC '03, p. 55, 2003.
