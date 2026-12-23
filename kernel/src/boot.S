
.section .text.boot // subsequent instructions go in this section
.global _start
.global _stack_top
.global _stack_bottom
.global _stack_el1_top
.global _stack_el1_bottom

_start:
    // ---- Drop from EL2 to EL1 if we started at EL2 (Raspberry Pi) ----
    // QEMU virt starts at EL1 and skips all of this.
    mrs     x0, CurrentEL
    lsr     x0, x0, #2              // the level is in bits 3:2
    cmp     x0, #2
    b.ne    el1_entry               // already at EL1: nothing to do

    // EL1 runs in AArch64 (HCR_EL2.RW). No other EL2 traps or stage-2 translation.
    mov     x0, #(1 << 31)
    msr     HCR_EL2, x0

    // Let EL1 read the counter and use the timer, instead of trapping to EL2.
    mov     x0, #0b11               // EL1PCTEN | EL1PCEN
    msr     CNTHCTL_EL2, x0

    // Virtual counter = physical counter. krust times everything with
    // CNTVCT_EL0, which is the physical count minus this offset.
    msr     CNTVOFF_EL2, xzr

    // Let EL1 use all of the event counters (pmu.rs), also without trapping:
    // MDCR_EL2.HPMN = PMCR_EL0.N, the number there are, and every trap bit 0.
    mrs     x0, PMCR_EL0
    ubfx    x0, x0, #11, #5
    msr     MDCR_EL2, x0

    // A known SCTLR_EL1: reserved-as-one bits set, MMU and caches off,
    // little-endian. Nothing initializes EL1's registers on the Pi.
    ldr     x0, =0x30D00800
    msr     SCTLR_EL1, x0

    // "Return" into EL1h (EL1 with its own stack pointer), DAIF masked.
    mov     x0, #0x3C5
    msr     SPSR_EL2, x0
    adr     x0, el1_entry
    msr     ELR_EL2, x0
    eret

// Drop to EL1 if we're at EL2; return to the caller (at EL1) either way.
// Uses only x9; no stack needed.
drop_to_el1:
    mrs     x9, CurrentEL
    lsr     x9, x9, #2
    cmp     x9, #2
    b.ne    1f                      // already EL1: plain return
    ldr     x9, =0x80000000
    msr     HCR_EL2, x9
    mov     x9, #0b11
    msr     CNTHCTL_EL2, x9
    msr     CNTVOFF_EL2, xzr
    mrs     x9, PMCR_EL0            // the event counters, as above
    ubfx    x9, x9, #11, #5
    msr     MDCR_EL2, x9
    ldr     x9, =0x30D00800
    msr     SCTLR_EL1, x9
    mov     x9, #0x3C5
    msr     SPSR_EL2, x9
    msr     ELR_EL2, x30            // "return" to the caller, but at EL1
    eret
1:  ret

el1_entry:
    // Clear BSS
    ldr x0, =__bss_start
    ldr x1, =__bss_end

clear_bss:
    cmp x0, x1
    b.hs bss_done
    str xzr, [x0], #8
    b clear_bss

bss_done:

    // Exception stack -> SP_EL1 (hardware switches to it on every exception)
    msr SPSel, #1
    isb
    ldr x0, =_stack_el1_top
    mov sp, x0

    // Main stack -> SP_EL0 (kernel_main and everything it calls)
    msr SPSel, #0
    isb
    ldr x0, =_stack_top
    mov sp, x0

    // Setup interrupt vector table
    adrp x0, vectors
    add x0, x0, :lo12:vectors

    msr VBAR_EL1, x0
    isb

    // Call our Rust kernel.
    bl kernel_main // branch link to kernel_main function

hang:
    wfe // wait for event
    b hang // infinite recursion?

.global _secondary_start
_secondary_start:
    // PSCI CPU_ON delivers our context argument in x0: &SecondaryBoot.
    // MMU and caches are off; no stack yet. Use registers only.

    // Exception stack -> SP_EL1
    ldr x1, [x0, #8]            // x1 = exc_stack_top
    msr SPSel, #1
    isb
    mov sp, x1

    // Main stack -> SP_EL0
    ldr x1, [x0, #0]            // x1 = main_stack_top
    msr SPSel, #0
    isb
    mov sp, x1

    // Same vector table as core 0 (VBAR_EL1 is per-core, so set it here too)
    adrp x1, vectors
    add  x1, x1, :lo12:vectors
    msr VBAR_EL1, x1
    isb

    bl secondary_main           // Rust; first thing it does is mmu::enable()

1:  wfe                         // park if secondary_main ever returns
    b 1b

.global _secondary_spin_start
_secondary_spin_start:
    bl      drop_to_el1
    mrs     x0, MPIDR_EL1
    and     x0, x0, #0xff           // core number (1, 2 or 3)
    sub     x0, x0, #1              // index into SECONDARY_BOOT
    ldr     x1, =SECONDARY_BOOT
    add     x0, x1, x0, lsl #4      // + index * 16 (sizeof SecondaryBoot)
    b       _secondary_start        // x0 = &SecondaryBoot, as PSCI gives it

.section .stack, "aw", %nobits
.balign 4096
_stack_bottom:
    .skip 4096 * 4 // reserve 16 KiB
_stack_top: // gives us the above data for the stack

.section .stack_el1, "aw", %nobits
.balign 4096
_stack_el1_bottom:
    .skip 4096 * 2 // reserve 8K
_stack_el1_top:

.section .text.vectors, "ax"
.balign 2048

.global vectors
vectors:

.macro vector_entry handler
    b \handler
    .space 124
.endm

    // Current EL, using SP_EL0: normal kernel code (runs on SP_EL0)
    vector_entry sync_handler
    vector_entry irq_handler
    vector_entry default_handler
    vector_entry default_handler

    // Current EL, using SP_ELx
    vector_entry sync_handler
    vector_entry irq_handler
    vector_entry default_handler
    vector_entry default_handler

    // Lower EL, AArch64
    vector_entry default_handler
    vector_entry default_handler
    vector_entry default_handler
    vector_entry default_handler

    // Lower EL, AArch32
    vector_entry default_handler
    vector_entry default_handler
    vector_entry default_handler
    vector_entry default_handler

.global sync_handler
sync_handler:
    // allocate exception frame
    sub sp, sp, #288
    stp x0, x1, [sp, #0]
    stp x2, x3, [sp, #16]
    stp x4, x5, [sp, #32]
    stp x6, x7, [sp, #48]
    stp x8, x9, [sp, #64]
    stp x10, x11, [sp, #80]
    stp x12, x13, [sp, #96]
    stp x14, x15, [sp, #112]
    stp x16, x17, [sp, #128]
    stp x18, x19, [sp, #144]
    stp x20, x21, [sp, #160]
    stp x22, x23, [sp, #176]
    stp x24, x25, [sp, #192]
    stp x26, x27, [sp, #208]
    stp x28, x29, [sp, #224]
    str x30, [sp, #240]

    // Capture exception state
    mrs x0, SP_EL0          // interrupted code's stack pointer
    str x0, [sp, #248]
    mrs x0, ELR_EL1
    str x0, [sp, #256]
    mrs x0, SPSR_EL1
    str x0, [sp, #264]
    mrs x0, ESR_EL1
    str x0, [sp, #272]

    // Pass exception frame to rust
    mov x0, sp
    bl exception_handler

    // Restore system registers
    ldr x0, [sp, #256]
    msr ELR_EL1, x0
    ldr x0, [sp, #264]
    msr SPSR_EL1, x0

    // Restore general purpose registers
    ldp x1,  x2,  [sp, #8]
    ldp x3,  x4,  [sp, #24]
    ldp x5,  x6,  [sp, #40]
    ldp x7,  x8,  [sp, #56]
    ldp x9,  x10, [sp, #72]
    ldp x11, x12, [sp, #88]
    ldp x13, x14, [sp, #104]
    ldp x15, x16, [sp, #120]
    ldp x17, x18, [sp, #136]
    ldp x19, x20, [sp, #152]
    ldp x21, x22, [sp, #168]
    ldp x23, x24, [sp, #184]
    ldp x25, x26, [sp, #200]
    ldp x27, x28, [sp, #216]
    ldp x29, x30, [sp, #232]

    // Restore x0 and release exception frame
    ldr x0, [sp, #0]     // Restore x0 from the frame
    add sp, sp, #288 

    // Return from exception
    eret

.global irq_handler
irq_handler:
    // Allocate exception frame
    sub sp, sp, #288

    // Save general-purpose registers
    stp x0, x1, [sp, #0]
    stp x2, x3, [sp, #16]
    stp x4, x5, [sp, #32]
    stp x6, x7, [sp, #48]
    stp x8, x9, [sp, #64]
    stp x10, x11, [sp, #80]
    stp x12, x13, [sp, #96]
    stp x14, x15, [sp, #112]
    stp x16, x17, [sp, #128]
    stp x18, x19, [sp, #144]
    stp x20, x21, [sp, #160]
    stp x22, x23, [sp, #176]
    stp x24, x25, [sp, #192]
    stp x26, x27, [sp, #208]
    stp x28, x29, [sp, #224]
    str x30, [sp, #240]

    // Capture exception state
    mrs x0, SP_EL0          // interrupted code's stack pointer
    str x0, [sp, #248]

    mrs x0, ELR_EL1
    str x0, [sp, #256]

    mrs x0, SPSR_EL1
    str x0, [sp, #264]

    // ESR_EL1 isn't needed for IRQ classification
    str xzr, [sp, #272]

    // Pass exception frame to Rust
    mov x0, sp
    bl irq_handler_rs

    // Restore system registers
    ldr x0, [sp, #256]
    msr ELR_EL1, x0
    ldr x0, [sp, #264]
    msr SPSR_EL1, x0

    // Restore general-purpose registers
    ldp x1,  x2,  [sp, #8]
    ldp x3,  x4,  [sp, #24]
    ldp x5,  x6,  [sp, #40]
    ldp x7,  x8,  [sp, #56]
    ldp x9,  x10, [sp, #72]
    ldp x11, x12, [sp, #88]
    ldp x13, x14, [sp, #104]
    ldp x15, x16, [sp, #120]
    ldp x17, x18, [sp, #136]
    ldp x19, x20, [sp, #152]
    ldp x21, x22, [sp, #168]
    ldp x23, x24, [sp, #184]
    ldp x25, x26, [sp, #200]
    ldp x27, x28, [sp, #216]
    ldp x29, x30, [sp, #232]

    // Restore x0 and release exception frame
    ldr x0, [sp, #0]
    add sp, sp, #288

    eret

.global default_handler
default_handler:
    wfe
    b default_handler
