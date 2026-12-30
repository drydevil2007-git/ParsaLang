ENTRY(_start)
SECTIONS {
  . = 0x100000;
  .note : { KEEP(*(.note.Xen)) }
  .multiboot : { KEEP(*(.multiboot)) }
  .text : { *(.text*) }
  .rodata : { *(.rodata*) }
  .data : { *(.data*) }
  .bss : {
    *(COMMON)
    *(.bss*)
  }
}
