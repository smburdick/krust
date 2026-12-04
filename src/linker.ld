
ENTRY(_start)

PHDRS
{
    text PT_LOAD FLAGS(5);  /* R + X */
    rodata PT_LOAD FLAGS(4); /* R */
    data PT_LOAD FLAGS(6);   /* R + W */
}

SECTIONS
{
    . = 0x40080000;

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
        __bss_end = .;
    } :data
}
