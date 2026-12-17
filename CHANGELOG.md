# Changelog

All notable changes to patchelf-rust are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow
[SemVer](https://semver.org/).

## [0.1.0] — unreleased

The first release as patchelf-rust, a project of its own derived from
[Mic92/formatelf](https://github.com/Mic92/formatelf) 0.2.2 (MIT, Jörg
Thalheim). The git history is kept in full; the entries below are the
changes on top of formatelf's `main`, where `git log 8546846..HEAD` shows
them one commit at a time.

### Changed

- The project is **patchelf-rust**: the crate `patchelf-rust` (library
  `patchelf_rust`), the binary `patchelf-rust`, the `auto-` personality
  `auto-patchelf-rust`, the Nix outputs `patchelf-rust` and
  `autoPatchelfRustHook` (the hook `auto-patchelf-rust-hook`), the section
  `--set-entry-stub` installs (`.patchelf-rust.entry`). Versions restart at
  0.1.0.
- The identity follows `argv[0]`. Under the base name `patchelf`, or
  `patchelf-<version>` (a digit behind the dash), the program answers as the
  drop-in it is: `--version` prints `patchelf 0.19.3-compatible
  (patchelf-rust 0.1.0)`, the usage and the messages say `patchelf`. Under
  any other name, its own included, it says `patchelf-rust`. formatelf
  answered as patchelf under any name starting with `patchelf-`, which its
  successor's own name does.
- **Layout engine reworked.** The old engine gave every byte of an appended
  region the address `base_vaddr + file_offset`, which forced the region past
  the largest segment *in memory* (a 16 MiB `.bss` turned a 134 KB relayout
  into a 17 MB file) and moved the program header table to the start of that
  region, where `strip` and `objcopy` cannot cope with it and leave a binary
  that does not run. Two placements now, by ELF type and file shape: an
  append layout for `ET_DYN` (the table stays where the linker put it and
  grows in place behind the ELF header; the moved sections go into a fresh
  `PT_LOAD` past the end of the file, at an address chosen independently) and
  a header layout for `ET_EXEC` and files with an overlay or a `.bun` section
  (the file moves up by whole pages and a header `LOAD` appears one page
  below the image, grown in place by later runs). The section header table is
  written last, ending at the file's end; patching a file again reuses the
  region an earlier run appended; the relayout is bounded and planned before
  anything is written; `PT_LOAD` congruence is checked modulo the page size;
  `PT_NOTE` is split per note and `PT_INTERP` follows `.interp`; what a
  relayout moves is clobbered, or kept with `--no-clobber-old-sections`. The
  rules are in the module documentation of `src/layout.rs`; the
  user-visible differences from the reference are in
  [docs/known-differences.md](docs/known-differences.md).
- **Options aligned with patchelf 0.19.3**, observed as a black box: the
  command line is read as the reference reads it (every word that is not an
  option names a file, `--help` and `--version` win wherever they appear,
  option values may be non-UTF-8); malformed inputs are refused in the
  reference's words and order; `--page-size` must be a page size; a shorter
  `--set-interpreter` path is rewritten in place; dynamic strings are bytes,
  and the reference's policy for their slots is followed; `--replace-needed`
  repoints the version-need records and the old string when it ends with the
  new one; `--rename-dynamic-symbols` produces the reference's symbol order;
  `--build-resolution-cache` is a flag built once per command, after the
  edits of that command, and the cache follows the reference's search rules,
  refusals and edits; the usage text is worded in this program's own words.
- The reference for the differential tests and the upstream suite is
  patchelf 0.19.3 (`patchelf-ref.nix`, `PATCHELF_REFERENCE`).
- The test infrastructure's environment variables are `PATCHELF_RUST_ZIG_FIXTURES`
  (was `FORMATELF_ZIG_FIXTURES`), `PATCHELF_RUST_FUZZ_FIXTURES` (was
  `FORMATELF_FUZZ_FIXTURES`) and `PATCHELF_RUST_CACHE` (was
  `FORMATELF_CACHE`).

### Fixed

- `--output DEST` with a DEST that already exists writes into it, as the
  reference does: the file keeps its inode, mode, hard links and any symlink
  to it, and a device stays a device. formatelf 0.2.2 replaced DEST with a
  new file, so a symlink became a regular file, hard links kept the old
  bytes, and `/dev/null` was overwritten when run as root.
- A relayout of a file with a large `.bss` no longer produces a file as large
  as the segment span (17 MB for a 16 MiB `.bss`, 256 MiB or even 32 TB in
  the corners), and one that moves the program header table no longer leaves
  a binary that `strip` and `objcopy` turn into one that does not run; see
  *Layout engine reworked* above.

### Added

- `scripts/run-upstream-suite.sh` runs the test suite that ships with
  NixOS/patchelf (0.19.3 by default) against one patchelf-rust binary, each
  test under `ulimit -f 1048576; ulimit -t 30`, and tallies the results.
- [docs/known-differences.md](docs/known-differences.md), the differences
  from patchelf 0.19.3 and from formatelf 0.2.2.
- Layout-invariant tests on real fixtures, a 32-bit little-endian dynamic
  fixture, versioned and scripted fixtures in `zig-fixtures.nix`, and
  `checks` in the flake for the suite, clippy and formatting.
- The fuzz targets run with fixtures from the main crate's target directory
  (`PATCHELF_RUST_FUZZ_FIXTURES` overrides).

## formatelf

Changes up to 0.2.2 are those of
[Mic92/formatelf](https://github.com/Mic92/formatelf) and remain in this
repository's git history.

[0.1.0]: https://github.com/itsgavinwayne/patchelf-rust/releases/tag/v0.1.0
