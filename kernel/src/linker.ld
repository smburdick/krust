
ENTRY(_start)

PHDRS
{
    text PT_LOAD FLAGS(5);  /* R + X */
    rodata PT_LOAD FLAGS(4); /* R */
    data PT_LOAD FLAGS(6);   /* R + W */
}

SECTIONS
{
    . = KERNEL_BASE;

    .text : {
        __text_start = .;
        KEEP(*(.text.boot))
        *(.text*)
        . = ALIGN(4096);
        __text_end = .;
    } :text

    .rodata : {
        __rodata_start = .;
        *(.rodata*)
        . = ALIGN(4096);
        __rodata_end = .;
    } :rodata

    .data : {
        . = ALIGN(4096);
        __data_start = .;
        *(.data*)
        . = ALIGN(4096);
        __data_end = .;
    } :data

    .bss : {
        . = ALIGN(8);
        __bss_start = .;
        *(.bss*)
        *(COMMON)
        . = ALIGN(4096);
        __bss_end = .;
    } :data

    __guard_start = .;
    . += 4096;
    __guard_end = .;
    .stack (NOLOAD) :  { *(.stack) }
    .stack_el1 (NOLOAD) : { *(.stack_el1) }

    /* Linker-generated dynamic-linking sections. A bare-metal kernel has no
       loader to process them, so they must stay empty. */
    .rela.dyn : { *(.rela.*) }
    .iplt     : { *(.iplt) }
    .igot.plt : { *(.igot.plt) }

    ASSERT(SIZEOF(.rela.dyn) == 0, "unexpected dynamic relocations")
    ASSERT(SIZEOF(.iplt)     == 0, "unexpected .iplt entries")
    ASSERT(SIZEOF(.igot.plt) == 0, "unexpected .igot.plt entries")

    /* Metadata: not loaded into memory (address 0). Kept for objdump/gdb. */
    .comment        0 : { *(.comment) }
    .debug_info     0 : { *(.debug_info) }
    .debug_abbrev   0 : { *(.debug_abbrev) }
    .debug_aranges  0 : { *(.debug_aranges) }
    .debug_ranges   0 : { *(.debug_ranges) }
    .debug_line     0 : { *(.debug_line) }
    .debug_str      0 : { *(.debug_str) }
    .debug_loc      0 : { *(.debug_loc) }

    /DISCARD/ : {
        *(.eh_frame*)
        *(.note.GNU-stack)
    }
}
