#!/bin/bash
# Run patchelf's own test suite against one patchelf-rust binary.
#
#   scripts/run-upstream-suite.sh [BINARY] [--src DIR] [--ref REF] [--out DIR]
#
# BINARY defaults to target/release/patchelf-rust. The suite is `make -C tests
# check` in a checkout of NixOS/patchelf at REF (a tag or commit, default
# 0.19.3): --src DIR names an existing checkout, otherwise one is cloned
# (shallow) into ${PATCHELF_RUST_CACHE:-$HOME/.cache/patchelf-rust}/patchelf-<ref>
# and bootstrapped (autoreconf, configure). make builds the suite's fixture
# programs for this host. The binary under test is installed as src/patchelf,
# the file every test runs, and the `src/patchelf` of a --src checkout is put
# back afterwards.
#
# Every test runs through a LOG_COMPILER wrapper under `ulimit -f 1048576;
# ulimit -t 30`, and `make check` itself under `ulimit -t 300` and a timeout,
# so a runaway binary can neither fill the disk nor hang the suite. The binary
# is installed as itself, never through a wrapper script: some tests read
# ../src/patchelf as an ELF file.
#
# Needs: bash, git, make, autoconf, automake, a C and a C++ compiler
# (upstream's configure looks for one), binutils (readelf, strip, objcopy),
# coreutils (timeout). Optional: zsh, gzip, lld/gold/mold; the tests that need
# them skip otherwise. Linux only: the fixtures are Linux executables.
set -u

REF=0.19.3
SRC=
OUT=
SUITE_TIMEOUT=${SUITE_TIMEOUT:-3600}
REPO=$(cd "$(dirname "$0")/.." && pwd)

usage() { sed -n '2,8p' "$0" | sed 's/^# \{0,1\}//'; exit "${1:-0}"; }
die() { echo "run-upstream-suite.sh: $*" >&2; exit 2; }

while [ $# -gt 0 ]; do
    case $1 in
        --src) SRC=${2:?}; shift 2 ;;
        --ref) REF=${2:?}; shift 2 ;;
        --out) OUT=${2:?}; shift 2 ;;
        -h|--help) usage 0 ;;
        -*) die "unknown option $1" ;;
        *) [ -z "${BIN:-}" ] || die "two binaries given"; BIN=$1; shift ;;
    esac
done
BIN=${BIN:-$REPO/target/release/patchelf-rust}
[ -x "$BIN" ] || die "no such binary: $BIN"
BIN=$(readlink -f "$BIN")
[ "$(uname -s)" = Linux ] || die "the suite's fixtures are Linux executables; run this on Linux"
for tool in git make autoreconf cc c++ readelf timeout; do
    command -v "$tool" >/dev/null || die "$tool is needed"
done
OUT=${OUT:-$REPO/target/upstream-suite/$(uname -m)}
rm -rf "$OUT" && mkdir -p "$OUT/logs"
LOG=$OUT/run.log

# The checkout: an existing one, or a cached shallow clone, bootstrapped.
if [ -n "$SRC" ]; then
    TREE=$(readlink -f "$SRC") || die "no such checkout: $SRC"
else
    TREE=${PATCHELF_RUST_CACHE:-$HOME/.cache/patchelf-rust}/patchelf-$REF
    if [ ! -d "$TREE/.git" ]; then
        mkdir -p "$(dirname "$TREE")"
        rm -rf "$TREE"
        echo "cloning NixOS/patchelf at $REF into $TREE" | tee -a "$LOG"
        if ! git clone --quiet --depth 1 --branch "$REF" https://github.com/NixOS/patchelf "$TREE" >&2; then
            # Not a tag or branch name: a full clone, then check it out.
            rm -rf "$TREE"
            git clone --quiet https://github.com/NixOS/patchelf "$TREE" >&2 || die "could not clone NixOS/patchelf"
            git -C "$TREE" checkout --quiet "$REF" >&2 || die "could not check out $REF"
        fi
    fi
fi
[ -f "$TREE/tests/Makefile.am" ] || die "not a patchelf checkout: $TREE"
if [ ! -f "$TREE/tests/Makefile" ]; then
    echo "bootstrapping $TREE (autoreconf, configure)" | tee -a "$LOG"
    (cd "$TREE" && { [ -x ./bootstrap.sh ] && ./bootstrap.sh || autoreconf --install --force; } &&
        ./configure) > "$OUT/bootstrap.log" 2>&1 || die "bootstrap failed, see $OUT/bootstrap.log"
fi

# An existing src/patchelf (a built reference, usually) is put back afterwards.
SAVED=
if [ -n "$SRC" ] && [ -f "$TREE/src/patchelf" ] && [ ! -L "$TREE/src/patchelf" ]; then
    SAVED=$(mktemp)
    cp -p "$TREE/src/patchelf" "$SAVED"
fi
restore() {
    if [ -n "$SAVED" ]; then cp -p "$SAVED" "$TREE/src/patchelf"; rm -f "$SAVED"; fi
}
trap restore EXIT

# Fixture programs built for another machine (a checkout shared between
# architectures) would make the suite fail for the wrong reason: start over.
# Every program make check builds must exist and carry this host's e_machine,
# the little-endian u16 at offset 18.
case $(uname -m) in
    aarch64) want=183 ;;
    x86_64) want=62 ;;
    *) want=0 ;;
esac
if [ "$want" != 0 ]; then
    print_mk=$OUT/print-check-programs.mk
    printf 'print-check-programs:\n\t@echo $(check_PROGRAMS) $(check_DATA)\n' > "$print_mk"
    foreign=0
    for p in $(make -s -C "$TREE/tests" -f Makefile -f "$print_mk" print-check-programs 2>/dev/null); do
        case $p in *.debug) continue ;; esac
        [ -f "$TREE/tests/$p" ] || { foreign=1; break; }
        have=$(od -An -t u2 -j 18 -N 2 "$TREE/tests/$p" | tr -d ' ')
        [ "$have" = "$want" ] || { foreign=1; break; }
    done
    if [ "$foreign" = 1 ]; then
        echo "fixtures missing or built for another machine; make clean" | tee -a "$LOG"
        make -C "$TREE/tests" clean >> "$LOG" 2>&1
    fi
fi
rm -rf "$TREE/tests/scratch" "$TREE"/tests/*.log "$TREE"/tests/*.trs "$TREE/tests/test-suite.log"

# Install the binary under test as the patchelf the tests run.
rm -f "$TREE/src/patchelf"
cp "$BIN" "$TREE/src/patchelf"
chmod 755 "$TREE/src/patchelf"

# LOG_COMPILER: the resource limits every invocation must have.
LIMITS=$OUT/limits.sh
cat > "$LIMITS" <<'EOF'
#!/bin/sh
ulimit -f 1048576 || echo "limits.sh: cannot cap file size" >&2
ulimit -t 30 || echo "limits.sh: cannot cap CPU time" >&2
exec "$@"
EOF
chmod 755 "$LIMITS"

{
    echo "binary: $BIN ($(sha256sum < "$BIN" | cut -c1-16))"
    echo "suite:  $TREE at $(git -C "$TREE" describe --tags --always 2>/dev/null)"
    echo "host:   $(uname -sm)"
    echo "version: $("$TREE/src/patchelf" --version 2>&1)"
} | tee "$LOG"

rc=0
(
    cd "$TREE" || exit 1
    ulimit -t 300
    timeout --kill-after=60 "$SUITE_TIMEOUT" make -C tests check "LOG_COMPILER=$LIMITS"
) > "$OUT/make-check.log" 2>&1 || rc=$?
echo "make check exit $rc" | tee -a "$LOG"
cp "$TREE"/tests/*.log "$TREE"/tests/*.trs "$OUT/logs/" 2>/dev/null
cp "$TREE/tests/test-suite.log" "$OUT/" 2>/dev/null
rm -rf "$TREE/tests/scratch"

# The tally: one .trs per test (a test listed twice in TESTS keeps one), and
# automake's own summary line, which counts that test twice.
pass=0 fail=0 skip=0 xfail=0 xpass=0 error=0
for trs in "$TREE"/tests/*.trs; do
    [ -f "$trs" ] || continue
    case $(grep '^:test-result:' "$trs") in
        *PASS) pass=$((pass + 1)) ;;
        *FAIL) fail=$((fail + 1)) ;;
        *SKIP) skip=$((skip + 1)) ;;
        *XFAIL) xfail=$((xfail + 1)) ;;
        *XPASS) xpass=$((xpass + 1)) ;;
        *ERROR) error=$((error + 1)) ;;
    esac
done
{
    echo "tests/.trs tally: PASS $pass  FAIL $fail  SKIP $skip  XFAIL $xfail  XPASS $xpass  ERROR $error"
    grep -E '^# (TOTAL|PASS|FAIL|SKIP|XFAIL|XPASS|ERROR):' "$TREE/tests/test-suite.log" 2>/dev/null | tr '\n' ' '
    echo
    for trs in "$TREE"/tests/*.trs; do
        case $(grep '^:test-result:' "$trs" 2>/dev/null) in
            *FAIL|*XPASS|*ERROR) echo "  $(grep '^:test-result:' "$trs" | cut -d' ' -f2-)  $(basename "$trs" .trs)" ;;
        esac
    done
    echo "logs: $OUT"
    case $(uname -m) in
        aarch64) echo "expected on aarch64 Linux (reference: the same): PASS 65  FAIL 0  SKIP 9" ;;
        x86_64) echo "expected on x86_64 Linux (reference: the same): PASS 69  FAIL 0  SKIP 5; with lld installed and a native kernel: TOTAL 75  PASS 71  SKIP 4  FAIL 0" ;;
    esac
    echo "skips are upstream's own gates (32-bit binaries, MIPS, uname -m checks, linkers, zsh, gzip)"
} | tee -a "$LOG"
exit "$rc"
