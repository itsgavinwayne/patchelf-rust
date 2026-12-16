# Reference patchelf for the differential tests: the release the behaviour is
# aligned with (its own test suite is run by scripts/run-upstream-suite.sh).
# Nixpkgs' patchelf follows its own schedule, so the release is pinned as a
# fixed-output fetch instead of taken from nixpkgs.
{
  lib,
  stdenv,
  fetchFromGitHub,
  autoreconfHook,
}:
stdenv.mkDerivation {
  pname = "patchelf-reference";
  version = "0.19.3";
  src = fetchFromGitHub {
    owner = "NixOS";
    repo = "patchelf";
    rev = "2b4b49d36b62690860414dd127f567be4f1f3208";
    hash = "sha256-jeHuH5wi8yEs148ApY636xkVhp4jT5tRZHTluW4AQtY=";
  };
  nativeBuildInputs = [ autoreconfHook ];
  doCheck = false;
}
