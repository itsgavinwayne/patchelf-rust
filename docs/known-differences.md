# Known differences from patchelf 0.19.3

patchelf-rust is checked against the reference patchelf in two ways: the
reference's own test suite (`scripts/run-upstream-suite.sh`, see the README)
gives the same per-test results as the reference on every architecture it
has been run on, and the differential tests in `cargo test` compare outputs
byte for byte with the reference binary. The differences listed here remain.
None of them is visible to the reference's test suite; most show in the bytes
of an output file or in corner cases of the command line. "The reference"
below means NixOS/patchelf 0.19.3.

## Identity and command line

- Invoked under the name `patchelf` (or `patchelf-<version>`, a version
  behind the dash), `--version` prints
  `patchelf 0.19.3-compatible (patchelf-rust 0.1.0)`; the reference prints
  `patchelf 0.19.3`. Messages are prefixed `patchelf: ` under that name and
  `patchelf-rust: ` otherwise; `patchelf-rust` is our own name, which starts
  with `patchelf-` as a versioned install of the reference does.
- `--help` is worded differently (the reference's text is GPL-licensed). The
  option names, their order, the argument placeholders and the one-option-per-line
  layout are the same, which is what completion scripts match on.
- Option values must be valid UTF-8; otherwise the command fails with
  `argument is not valid UTF-8`. The reference takes any bytes. This only
  concerns the command line: names and paths read from a file (`.dynstr`,
  the interpreter path) are handled as bytes, as the reference does.
- `--page-size` must be a power of two from 4096 to 2097152. The reference
  accepts any number, such as `3000`, and then writes segments at addresses
  the kernel cannot map.

## Output layout

The bytes of a patched file differ from the reference's. The reference's
suite, `strip`, `objcopy` and the loaders accept both. The rules are in the
module documentation of `src/layout.rs`; what a user notices:

- The section header table is written last, ending at the file's end. The
  reference puts it at the start of the region it appends for a shared
  object.
- Patching a file again reuses the region an earlier run appended instead of
  adding another `PT_LOAD`; the file does not grow with every run.
- The program header table grows in place (or moves behind the ELF header)
  when it needs an entry; the reference moves it into the new `PT_LOAD`.
- A `.dynstr` that did not change is not moved; the reference rewrites it
  whenever it touches `.dynamic`.
- For an executable the header `PT_LOAD` the relayout adds is read-only
  unless it holds writable data; the reference makes it read-write.
- A `PT_NOTE` covering several notes is split into one segment per note only
  when some of the notes move and others stay; the reference always writes
  one `PT_NOTE` per note.
- The old copies of the sections a relayout moves are zeroed; the reference
  fills them with `Z`. `--no-clobber-old-sections` leaves them, as in the
  reference.
- `--set-interpreter` with a shorter path is rewritten in place on every
  input, PIE included; the reference moves `.interp` to the end of the file
  for a PIE. Both outputs run.
- Sections that are not allocated, such as a `.shstrtab` that grew, may be
  placed inside the new read-only `PT_LOAD`. The reference does the same on
  some inputs and leaves them outside every segment on others.

## Dynamic section

- When a file has both `DT_RPATH` and `DT_RUNPATH`, `--set-rpath` rewrites
  both. The reference rewrites `DT_RUNPATH` only (with `--force-rpath`, the
  `DT_RPATH` entry only), so the entry it leaves behind keeps the old value
  and the effective search path can differ from patchelf-rust's.
- `--set-soname` applies to shared objects only. On a statically linked
  executable without `.dynamic`, `--remove-rpath --set-soname NAME` exits 0
  here (nothing to remove, nothing to rename) and 1 in the reference with
  `cannot find section '.dynamic'. The input file is most likely statically
  linked`.

## Input validation and messages

- Every section whose file range runs past the end of the file is refused
  when the file is parsed (`section N: data offset extends past file end`).
  The reference refuses only the sections it happens to read.
- Messages carry a category the reference's do not: `parse error: `,
  `unsupported ELF: `, `constraint violated: `, `I/O error on <file>: `.
  The text after it is the reference's.
- Two corruptions of the ELF header are reported differently: a 32-bit file
  whose header is followed by garbage is `section header table out of bounds`
  here, where the reference says `no section headers. The input file is
  probably a statically linked, self-decompressing binary`; `e_phentsize`
  set to zero is `program headers have wrong size` here and `section header
  table out of bounds` in the reference.
- The `PN_XNUM` and `SHN_XINDEX` escapes are honoured (section 0 carries the
  real count); the reference reads `0xffff` as the count.
- A `.rela.plt` section without a name makes the reference fail every
  operation that rewrites the sections (`--set-rpath`, `--add-needed`,
  `--replace-needed`) with `cannot find section corresponding to
  DT_JMPREL`. patchelf-rust does not look up relocation sections by name and
  rewrites the file.
- `--rename-dynamic-symbols` does not check that `.dynsym` is aligned; the
  reference refuses a misaligned one there. `.dynamic` is checked by both.

## Read-only operations

- `--print-interpreter` on a file without an interpreter fails with
  `cannot find section .interp`; the reference says `cannot find section
  '.interp'. The input file is most likely statically linked`. Both exit 1.
- `.dynamic` is found by `PT_DYNAMIC` when the section headers are stripped
  or the section has no name. The reference requires the section by name and
  says `cannot find section '.dynamic'. The input file is most likely
  statically linked`.

## Symbol renaming

- A name with a version tag in the mapping file of
  `--rename-dynamic-symbols` (`__libc_start_main@GLIBC_2.0`) is looked up
  literally, so that pair renames nothing and the command exits 0. The
  reference refuses the whole file with `Name pair contains version tag`
  and exits 1.

## Architecture corner cases

- On a zig-built big-endian MIPS shared object the reference refuses every
  rpath operation with `value truncation`; patchelf-rust rewrites it and the
  result is well formed.

## Changes from formatelf 0.2.2

patchelf-rust continues formatelf 0.2.2, the last release of
[Mic92/formatelf](https://github.com/Mic92/formatelf). The sections above
are its differences from the reference; this one lists what changed against
formatelf itself ([CHANGELOG.md](../CHANGELOG.md) has the full list).

- The name. The crate, the binary and the project are `patchelf-rust`, the
  library `patchelf_rust`, the `auto-` personality `auto-patchelf-rust` and
  the Nix hook `autoPatchelfRustHook`. The identity follows `argv[0]` as
  described above: formatelf answered as patchelf under any name starting
  with `patchelf-`, patchelf-rust only under `patchelf` and
  `patchelf-<version>`, since its own name has that prefix too. Under our
  name the messages say `patchelf-rust: ` where they said `formatelf: `.
- `--output DEST` with a DEST that already exists is written into, as the
  reference does: the file keeps its inode, mode, hard links and any symlink
  to it, and a device stays a device. formatelf 0.2.2 replaced DEST with a
  new file: a symlink became a regular file, hard links kept the old bytes,
  and `/dev/null` was overwritten when run as root (as any other user the
  write into `/dev` failed).
- The section `--set-entry-stub` installs is `.patchelf-rust.entry`
  (formatelf's was `.formatelf.entry`). A file formatelf gave a stub is not
  recognised as such: running `--set-entry-stub` on it again adds the new
  section beside the old one, chaining to the old stub instead of replacing
  it, and the result runs. Every other operation takes such a file as any
  ELF file.
- The test infrastructure's environment variables: the prebuilt fixtures are
  found through `PATCHELF_RUST_ZIG_FIXTURES` (was `FORMATELF_ZIG_FIXTURES`),
  the fuzz fixtures through `PATCHELF_RUST_FUZZ_FIXTURES` (was
  `FORMATELF_FUZZ_FIXTURES`), and `scripts/run-upstream-suite.sh` keeps its
  checkouts under `${PATCHELF_RUST_CACHE:-$HOME/.cache/patchelf-rust}` (was
  `${FORMATELF_CACHE:-$HOME/.cache/formatelf}`). `PATCHELF_REFERENCE` is
  unchanged.
- Versions restart at 0.1.0. The compatibility line keeps naming the
  reference release whose behaviour is tracked, `0.19.3-compatible`.

## Extensions

Three features have no counterpart in the reference and are described in the
README: `--set-entry-stub`, the read-only operations on files whose section
headers were stripped, and the `auto-patchelf-rust` personality.
