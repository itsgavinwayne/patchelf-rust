PHDRS
{
  headers PT_PHDR PHDRS;
  text PT_LOAD FILEHDR PHDRS;
  data PT_LOAD;
  interp PT_INTERP;
  dynamic PT_DYNAMIC;
  notes_low PT_NOTE;
  notes_high PT_NOTE;
}
SECTIONS
{
  . = SIZEOF_HEADERS;
  .note.early : { *(.note.early) } :text :notes_low
  .interp : { *(.interp) } :text :interp
  .gnu.hash : { *(.gnu.hash) } :text
  .dynsym : { *(.dynsym) } :text
  .dynstr : { *(.dynstr) } :text
  .gnu.version : { *(.gnu.version) } :text
  .gnu.version_r : { *(.gnu.version_r) } :text
  .rela.dyn : { *(.rela.dyn) } :text
  .rela.plt : { *(.rela.plt) } :text
  .init : { *(.init) } :text
  .plt : { *(.plt) } :text
  .text : { *(.text) } :text
  .fini : { *(.fini) } :text
  .rodata : { *(.rodata*) } :text
  .eh_frame_hdr : { *(.eh_frame_hdr) } :text
  .eh_frame : { *(.eh_frame) } :text
  . = ALIGN(0x1000);
  .note.late0 : { *(.note.late0) } :data :notes_high
  .note.late1 : { *(.note.late1) } :data :notes_high
  .dynamic : { *(.dynamic) } :data :dynamic
  .got : { *(.got) } :data
  .got.plt : { *(.got.plt) } :data
  .data : { *(.data) } :data
  .bss : { *(.bss) *(.dynbss) *(COMMON) } :data
  /DISCARD/ : { *(.note.gnu.build-id) *(.note.ABI-tag) *(.gnu.property) *(.comment) }
}
