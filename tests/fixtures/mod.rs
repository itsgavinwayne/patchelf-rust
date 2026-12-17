//! On-demand ELF fixtures. Rather than commit binaries, we compile a tiny C
//! source with `zig cc` for several arch/endian/class combinations the first
//! time the fixtures are requested. Requires `zig` on PATH (provided by the
//! dev shell); tests skip themselves when it is absent.
#![allow(dead_code)] // each test binary uses only part of this shared module

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

/// (file name, zig target triple, source file, extra zig cc flags) covering the
/// codec matrix: 64/32-bit and little/big-endian, plus a relocatable object.
const SPECS: &[(&str, &str, &str, &[&str])] = &[
    ("exe-x86_64-le", "x86_64-linux-musl", "sample.c", &[]),
    ("exe-x86-le", "x86-linux-musl", "sample.c", &[]),
    (
        "so-aarch64-le",
        "aarch64-linux-musl",
        "sample.c",
        &["-shared"],
    ),
    (
        "so-ppc64-be",
        "powerpc64-linux-musl",
        "sample.c",
        &["-shared"],
    ),
    (
        "so-ppc-be",
        "powerpc-linux-musleabi",
        "sample.c",
        &["-shared"],
    ),
    ("obj-x86_64", "x86_64-linux-musl", "sample.c", &["-c"]),
    // Dynamically linked: interpreter, DT_NEEDED, DT_RUNPATH.
    (
        "exe-dyn-le",
        "x86_64-linux-gnu",
        "sample.c",
        &["-fPIE", "-pie", "-Wl,-rpath,/opt/custom/lib"],
    ),
    // Non-PIE (ET_EXEC) executable, for the exec growth path.
    (
        "exe-nopie-le",
        "x86_64-linux-gnu",
        "sample.c",
        &["-no-pie", "-fno-pie", "-Wl,-rpath,/opt/custom/lib"],
    ), // PIE with a 256 MiB .bss: a relayout's size must not follow the virtual
    // span between segments.
    (
        "exe-bigbss-le",
        "x86_64-linux-gnu",
        "sample_bigbss.c",
        &["-fPIE", "-pie", "-Wl,-rpath,/opt/custom/lib"],
    ), // 32-bit little-endian dynamic PIE: the Elf32 append path (phentsize 32,
    // 32-bit offsets) alongside the big-endian 32-bit fixtures.
    (
        "exe-i386-dyn-le",
        "x86-linux-gnu",
        "sample.c",
        &["-fPIE", "-pie", "-Wl,-rpath,/opt/custom/lib"],
    ),
    // Shared object carrying a DT_SONAME.
    (
        "so-soname-le",
        "x86_64-linux-gnu",
        "sample.c",
        &["-shared", "-Wl,-soname,libsample.so.1"],
    ),
    // MIPS PIE: exercises DT_MIPS_RLD_MAP_REL and the PT_MIPS_ABIFLAGS segment.
    (
        "exe-mips-be",
        "mips-linux-gnueabi",
        "sample.c",
        &["-fPIE", "-pie"],
    ),
    // bun-style single-file-executable template with a `.bun` section in the
    // data segment. Patching must keep the layout bun's compile backend needs.
    (
        "exe-bun-le",
        "x86_64-linux-gnu",
        "sample_bun.c",
        &["-no-pie", "-fno-pie"],
    ),
    // A library with a version script: its dependents carry a `.gnu.version_r`
    // record naming it (`libver.so.1`).
    (
        "so-ver-le",
        "x86_64-linux-gnu",
        "sample_verlib.c",
        &[
            "-shared",
            "-Wl,-soname,libver.so.1",
            "-Wl,--version-script={samples}/sample_verlib.map",
        ],
    ),
    // Two note sections under one `PT_NOTE` (lld merges them), in the first
    // `PT_LOAD`.
    (
        "exe-notes-le",
        "x86_64-linux-gnu",
        "sample.c",
        &[
            "-fPIE",
            "-pie",
            "-Wl,--build-id=sha1",
            "-Wl,-rpath,/opt/custom/lib",
        ],
    ),
];

/// Fixtures that link against one built above. `{dir}` and `{samples}` in the
/// flags stand for the fixture and source directories, and each `LINKS` entry
/// is a symlink in the fixture directory first (so `-lver` finds `so-ver-le`).
const LINKS: &[(&str, &str)] = &[("libver.so", "so-ver-le")];
const SPECS_LINKED: &[(&str, &str, &str, &[&str])] = &[(
    "exe-ver-le",
    "x86_64-linux-gnu",
    "sample_vermain.c",
    &["-fPIE", "-pie", "-L{dir}", "-lver", "-Wl,-rpath,{dir}"],
)];

/// The patchelf-rust binary under test.
pub fn ours() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_patchelf-rust"))
}

/// Run a read-only op on `file` and return its stdout, asserting success.
pub fn out(bin: &Path, op: &str, file: &Path) -> String {
    let o = retry_txtbusy(|| Command::new(bin).arg(op).arg(file).output()).unwrap();
    assert!(o.status.success(), "{op} on {} failed", file.display());
    String::from_utf8_lossy(&o.stdout).into_owned()
}

/// Path to the named fixture.
pub fn sample(name: &str) -> PathBuf {
    samples()
        .into_iter()
        .find(|p| p.file_name().unwrap() == name)
        .unwrap()
}

/// A writable copy of a fixture, named with `suffix` to keep cases isolated.
pub fn copy(name: &str, suffix: &str) -> PathBuf {
    copy_from(&sample(name), suffix)
}

/// A writable copy of an arbitrary source binary, named with `suffix`. Sources
/// may live read-only in the Nix store (toolchain fixtures), so the copy is
/// made writable.
pub fn copy_from(src: &Path, suffix: &str) -> PathBuf {
    let name = src.file_name().unwrap().to_string_lossy();
    let dst = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}.{suffix}"));
    let _ = std::fs::remove_file(&dst);
    std::fs::copy(src, &dst).unwrap();
    let mut perms = std::fs::metadata(&dst).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
    std::fs::set_permissions(&dst, perms).unwrap();
    dst
}

/// A copy of `src` at `dst`, writable: `std::fs::copy` keeps the source's
/// mode, and a fixture from the Nix store is read-only, which the build user
/// of a `nix flake check` then cannot overwrite or write into.
pub fn copy_to(src: &Path, dst: &Path) {
    let _ = std::fs::remove_file(dst);
    std::fs::copy(src, dst).unwrap();
    let mut perms = std::fs::metadata(dst).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
    std::fs::set_permissions(dst, perms).unwrap();
}

fn env_paths(vars: &[&str]) -> Vec<PathBuf> {
    vars.iter()
        .filter_map(|v| std::env::var_os(v).map(PathBuf::from))
        .collect()
}

/// Dynamic executables from diverse compilers/libcs/runtimes, exported as TC_*
/// by the `toolchains` dev shell. Empty outside that shell.
pub fn toolchain_exes() -> Vec<PathBuf> {
    env_paths(&[
        "TC_GCC_GLIBC",
        "TC_CLANG_GLIBC",
        "TC_GCC_MUSL",
        "TC_CLANG_MUSL",
        "TC_CXX",
        "TC_RUST",
        "TC_GO_CGO",
        // Other compiled languages (dynamic): Fortran, Ada, D, Haskell, OCaml.
        "TC_FORTRAN",
        "TC_ADA",
        "TC_D",
        "TC_HASKELL",
        "TC_OCAML",
        // Transformation states that keep their section headers, so the
        // mutation laws apply: DT_RELR-packed and .note.gnu.property (CET).
        "TC_RELR",
        "TC_GNU_PROPERTY",
        // Feature-driven shapes: TLS (PT_TLS) and a many-NEEDED binary with a
        // heavy .dynamic that stresses PHT relocation.
        "TC_TLS",
        "TC_MANY_NEEDED",
    ])
}

/// Patchable dynamic binaries that lack a `PT_INTERP` (static-PIE): rpath and
/// needed laws apply, but interpreter laws do not.
pub fn toolchain_no_interp() -> Vec<PathBuf> {
    env_paths(&["TC_STATIC_PIE"])
}

/// Shared objects from the same runtimes (Rust cdylib, versioned C++ lib, Go
/// c-shared): no `PT_INTERP`, but `DT_SONAME`, exported dynsym and versions.
pub fn toolchain_sos() -> Vec<PathBuf> {
    env_paths(&["TC_RUST_CDYLIB", "TC_CXX_SO", "TC_GO_CSHARED"])
}

/// Apply our patchelf-rust to `file`, asserting success.
pub fn patch(file: &Path, args: &[&str]) {
    let st = retry_txtbusy(|| Command::new(ours()).args(args).arg(file).status()).unwrap();
    assert!(st.success(), "patch {args:?} failed");
}

/// Run our patchelf-rust with `args` on `file` and return (success, stderr).
///
/// The reference patchelf, but only if both it and zig are present; otherwise
/// the caller skips (and the missing tool is named on stderr once). Differential tests gate on this.
pub fn guard() -> Option<PathBuf> {
    zig_available().then(c_patchelf).flatten()
}

/// Run `f`, retrying while it fails with `ETXTBSY`. On some bind mounts
/// (the virtiofs of `OrbStack`, and its overlayfs too) a copy of a binary, or the
/// `exec` of a fresh copy, fails that way for some tens of milliseconds while
/// another thread writes or executes another copy of the same binary; the
/// tests that copy and run the binary under test in parallel hit it about
/// every other run. Waits 10–20 ms between tries, for at most a second.
pub fn retry_txtbusy<T>(mut f: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    const CAP: std::time::Duration = std::time::Duration::from_secs(1);
    let started = std::time::Instant::now();
    loop {
        match f() {
            Ok(v) => return Ok(v),
            Err(e)
                if e.kind() == std::io::ErrorKind::ExecutableFileBusy
                    && started.elapsed() < CAP =>
            {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(e) => return Err(e),
        }
    }
}

/// Say once per process that a tool the tests need is missing, so a test
/// that returns early for it is visible in the output and not a silent pass.
fn note_missing(what: &'static str) {
    static SAID: OnceLock<()> = OnceLock::new();
    if SAID.set(()).is_ok() {
        eprintln!("skipping tests that need {what}");
    }
}

/// Execute `file` and assert success, but skip silently when its `PT_INTERP`
/// loader is absent (e.g. the nix build sandbox has no `/lib64/ld-linux`).
pub fn assert_runs(file: &Path) {
    use patchelf_rust::ir::pt;
    let buf = std::fs::read(file).unwrap();
    let img = patchelf_rust::parser::parse(&buf).unwrap();
    if let Some(seg) = img.phdrs.iter().find(|p| p.p_type == pt::INTERP) {
        let start = usize::try_from(seg.offset).unwrap();
        let end = start + usize::try_from(seg.filesz).unwrap();
        let interp = String::from_utf8_lossy(&buf[start..end])
            .trim_end_matches('\0')
            .to_string();
        if !Path::new(&interp).exists() {
            eprintln!(
                "skipping exec of {}: loader {interp} absent",
                file.display()
            );
            return;
        }
    }
    assert!(
        retry_txtbusy(|| Command::new(file).status())
            .unwrap()
            .success(),
        "{} failed to run",
        file.display()
    );
}

/// The loader resolves dynamic strings via `DT_STRTAB`'s address, not the section
/// header, so after a relayout `DT_STRTAB` must point at the relocated .dynstr.
pub fn assert_dynstr_synced(file: &Path) {
    use patchelf_rust::ir::dt;
    let buf = std::fs::read(file).unwrap();
    let img = patchelf_rust::parser::parse(&buf).unwrap();
    let strtab = img
        .dynamic
        .iter()
        .find(|d| d.tag == dt::STRTAB)
        .unwrap()
        .val;
    let dynstr = img.shdrs[img.find_section(".dynstr").unwrap()].addr;
    assert_eq!(strtab, dynstr, "DT_STRTAB not synced to moved .dynstr");
}

/// Path to the reference C patchelf, if it has been built. `PATCHELF_REFERENCE`
/// overrides the default relative path so tools that build in a copy of the
/// tree (e.g. cargo-mutants) can still locate it.
pub fn c_patchelf() -> Option<PathBuf> {
    let p = match std::env::var_os("PATCHELF_REFERENCE") {
        Some(p) => PathBuf::from(p),
        None => PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../patchelf/src/patchelf"),
    };
    let found = p.exists();
    if !found {
        note_missing("the reference patchelf (build it and set PATCHELF_REFERENCE)");
    }
    found.then_some(p)
}

pub fn zig_available() -> bool {
    let ok = std::env::var_os("PATCHELF_RUST_ZIG_FIXTURES").is_some()
        || tool_available("zig", &["version"]);
    if !ok {
        note_missing("zig on PATH (the ELF fixtures are compiled with it)");
    }
    ok
}

/// True if `cmd args...` runs and exits successfully.
pub fn tool_available(cmd: &str, args: &[&str]) -> bool {
    Command::new(cmd)
        .args(args)
        .output()
        .is_ok_and(|o| o.status.success())
}

fn dir() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        // Prefer fixtures pre-built by nix (zig-fixtures.nix), so the sandbox
        // does not pay the ~90s cold zig compile.
        if let Some(pre) = std::env::var_os("PATCHELF_RUST_ZIG_FIXTURES") {
            return PathBuf::from(pre);
        }
        let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("elf-fixtures");
        let samples = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("samples");
        std::fs::create_dir_all(&d).unwrap();
        let cache = d.join(".zig-cache");
        let build = |out: &Path, target: &str, src: &str, extra: &[&str]| {
            let flags: Vec<String> = extra
                .iter()
                .map(|f| {
                    f.replace("{dir}", d.to_str().unwrap())
                        .replace("{samples}", samples.to_str().unwrap())
                })
                .collect();
            Command::new("zig")
                .args(["cc", "-target", target])
                .args(&flags)
                .arg(samples.join(src))
                .arg("-o")
                .arg(out)
                .env("ZIG_GLOBAL_CACHE_DIR", &cache)
                .status()
                .expect("run zig cc")
        };
        for (name, target, src, extra) in SPECS {
            let out = d.join(name);
            if out.exists() {
                continue;
            }
            assert!(
                build(&out, target, src, extra).success(),
                "zig cc failed for {name} ({target})"
            );
        }
        for (link, target) in LINKS {
            let _ = std::os::unix::fs::symlink(target, d.join(link));
        }
        for (name, target, src, extra) in SPECS_LINKED {
            let out = d.join(name);
            if out.exists() {
                continue;
            }
            assert!(
                build(&out, target, src, extra).success(),
                "zig cc failed for {name} ({target})"
            );
        }
        build_late_notes(&d, &samples, &cache);
        d
    })
}

/// `exe-late-notes-le`: `sample_notes.c` and `sample_notes.s` linked with the
/// `sample_notes.ld` linker script (two note sections in the data segment under
/// one `PT_NOTE`, one in the header segment), so note segments can be watched
/// through a relayout that moves only some of them.
fn build_late_notes(d: &Path, samples: &Path, cache: &Path) {
    const NAME: &str = "exe-late-notes-le";
    let out = d.join(NAME);
    if out.exists() {
        return;
    }
    let zig = |args: &[&str]| {
        Command::new("zig")
            .arg("cc")
            .arg("-target")
            .arg("x86_64-linux-gnu")
            .args(args)
            .env("ZIG_GLOBAL_CACHE_DIR", cache)
            .status()
            .expect("run zig cc")
            .success()
    };
    let c_o = d.join("sample_notes.o");
    let s_o = d.join("sample_notes_s.o");
    assert!(zig(&[
        "-c",
        "-o",
        c_o.to_str().unwrap(),
        samples.join("sample_notes.c").to_str().unwrap()
    ]));
    assert!(zig(&[
        "-c",
        "-o",
        s_o.to_str().unwrap(),
        samples.join("sample_notes.s").to_str().unwrap()
    ]));
    let script = format!("-Wl,-T,{}", samples.join("sample_notes.ld").display());
    assert!(zig(&[
        "-fPIE",
        "-pie",
        "-nostartfiles",
        script.as_str(),
        "-o",
        out.to_str().unwrap(),
        c_o.to_str().unwrap(),
        s_o.to_str().unwrap(),
        "-lc",
    ]));
    let _ = std::fs::remove_file(c_o);
    let _ = std::fs::remove_file(s_o);
}

/// Paths to all generated fixtures.
pub fn samples() -> Vec<PathBuf> {
    SPECS
        .iter()
        .chain(SPECS_LINKED)
        .map(|(name, ..)| dir().join(name))
        .chain(std::iter::once(dir().join("exe-late-notes-le")))
        .collect()
}
