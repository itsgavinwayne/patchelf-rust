# formatelf

A reimplementation of [patchelf](https://github.com/NixOS/patchelf) in Rust:
modify the dynamic linker, RPATH, and other ELF metadata of executables and
shared libraries.

This is a fork of [Mic92/formatelf](https://github.com/Mic92/formatelf). It
passes the test suite of patchelf 0.19.3 with the same per-test results as
the reference on every architecture it has been run on (see
[Testing against patchelf's own suite](#testing-against-patchelfs-own-suite)):
the layout engine was reworked so that the output no longer depends on the
input's `.bss`, `strip` and `objcopy` accept it, and the program header table
stays where binutils expect it, and the options follow the reference's
behaviour, observed as a black box. What still differs is listed in
[docs/known-differences.md](docs/known-differences.md).

It is CLI-compatible with patchelf and the Nix package installs a `patchelf`
symlink, so it works as a drop-in replacement. Invoked under that name
(anything whose `argv[0]` is `patchelf` or `patchelf-<version>`), it answers
as the drop-in it is: `--version` prints `patchelf 0.19.3-compatible
(formatelf 0.2.2)`, and the usage and the messages say `patchelf`. Under its
own name it says formatelf.

The command line follows patchelf's conventions: only an option spelled
exactly as listed is one, and every other word names a file. The
`auto-formatelf` personality (any `argv[0]` starting with `auto-`, the Nix
hook's) is a different command line with its own conventions: it takes
`--option=value` and a `--` terminator, and refuses unknown options.

## Install

```sh
nix build github:itsgavinwayne/formatelf      # result/bin/formatelf (+ patchelf symlink)
nix run  github:itsgavinwayne/formatelf -- --version
```

To build without the `patchelf` symlink:

```sh
nix build --expr '(builtins.getFlake (toString ./.)).packages.x86_64-linux.default.override { patchelfSymlink = false; }'
```

Without Nix:

```sh
cargo build --release            # target/release/formatelf
```

## Usage

```sh
formatelf --set-interpreter /lib/ld-linux-x86-64.so.2 ./prog
formatelf --set-rpath '$ORIGIN/../lib' ./prog
formatelf --print-needed ./prog
formatelf --replace-needed libfoo.so.1 libbar.so.1 ./prog
```

Run `formatelf --help` for the full option list. The flags mirror patchelf,
including `--set-interpreter`, `--set-rpath`/`--add-rpath`/`--shrink-rpath`,
`--add-needed`/`--remove-needed`/`--replace-needed`, `--set-soname`,
`--set-os-abi`, `--clear-symbol-version`, `--set-execstack`/`--clear-execstack`,
`--rename-dynamic-symbols`, and the NixOS `--build-resolution-cache`.

## Beyond patchelf

The read-only operations (`--print-rpath`, `--print-needed`,
`--print-interpreter`, `--print-soname`) work on binaries whose section
headers have been stripped, recovering the data from `PT_DYNAMIC` and
`PT_INTERP`. Reference patchelf refuses these outright.

`--set-entry-stub FILE` installs position-independent code as the program's
entry point in its own `R+X` segment. The original `e_entry` is stored as a
64-bit word at offset 8 of the installed blob and execution starts at offset
16, so the stub can do early setup (e.g. locate and map a dynamic loader
relative to the executable) and then chain to the real start. Re-running
replaces the stub rather than stacking another.

## Development

The flake's dev shell provides the toolchain:

```sh
nix develop
cargo test
cargo clippy --tests
```

Tests build their own ELF fixtures with `zig cc` on demand (no binaries are
committed). The differential tests compare output byte-for-byte against a
reference patchelf, built from `patchelf-ref.nix` and named by
`PATCHELF_REFERENCE`; they skip themselves, saying so on stderr, when `zig`
or the reference is absent.
`PATCHELF_REFERENCE` overrides the reference binary's path. The behaviour
that differs from the reference's is listed in
[docs/known-differences.md](docs/known-differences.md).

### Testing against patchelf's own suite

`scripts/run-upstream-suite.sh` runs the test suite that ships with
[NixOS/patchelf](https://github.com/NixOS/patchelf) against one formatelf
binary. It clones patchelf at the reference version (0.19.3, or `--ref`),
bootstraps it, builds the suite's fixture programs with `make`, installs the
binary under test as `src/patchelf` (the file every test runs) and runs
`make -C tests check`:

```sh
scripts/run-upstream-suite.sh                        # target/release/formatelf
scripts/run-upstream-suite.sh path/to/formatelf --out results/
scripts/run-upstream-suite.sh --src ~/src/patchelf   # an existing checkout;
                                                     # its src/patchelf is restored
```

It needs bash, git, make, autoconf, automake, a C and a C++ compiler,
binutils and coreutils; zsh, gzip and lld/gold/mold are optional (the tests
that need them skip). Each test runs under `ulimit -f 1048576; ulimit -t 30`
and the whole run under `ulimit -t 300` and a timeout, so a runaway binary
can neither fill the disk nor hang the suite. The per-test logs and
automake's summary go to the `--out` directory (default
`target/upstream-suite/<arch>`), followed by a tally.

Expected results, the reference's own on the same host (one count per test
file; automake's summary line counts one test twice and says 75):

| Host | passed | failed | skipped |
|---|---|---|---|
| aarch64 Linux | 65 | 0 | 9 |
| x86_64 Linux in a container | 69 | 0 | 5 |
| x86_64 Linux, native, with lld | 70 | 0 | 4 |

The skips are upstream's own gates (32-bit binaries, MIPS, `uname -m`
checks, linkers, zsh, gzip), not formatelf's.

### Fuzzing

`cargo-fuzz` targets cover the read path (`parse`), the write path (`mutate`),
and the argument parser (`cli`). They build on stable via `RUSTC_BOOTSTRAP`:

```sh
RUSTC_BOOTSTRAP=1 cargo fuzz run parse -s none
```

## License

MIT
