/* One block that can lie anywhere. Its data follow in the next page, see `Data` in speed.c. The build links it for
 * two addresses and compares them: nothing in it may depend on where it is. */
SECTIONS {
    . = DEFINED(PLACE) ? PLACE : 0;
    .image : {
        KEEP(*(.head)) *(.text .text.*) *(.rodata .rodata.*) *(.data .data.*)
        /* An address in this table would have to be changed when the code is moved. */
        table = .; *(.got) table_end = .;
        /* 32-bit code finds its data from here. Only the three words of the linker itself may be there. */
        base = .; *(.got.plt) base_end = .;
        /* How to get out of each function, for threads that are cancelled. It ends with a zero. */
        . = ALIGN(8);
        frames = .; KEEP(*(.eh_frame)) LONG(0)
        . = ALIGN(4096);
    }
    data = .;
    /DISCARD/ : { *(.note*) *(.comment) *(.eh_frame_hdr) *(.dynamic) *(.dynsym) *(.dynstr) *(.hash) *(.gnu*) }
}
ASSERT(SIZEOF(.bss) == 0, "all data have to be in the data page")
ASSERT(table_end == table, "an address in .got needs a relocation")
ASSERT(base_end - base <= 24, "a function in .got.plt needs a relocation")
