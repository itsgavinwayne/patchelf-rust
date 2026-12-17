//! Dynamic strings are byte strings: the ELF format puts no encoding on
//! `.dynstr`, and the loader matches names byte for byte. A `DT_NEEDED` or
//! run path that is not UTF-8 must not make an operation fail (the reference
//! reads and rewrites such files; this program did too before its input
//! checks), is shown lossily, and keeps its bytes through every edit.

mod fixtures;

use fixtures::{copy, ours, sample};
use patchelf_rust::ir::ElfImage;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;

fn tmp(name: impl AsRef<Path>) -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join(name)
}

/// A `DT_NEEDED` name and a run path spelled in bytes that are not UTF-8.
fn odd() -> (Vec<u8>, Vec<u8>) {
    (
        b"lib\xff\xfe\x80.so".to_vec(),
        b"/tmp/\xff\xfe\x80/liblib".to_vec(),
    )
}

/// The fixture's bytes with `libc.so.6` and its run path replaced, in place
/// and at the same lengths, by the odd name and directory.
fn odd_fixture() -> Vec<u8> {
    let mut data = std::fs::read(sample("exe-dyn-le")).unwrap();
    let img = patchelf_rust::parser::parse(&data).unwrap();
    let dynstr = img.find_section(".dynstr").unwrap();
    let start = usize::try_from(img.shdrs[dynstr].offset).unwrap();
    let len = usize::try_from(img.shdrs[dynstr].size).unwrap();
    drop(img);
    let table = &mut data[start..start + len];
    let (lib, dir) = odd();
    for (from, to) in [
        (b"libc.so.6".as_slice(), lib),
        (b"/opt/custom/lib".as_slice(), dir),
    ] {
        assert_eq!(from.len(), to.len());
        let at = table
            .windows(from.len())
            .position(|w| w == from)
            .unwrap_or_else(|| panic!("{:?} not in .dynstr", String::from_utf8_lossy(from)));
        table[at..at + to.len()].copy_from_slice(&to);
    }
    data
}

/// A copy of `data` in a scratch directory of the calling test's own (the
/// tests run in parallel).
fn write(test: &str, name: &str, data: &[u8]) -> PathBuf {
    let dir = tmp(format!("non-utf8-{test}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join(name);
    std::fs::write(&p, data).unwrap();
    p
}

/// The odd directory is one fixed path, so the tests take turns using it.
fn odd_dir_turn() -> std::sync::MutexGuard<'static, ()> {
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    TURN.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// (exit code, stdout, stderr) of our binary.
fn run(args: &[&str]) -> (i32, Vec<u8>, String) {
    let o = Command::new(ours()).args(args).output().unwrap();
    (
        o.status.code().unwrap(),
        o.stdout,
        String::from_utf8_lossy(&o.stderr).into_owned(),
    )
}

fn parse(p: &Path) -> ElfImage<'static> {
    let buf: &'static [u8] = Box::leak(std::fs::read(p).unwrap().into_boxed_slice());
    patchelf_rust::parser::parse(buf).unwrap()
}

fn lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// The odd directory (under /tmp, the only place a 15-byte absolute path
/// fits the fixture's rpath slot), holding the odd name as an ELF of the
/// fixture's machine; removed again when `g` drops.
struct OddDir(PathBuf);

impl Drop for OddDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn make_dir(_turn: &std::sync::MutexGuard<'static, ()>) -> OddDir {
    let (lib, dir) = odd();
    let d = PathBuf::from(OsStr::from_bytes(&dir));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::copy(sample("exe-dyn-le"), d.join(OsStr::from_bytes(&lib))).unwrap();
    OddDir(d)
}

/// Reading works and shows the bytes lossily; the edits keep them.
#[test]
fn non_utf8_names_are_read_shown_lossily_and_kept_through_edits() {
    if !fixtures::zig_available() {
        return;
    }
    let data = odd_fixture();
    let (lib, dir) = odd();
    let names = patchelf_rust::ops::needed_bytes(&parse(&write("read", "probe", &data))).unwrap();
    assert!(names.contains(&lib), "the fixture carries the odd name");
    assert_eq!(
        names.iter().map(|n| lossy(n)).collect::<Vec<_>>(),
        patchelf_rust::ops::needed(&parse(&write("read", "probe2", &data))).unwrap()
    );
    assert!(lossy(&lib).contains('\u{FFFD}'));

    let f = write("read", "print", &data);
    let (code, out, err) = run(&["--print-needed", f.to_str().unwrap()]);
    assert_eq!(code, 0, "{err}");
    let printed = lossy(&out);
    assert!(printed.lines().any(|l| l == lossy(&lib)), "{printed:?}");
    assert!(
        printed.lines().any(|l| l == "libpthread.so.0"),
        "{printed:?}"
    );
    let (code, out, err) = run(&["--print-rpath", f.to_str().unwrap()]);
    assert_eq!(
        (code, lossy(&out)),
        (0, format!("{}\n", lossy(&dir))),
        "{err}"
    );
    let (code, _, err) = run(&["--print-soname", f.to_str().unwrap()]);
    assert_eq!(code, 0, "{err}");

    // The reference reads the same file too, printing the raw bytes.
    if let Some(reference) = fixtures::guard() {
        let o = Command::new(&reference)
            .args(["--print-needed", f.to_str().unwrap()])
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", lossy(&o.stderr));
        assert!(o.stdout.windows(lib.len()).any(|w| w == lib));
    }

    // set-rpath rewrites the rpath's slot; the names are not touched.
    let f = write("read", "set", &data);
    let (code, _, err) = run(&["--set-rpath", "/x", f.to_str().unwrap()]);
    assert_eq!(code, 0, "{err}");
    let img = parse(&f);
    assert_eq!(patchelf_rust::rpath::read_bytes(&img).unwrap(), b"/x");
    assert_eq!(patchelf_rust::ops::needed_bytes(&img).unwrap(), names);
    // add-rpath joins onto the run path's bytes as they are.
    let f = write("read", "add", &data);
    let (code, _, err) = run(&["--add-rpath", "/y", f.to_str().unwrap()]);
    assert_eq!(code, 0, "{err}");
    let img = parse(&f);
    let mut want = dir.clone();
    want.extend_from_slice(b":/y");
    assert_eq!(patchelf_rust::rpath::read_bytes(&img).unwrap(), want);
    assert!(
        !want.windows(3).any(|w| w == b"\xef\xbf\xbd"),
        "no U+FFFD written"
    );
    // shrink-rpath keeps the directory that resolves the odd name, as its bytes.
    let turn = odd_dir_turn();
    let _odd_dir = make_dir(&turn);
    let f = write("read", "shrink", &data);
    let (code, _, err) = run(&["--shrink-rpath", f.to_str().unwrap()]);
    assert_eq!(code, 0, "{err}");
    let img = parse(&f);
    assert_eq!(patchelf_rust::rpath::read_bytes(&img).unwrap(), dir);
    // Edits of other names leave the odd one alone.
    let f = write("read", "remove", &data);
    let (code, _, err) = run(&["--remove-needed", "libpthread.so.0", f.to_str().unwrap()]);
    assert_eq!(code, 0, "{err}");
    // The fixture's own list minus that library, in its order (which zig's
    // link order decides).
    let kept: Vec<Vec<u8>> = names
        .iter()
        .filter(|n| n.as_slice() != b"libpthread.so.0")
        .cloned()
        .collect();
    assert!(kept.contains(&lib));
    assert_eq!(patchelf_rust::ops::needed_bytes(&parse(&f)).unwrap(), kept);
    let f = write("read", "replace", &data);
    let (code, _, err) = run(&[
        "--replace-needed",
        "libpthread.so.0",
        "libq.so.9",
        f.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "{err}");
    let replaced: Vec<Vec<u8>> = names
        .iter()
        .map(|n| {
            if n.as_slice() == b"libpthread.so.0" {
                b"libq.so.9".to_vec()
            } else {
                n.clone()
            }
        })
        .collect();
    let got = patchelf_rust::ops::needed_bytes(&parse(&f)).unwrap();
    assert_eq!(got, replaced);
    // The reference rewrites it as well.
    if let Some(reference) = fixtures::guard() {
        let g = copy("exe-dyn-le", "non-utf8-ref");
        std::fs::write(&g, &data).unwrap();
        let o = Command::new(&reference)
            .args(["--set-rpath", "/x", g.to_str().unwrap()])
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", lossy(&o.stderr));
    }
}

/// The ld-cache note carries the names and the directories as their bytes.
#[test]
fn the_note_keeps_non_utf8_bytes() {
    if !fixtures::zig_available() {
        return;
    }
    let (lib, dir) = odd();
    let needed = vec![lib.clone()];
    let mut want = b"=".to_vec();
    want.extend_from_slice(&dir);
    want.push(b'/');
    want.extend_from_slice(&lib);
    // The CLI's values are UTF-8, so the odd run path goes in through the
    // library, as a real file would carry it.
    let mut img = parse(&write("note", "note", &odd_fixture()));
    assert_eq!(patchelf_rust::rpath::read_bytes(&img).unwrap(), dir);
    let turn = odd_dir_turn();
    let _ = std::fs::remove_dir_all(Path::new(OsStr::from_bytes(&dir)));
    let cache = patchelf_rust::ldcache::resolve(&needed, &dir);
    // No such directory yet: a hint with the bytes.
    let mut hint = b"?".to_vec();
    hint.extend_from_slice(&dir);
    assert_eq!(cache[lib.as_slice()], hint);
    let _odd_dir = make_dir(&turn);
    let cache = patchelf_rust::ldcache::resolve(&needed, &dir);
    assert_eq!(cache[lib.as_slice()], want);
    let mut report = patchelf_rust::ops::Report::default();
    patchelf_rust::ops::apply(
        &mut img,
        &patchelf_rust::cli::Operation::BuildResolutionCache,
        &patchelf_rust::ops::Modifiers::default(),
        &mut report,
    )
    .unwrap();
    let i = img.find_section(".note.nixos.ldcache").unwrap();
    let note = &img.section_data[i];
    assert!(
        note.windows(lib.len()).any(|w| w == lib),
        "the note names the library as its bytes"
    );
    assert!(
        note.windows(want.len()).any(|w| w == want),
        "and resolves it as its bytes"
    );
}
