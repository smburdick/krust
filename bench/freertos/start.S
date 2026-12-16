/*
 * Entry and exception vectors for FreeRTOS on QEMU virt, at EL1.
 * QEMU starts CPU 0 at the ELF entry point; CPU 1 stays powered off (PSCI)
 * unless a --stream run starts it at _start_cpu1, outside FreeRTOS.
 */
    .section .text.boot, "ax"
    .global _start
_start:
    mrs     x0, mpidr_el1
    and     x0, x0, #0xff
    cbnz    x0, park                /* only CPU 0 runs FreeRTOS */
    ldr     x0, =__stack_top
    mov     sp, x0                  /* SP_EL1: boot, then interrupts */
    mov     x0, #(3 << 20)
    msr     cpacr_el1, x0           /* no FP traps (nothing should use FP) */
    isb
    ldr     x0, =__bss_start
    ldr     x1, =__bss_end
1:  cmp     x0, x1
    b.hs    2f
    stp     xzr, xzr, [x0], #16
    b       1b
2:  bl      main
park:
    wfe
    b       park

/*
 * CPU 1, for --stream: started by PSCI CPU_ON with its MMU off and all
 * exceptions masked, which they stay. It plays the hardware, outside
 * FreeRTOS (which runs on CPU 0 only), on a stack of its own.
 */
    .global _start_cpu1
_start_cpu1:
    msr     daifset, #0xf
    ldr     x0, =__stack1_top
    mov     sp, x0
    mov     x0, #(3 << 20)
    msr     cpacr_el1, x0
    ldr     x0, =_freertos_vector_table /* faults: report and power off */
    msr     vbar_el1, x0
    isb
    bl      cpu1_main
    b       park

/*
 * The vector table. FreeRTOS's tasks run at EL1 on SP_EL0, so their SVCs
 * (yields) and interrupts arrive at the "current EL, SP_EL0" entries;
 * interrupts that nest inside a handler at the "current EL, SP_ELx" ones.
 * Anything else is a bug: report it and power off.
 */
    .macro  vector target
    .balign 0x80
    b       \target
    .endm

    .text
    .balign 0x800
    .global _freertos_vector_table
_freertos_vector_table:
    vector  sync_sp0                /* current EL, SP_EL0 */
    vector  FreeRTOS_IRQ_Handler
    vector  fault_fiq
    vector  fault_serror
    vector  fault_sync              /* current EL, SP_ELx */
    vector  FreeRTOS_IRQ_Handler
    vector  fault_fiq
    vector  fault_serror
    vector  fault_lower             /* lower EL, AArch64 */
    vector  fault_lower
    vector  fault_lower
    vector  fault_lower
    vector  fault_lower             /* lower EL, AArch32 */
    vector  fault_lower
    vector  fault_lower
    vector  fault_lower

/* A synchronous exception from a task: SVC is FreeRTOS's yield. */
sync_sp0:
    stp     x0, x1, [sp, #-16]!
    mrs     x0, esr_el1
    lsr     x0, x0, #26
    cmp     x0, #0x15               /* EC 0x15: SVC from AArch64 */
    ldp     x0, x1, [sp], #16
    b.eq    FreeRTOS_SWI_Handler
    mov     x0, #0
    b       fault
fault_sync:
    mov     x0, #1
    b       fault
fault_fiq:
    mov     x0, #2
    b       fault
fault_serror:
    mov     x0, #3
    b       fault
fault_lower:
    mov     x0, #4
fault:
    mrs     x1, esr_el1
    mrs     x2, elr_el1
    mrs     x3, far_el1
    bl      vFault                  /* prints, powers off */
    b       park
