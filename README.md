# patchelf-rust

An independent implementation of [patchelf](https://github.com/NixOS/patchelf)
in Rust: modify the dynamic linker, RPATH, and other ELF metadata of
executables and shared libraries.

It is CLI-compatible with patchelf 0.19.3 and passes that release's own test
suite with the same per-test results as the reference on every architecture it
has been run on (see
[Testing against patchelf's own suite](#testing-against-patchelfs-own-suite)).
What still differs is listed in
[docs/known-differences.md](docs/known-differences.md).

## Where it comes from

patchelf-rust is derived from
[Mic92/formatelf](https://github.com/Mic92/formatelf) by Jörg Thalheim,
MIT-licensed. It keeps that project's git history, its license and its
copyright notice. On top of it, this project reworked the layout engine, so
that the output no longer depends on the input's `.bss`, `strip` and
`objcopy` accept it, and the program header table stays where binutils expect
it, and aligned the options with the behaviour of patchelf 0.19.3, observed as
a black box. It is a project of its own now, neither a fork of formatelf in
GitHub's sense nor a contribution to it; [CHANGELOG.md](CHANGELOG.md) lists
what changed since formatelf 0.2.2.

The project is not affiliated with NixOS/patchelf or its authors. `patchelf`
is a compatibility target: its name, its command line and the bytes it
accepts. The `.note.nixos.ldcache` note that `--build-resolution-cache`
writes follows NixOS' format so that the two tools interoperate.

## Drop-in use

The command line follows patchelf's conventions: only an option spelled
exactly as listed is one, and every other word names a file. The Nix package
installs a `patchelf` symlink, and under that name (any `argv[0]` whose base
name is `patchelf`, or `patchelf-<version>` such as `patchelf-0.19.3`) the
program answers as the drop-in it is: `--version` prints
`patchelf 0.19.3-compatible (patchelf-rust 0.1.0)`, and the usage and the
messages say `patchelf`. Under any other name, its own `patchelf-rust`
included, it says `patchelf-rust`.

The `auto-patchelf-rust` personality (any `argv[0]` starting with `auto-`, the
Nix hook's) is a different command line with its own conventions: it takes
`--option=value` and a `--` terminator, and refuses unknown options.

## Install

```sh
nix build github:itsgavinwayne/patchelf-rust   # result/bin/patchelf-rust (+ patchelf symlinks)
nix run  github:itsgavinwayne/patchelf-rust -- --version
```

The flake also exports `autoPatchelfRustHook`, a drop-in for nixpkgs'
`autoPatchelfHook` backed by `auto-patchelf-rust` (see `examples/discord.nix`).

To build without the `patchelf` symlinks:

```sh
nix build --expr '(builtins.getFlake (toString ./.)).packages.x86_64-linux.default.override { patchelfSymlink = false; }'
```

Without Nix:

```sh
cargo build --release            # target/release/patchelf-rust
```

## Usage

```sh
patchelf-rust --set-interpreter /lib/ld-linux-x86-64.so.2 ./prog
patchelf-rust --set-rpath '$ORIGIN/../lib' ./prog
patchelf-rust --print-needed ./prog
patchelf-rust --replace-needed libfoo.so.1 libbar.so.1 ./prog
```

Run `patchelf-rust --help` for the full option list. The flags mirror
patchelf, including `--set-interpreter`,
`--set-rpath`/`--add-rpath`/`--shrink-rpath`,
`--add-needed`/`--remove-needed`/`--replace-needed`, `--set-soname`,
`--set-os-abi`, `--clear-symbol-version`, `--set-execstack`/`--clear-execstack`,
`--rename-dynamic-symbols`, and the NixOS `--build-resolution-cache`.

## Beyond patchelf

The read-only operations (`--print-rpath`, `--print-needed`,
`--print-interpreter`, `--print-soname`) work on binaries whose section
headers have been stripped, recovering the data from `PT_DYNAMIC` and
`PT_INTERP`. Reference patchelf refuses these outright.

`--set-entry-stub FILE` installs position-independent code as the program's
entry point in its own `R+X` section, `.patchelf-rust.entry`. The original
`e_entry` is stored as a 64-bit word at offset 8 of the installed blob and
execution starts at offset 16, so the stub can do early setup (e.g. locate
and map a dynamic loader relative to the executable) and then chain to the
real start. Re-running replaces the stub rather than stacking another.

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
or the reference is absent. The behaviour that differs from the reference's
is listed in [docs/known-differences.md](docs/known-differences.md).

## Testing against patchelf's own suite

`scripts/run-upstream-suite.sh` runs the test suite that ships with
[NixOS/patchelf](https://github.com/NixOS/patchelf) against one patchelf-rust
binary. It clones patchelf at the reference version (0.19.3, or `--ref`),
bootstraps it, builds the suite's fixture programs with `make`, installs the
binary under test as `src/patchelf` (the file every test runs) and runs
`make -C tests check`:

```sh
scripts/run-upstream-suite.sh                          # target/release/patchelf-rust
scripts/run-upstream-suite.sh path/to/patchelf-rust --out results/
scripts/run-upstream-suite.sh --src ~/src/patchelf     # an existing checkout;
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
checks, linkers, zsh, gzip), not patchelf-rust's.

### Fuzzing

`cargo-fuzz` targets cover the read path (`parse`), the write path (`mutate`),
and the argument parser (`cli`). They build on stable via `RUSTC_BOOTSTRAP`:

```sh
RUSTC_BOOTSTRAP=1 cargo fuzz run parse -s none
```

## License

MIT. The license text carries the copyright notices of both the original
author of formatelf and of the modifications made in patchelf-rust; see
[LICENSE](LICENSE).
