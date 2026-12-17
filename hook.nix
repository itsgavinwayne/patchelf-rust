{
  lib,
  makeSetupHook,
  patchelfRust,
  stdenv,
}:
# Drop-in equivalent of nixpkgs' autoPatchelfHook, backed by
# auto-patchelf-rust. The bintools dependency supplies $NIX_BINTOOLS, from
# which auto-patchelf-rust reads the dynamic linker and libc.
makeSetupHook {
  name = "auto-patchelf-rust-hook";
  propagatedBuildInputs = [
    patchelfRust
    stdenv.cc.bintools
  ];
  meta.platforms = lib.platforms.linux;
} ./auto-patchelf-rust-hook.sh
