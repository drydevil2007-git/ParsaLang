ENTRY(_start)
SECTIONS {
  . = 0x100000;
  .note : { *(.note.Xen) }
  .multiboot : { *(.multiboot) }
  .text : { *(.text*) }
  .rodata : { *(.rodata*) }
  .data : { *(.data*) }
  .bss : {
    *(COMMON)
    *(.bss*)
  }
}
