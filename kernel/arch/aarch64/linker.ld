/* QEMU virt loads -kernel ELF at RAM base 0x40000000 */
ENTRY(_start)
SECTIONS {
    . = 0x40000000;
    .text : {
        *(.text.boot)
        . = ALIGN(2048); /* VBAR_EL1 requires 0x800-aligned vector table */
        *(.text.vectors)
        *(.text*)
    }
    .rodata : { *(.rodata*) }
    .data : { *(.data*) }
    .bss : {
        __bss_start = .;
        *(.bss*)
        *(COMMON)
        __bss_end = .;
    }
    . = ALIGN(16);
    __stack_bottom = .;
    . += 64K;
    __stack_top = .;
}
