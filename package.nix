{
  lib,
  rustPlatform,
  # Install `patchelf` and `auto-patchelf` symlinks so patchelf-rust can be
  # used as a drop-in replacement; disable to keep only the `patchelf-rust`
  # binary and its `auto-patchelf-rust` name.
  patchelfSymlink ? true,
}:
rustPlatform.buildRustPackage {
  pname = "patchelf-rust";
  version = (lib.importTOML ./Cargo.toml).package.version;
  src = ./.;
  cargoLock.lockFile = ./Cargo.lock;
  # The test suite needs zig-built fixtures and a reference patchelf, neither
  # of which exists in the build sandbox.
  doCheck = false;
  # auto-patchelf-rust is the multi-call personality selected by argv[0]; the
  # patchelf-compatible names ship under the same flag.
  postInstall = ''
    ln -s patchelf-rust $out/bin/auto-patchelf-rust
  ''
  + lib.optionalString patchelfSymlink ''
    ln -s patchelf-rust $out/bin/patchelf
    ln -s patchelf-rust $out/bin/auto-patchelf
  '';
  meta = {
    description = "An independent implementation of patchelf in Rust: modify the dynamic linker, RPATH and other ELF metadata of executables and shared libraries";
    license = lib.licenses.mit;
    mainProgram = "patchelf-rust";
    platforms = lib.platforms.unix;
  };
}
