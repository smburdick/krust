/* QEMU virt: RAM from 0x40000000. QEMU puts the device tree (with -append's
 * bootargs) at the start of RAM, so the image goes 2 MB in. */
ENTRY(_start)
SECTIONS
{
    . = 0x40200000;
    .text : { KEEP(*(.text.boot)) *(.text .text.*) }
    .rodata : ALIGN(16) { *(.rodata .rodata.*) }
    .data : ALIGN(16) { *(.data .data.*) }
    .bss (NOLOAD) : ALIGN(16) {
        __bss_start = .;
        *(.bss .bss.* COMMON)
        . = ALIGN(16);
        __bss_end = .;
    }
    .stack (NOLOAD) : ALIGN(16) {
        . += 0x10000;           /* boot stack, then the interrupt stack */
        __stack_top = .;
        . += 0x10000;           /* CPU 1's stack (--stream) */
        __stack1_top = .;
    }
    /DISCARD/ : { *(.comment) *(.note*) *(.eh_frame*) }
}
