/* One block that can lie anywhere. Its data follow in the next page, see `Data` in speed.c. */
SECTIONS {
    . = 0;
    .image : { KEEP(*(.head)) *(.text .text.*) *(.rodata .rodata.*) *(.got .got.*) *(.data .data.*) . = ALIGN(4096); }
    data = .;
    /DISCARD/ : { *(.note*) *(.comment) *(.eh_frame*) *(.dynamic) *(.dynsym) *(.dynstr) *(.hash) *(.gnu*) }
}
ASSERT(SIZEOF(.bss) == 0, "all data have to be in the data page")
