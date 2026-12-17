# Pre-built zig-cc fixtures for the test suite. Compiling them on demand costs
# ~90s cold (zig builds musl/compiler-rt per target); building here caches the
# result in the store so CI reuses it. The build list mirrors SPECS,
# SPECS_LINKED and build_late_notes in tests/fixtures/mod.rs, in their order; a
# missing entry fails the test that needs it.
{
  stdenv,
  zig,
}:
stdenv.mkDerivation {
  name = "patchelf-rust-zig-fixtures";
  dontUnpack = true;
  # fixupPhase would shrink rpaths and strip, corrupting the fixtures.
  dontFixup = true;
  nativeBuildInputs = [ zig ];
  buildPhase = ''
    export ZIG_GLOBAL_CACHE_DIR=$TMPDIR/zig
    mkdir -p $out
    # build <name> <zig target> <source> <flags...>; the flags may name the
    # fixture and source directories as {dir} and {samples}.
    build() {
      local name=$1 target=$2 source=$3
      shift 3
      local flags=()
      for f in "$@"; do flags+=("''${f//\{dir\}/$out}"); done
      for i in "''${!flags[@]}"; do flags[$i]="''${flags[$i]//\{samples\}/$samples}"; done
      zig cc -target "$target" "''${flags[@]}" "$samples/$source" -o "$out/$name"
    }
    samples=${./tests/samples}
    build exe-x86_64-le x86_64-linux-musl sample.c
    build exe-x86-le x86-linux-musl sample.c
    build so-aarch64-le aarch64-linux-musl sample.c -shared
    build so-ppc64-be powerpc64-linux-musl sample.c -shared
    build so-ppc-be powerpc-linux-musleabi sample.c -shared
    build obj-x86_64 x86_64-linux-musl sample.c -c
    build exe-dyn-le x86_64-linux-gnu sample.c -fPIE -pie -Wl,-rpath,/opt/custom/lib
    build exe-nopie-le x86_64-linux-gnu sample.c -no-pie -fno-pie -Wl,-rpath,/opt/custom/lib
    build exe-bigbss-le x86_64-linux-gnu sample_bigbss.c -fPIE -pie -Wl,-rpath,/opt/custom/lib
    build exe-i386-dyn-le x86-linux-gnu sample.c -fPIE -pie -Wl,-rpath,/opt/custom/lib
    build so-soname-le x86_64-linux-gnu sample.c -shared -Wl,-soname,libsample.so.1
    build exe-mips-be mips-linux-gnueabi sample.c -fPIE -pie
    build exe-bun-le x86_64-linux-gnu sample_bun.c -no-pie -fno-pie
    build so-ver-le x86_64-linux-gnu sample_verlib.c -shared -Wl,-soname,libver.so.1 \
      -Wl,--version-script={samples}/sample_verlib.map
    build exe-notes-le x86_64-linux-gnu sample.c -fPIE -pie -Wl,--build-id=sha1 -Wl,-rpath,/opt/custom/lib
    # SPECS_LINKED: each LINKS entry is a symlink first, so -lver finds so-ver-le.
    ln -s so-ver-le $out/libver.so
    build exe-ver-le x86_64-linux-gnu sample_vermain.c -fPIE -pie -L{dir} -lver -Wl,-rpath,{dir}
    # build_late_notes: two objects linked with the sample_notes.ld script.
    zig cc -target x86_64-linux-gnu -c -o $out/sample_notes.o $samples/sample_notes.c
    zig cc -target x86_64-linux-gnu -c -o $out/sample_notes_s.o $samples/sample_notes.s
    zig cc -target x86_64-linux-gnu -fPIE -pie -nostartfiles -Wl,-T,$samples/sample_notes.ld \
      -o $out/exe-late-notes-le $out/sample_notes.o $out/sample_notes_s.o -lc
    rm $out/sample_notes.o $out/sample_notes_s.o
  '';
  dontInstall = true;
}
