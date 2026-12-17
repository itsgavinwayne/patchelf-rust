//! Malformed inputs are refused, never crashed on, hung on or written to, and
//! refused in the reference's words: each of upstream's invalid-elf.sh cases
//! (derived the same way from a real binary) with the message its grep
//! expects, plus the header-level corruptions observed on the reference
//! (report/observations/r11-reference*.txt).

mod fixtures;

use fixtures::{ours, sample};
use patchelf_rust::ir::sht;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

fn tmp(name: &str) -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join(name)
}

/// The fixture's bytes, with the offsets of what the cases corrupt.
struct Base {
    data: Vec<u8>,
    shoff: usize,
    /// Offset of section header `i`'s field `f`.
    shdr: usize,
    shstrndx: u16,
    by_name: Vec<(String, usize)>,
}

impl Base {
    fn load() -> Self {
        let data = std::fs::read(sample("exe-dyn-le")).unwrap();
        let img = patchelf_rust::parser::parse(&data).unwrap();
        let shoff = usize::try_from(img.ehdr.shoff).unwrap();
        let by_name = (0..img.shdrs.len())
            .map(|i| (img.section_name(i).unwrap_or("").to_owned(), i))
            .collect();
        let shdr = usize::from(img.ehdr.shentsize);
        let shstrndx = u16::try_from(img.ehdr.shstrndx).unwrap();
        drop(img);
        Self {
            data,
            shoff,
            shdr,
            shstrndx,
            by_name,
        }
    }
    fn field(&self, i: usize, f: usize) -> usize {
        self.shoff + i * self.shdr + f
    }
    fn section(&self, name: &str) -> usize {
        self.by_name
            .iter()
            .find(|(n, _)| n == name)
            .map_or_else(|| panic!("fixture has {name}"), |(_, i)| *i)
    }
    fn u64_at(&self, at: usize) -> u64 {
        u64::from_le_bytes(self.data[at..at + 8].try_into().unwrap())
    }
    /// A copy named `name` with `bytes` written at `at`.
    fn poke(&self, name: &str, at: usize, bytes: &[u8]) -> PathBuf {
        let mut d = self.data.clone();
        d[at..at + bytes.len()].copy_from_slice(bytes);
        self.write(name, &d)
    }
    fn write(&self, name: &str, data: &[u8]) -> PathBuf {
        let _ = self.shdr;
        let dir = tmp("invalid-inputs");
        let _ = std::fs::create_dir_all(&dir);
        let p = dir.join(name);
        std::fs::write(&p, data).unwrap();
        p
    }
}

/// Run our binary; return (exit code, stderr, stdout). A malformed input
/// must not hang it: after `LIMIT` the child is killed and the test fails
/// saying so, instead of the whole `cargo test` waiting on it.
fn run(args: &[&str]) -> (i32, String, String) {
    const LIMIT: std::time::Duration = std::time::Duration::from_secs(20);
    let started = std::time::Instant::now();
    let mut child = Command::new(ours())
        .args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let status = loop {
        match child.try_wait().unwrap() {
            Some(status) => break status,
            None if started.elapsed() >= LIMIT => {
                let _ = child.kill();
                let _ = child.wait();
                panic!(
                    "{} still running after {LIMIT:?} on {args:?}",
                    ours().display()
                );
            }
            None => std::thread::sleep(std::time::Duration::from_millis(10)),
        }
    };
    let mut out = Vec::new();
    let mut err = Vec::new();
    child.stdout.take().unwrap().read_to_end(&mut out).unwrap();
    child.stderr.take().unwrap().read_to_end(&mut err).unwrap();
    assert!(
        status.code().is_some(),
        "killed by a signal running {args:?}: {}",
        String::from_utf8_lossy(&err)
    );
    (
        status.code().unwrap(),
        String::from_utf8_lossy(&err).into_owned(),
        String::from_utf8_lossy(&out).into_owned(),
    )
}

/// The upstream case: `file` is refused with exit 1 and `message` on stderr,
/// and left untouched.
fn refused(file: &Path, args: &[&str], message: &str) {
    let before = std::fs::read(file).unwrap();
    let mut all: Vec<&str> = args.to_vec();
    all.extend(["--output", "/dev/null", file.to_str().unwrap()]);
    let (code, err, out) = run(&all);
    assert_eq!(code, 1, "{message}: {} ({args:?}): {err}", file.display());
    assert!(
        err.contains(message),
        "expected {message:?} for {:?}, got {err:?}",
        file.file_name()
    );
    assert!(out.is_empty(), "{message}: stdout {out:?}");
    assert_eq!(std::fs::read(file).unwrap(), before, "input modified");
}

/// Upstream's sixteen cases, derived from a real binary exactly as its
/// invalid-elf.sh derives them, each with the message its grep expects.
#[test]
#[allow(clippy::too_many_lines)]
fn the_upstream_cases_are_refused_in_the_references_words() {
    if !fixtures::zig_available() {
        return;
    }
    let b = Base::load();
    let shstr = b.shstrndx as usize;
    let (strtab_off, strtab_size) = (b.u64_at(b.field(shstr, 24)), b.u64_at(b.field(shstr, 32)));
    let dynsec = b.section(".dynamic");
    let dynstr = b.section(".dynstr");
    let verneed = b.section(".gnu.version_r");
    let gnuhash = b.section(".gnu.hash");
    let max64 = u64::MAX.to_le_bytes();

    let f = b.poke("invalid-shrstrtab-idx", 62, &0xffffu16.to_le_bytes());
    refused(&f, &["--print-rpath"], "string table index out of bounds");
    refused(
        &f,
        &["--set-rpath", "/x"],
        "string table index out of bounds",
    );

    let f = b.poke("invalid-shrstrtab-size", b.field(shstr, 32), &max64);
    refused(&f, &["--print-rpath"], "data region extends past file end");
    refused(
        &f,
        &["--set-rpath", "/x"],
        "data region extends past file end",
    );

    let f = b.poke("invalid-shrstrtab-zero", b.field(shstr, 32), &[0; 8]);
    refused(&f, &["--print-rpath"], "string table size is zero");

    let f = b.poke(
        "invalid-shrstrtab-nonterm",
        usize::try_from(strtab_off + strtab_size - 1).unwrap(),
        b"A",
    );
    refused(
        &f,
        &["--print-rpath"],
        "string table is not zero terminated",
    );
    refused(
        &f,
        &["--set-rpath", "/x"],
        "string table is not zero terminated",
    );

    let f = b.poke(
        "invalid-shdr-name",
        b.field(1, 0),
        &0x7fff_ffffu32.to_le_bytes(),
    );
    refused(&f, &["--print-rpath"], "section name offset out of bounds");

    let f = b.poke("invalid-shentsize", 58, &48u16.to_le_bytes());
    refused(&f, &["--print-rpath"], "section headers have wrong size");
    refused(
        &f,
        &["--set-rpath", "/x"],
        "section headers have wrong size",
    );

    let f = b.poke("invalid-dynamic-offset", b.field(dynsec, 24), &max64);
    refused(&f, &["--print-needed"], "data offset extends past file end");
    refused(
        &f,
        &["--set-rpath", "/x"],
        "data offset extends past file end",
    );

    let f = b.poke(
        "invalid-dynamic-unaligned",
        b.field(dynsec, 24),
        &(b.u64_at(b.field(dynsec, 24)) + 1).to_le_bytes(),
    );
    refused(
        &f,
        &["--print-needed"],
        "section content is not naturally aligned",
    );
    refused(
        &f,
        &["--set-rpath", "/x"],
        "section content is not naturally aligned",
    );

    // A DT_NEEDED entry's value (its name's offset into .dynstr); upstream
    // takes the first entry, a DT_NEEDED in its base binary.
    let dyn_off = usize::try_from(b.u64_at(b.field(dynsec, 24))).unwrap();
    let img = patchelf_rust::parser::parse(&b.data).unwrap();
    let needed_slot = img
        .dynamic
        .iter()
        .take_while(|e| e.tag != 0)
        .position(|e| e.tag == 1)
        .expect("a DT_NEEDED entry");
    drop(img);
    let f = b.poke("invalid-dynstr-idx", dyn_off + needed_slot * 16 + 8, &max64);
    refused(&f, &["--print-needed"], "string table index out of bounds");
    refused(
        &f,
        &["--set-rpath", "/x"],
        "string table index out of bounds",
    );

    let dynstr_off = b.u64_at(b.field(dynstr, 24));
    let dynstr_size = b.u64_at(b.field(dynstr, 32));
    let f = b.poke(
        "invalid-dynstr-noterm",
        usize::try_from(dynstr_off + dynstr_size - 1).unwrap(),
        b"A",
    );
    refused(
        &f,
        &["--print-needed"],
        "string table is not NUL-terminated",
    );
    refused(&f, &["--print-rpath"], "string table is not NUL-terminated");

    let verneed_off = usize::try_from(b.u64_at(b.field(verneed, 24))).unwrap();
    let f = b.poke(
        "invalid-verneed-file",
        verneed_off + 4,
        &0x7fff_ffffu32.to_le_bytes(),
    );
    refused(
        &f,
        &["--replace-needed", "libc.so.6", "libx.so"],
        "string table index out of bounds",
    );
    // Read ops that never look at the version records still work.
    assert_eq!(run(&["--print-rpath", f.to_str().unwrap()]).0, 0);

    let mut d = b.data.clone();
    let dyn_size = usize::try_from(b.u64_at(b.field(dynsec, 32))).unwrap();
    d[dyn_off..dyn_off + dyn_size].fill(0xff);
    let f = b.write("invalid-dynamic-noterm", &d);
    refused(
        &f,
        &["--add-debug-tag"],
        "setSubstr: write extends past end of section",
    );
    refused(
        &f,
        &["--set-rpath", "/x"],
        "setSubstr: write extends past end of section",
    );
    // Reading it works: the entries are read to the end.
    assert_eq!(run(&["--print-needed", f.to_str().unwrap()]).0, 0);

    // An unnamed section that symbol entries name is warned about, once per
    // entry, when the rpath is edited or the file relaid out; the edit
    // itself succeeds. Upstream's case is section 1.
    let mut d = b.data.clone();
    d[b.field(1, 0)..b.field(1, 0) + 4].fill(0);
    let refs = patchelf_rust::ops::unnamed_section_refs(&patchelf_rust::parser::parse(&d).unwrap());
    let f = b.write("invalid-unnamed-section", &d);
    let (code, err, _) = run(&["--set-rpath", "/x", f.to_str().unwrap()]);
    assert_eq!(code, 0, "{err}");
    let lines: Vec<&str> = err.lines().collect();
    assert!(!lines.is_empty(), "no warning for section 1");
    assert!(
        lines.iter().all(|l| *l
            == "warning: symbol table entry refers to an unnamed section (index 1), skipping"),
        "{err}"
    );
    assert_eq!(lines.len(), refs.len(), "{err}");
    // The reference's grep.
    assert!(err.contains("warning: ") && err.contains(" refers to an unnamed section"));
    // A read prints nothing of the kind, nor does an unrelated edit.
    assert_eq!(run(&["--print-rpath", f.to_str().unwrap()]).1, "");
    assert_eq!(run(&["--set-os-abi", "GNU", f.to_str().unwrap()]).1, "");
    // A section no symbol names draws no warning.
    let text = b.section(".text");
    let f = b.poke("unnamed-rodata", b.field(b.section(".rodata"), 0), &[0; 4]);
    let refs = patchelf_rust::ops::unnamed_section_refs(
        &patchelf_rust::parser::parse(&std::fs::read(&f).unwrap()).unwrap(),
    );
    if refs.is_empty() {
        assert_eq!(run(&["--set-rpath", "/x", f.to_str().unwrap()]).1, "");
    }
    let _ = text;

    let gnuhash_off = usize::try_from(b.u64_at(b.field(gnuhash, 24))).unwrap();
    // Rename a symbol the fixture does export or import, so the tables are
    // rebuilt and their headers read.
    let img = patchelf_rust::parser::parse(&b.data).unwrap();
    let dynsym = img.find_section(".dynsym").unwrap();
    let name = (1..img.section_data[dynsym].len() / 24)
        .find_map(|i| {
            let rec = &img.section_data[dynsym][i * 24..i * 24 + 24];
            let off = u64::from(u32::from_le_bytes(rec[..4].try_into().unwrap())); // little-endian fixture
            let n = patchelf_rust::ir::cstr(img.dynstr()?, off)?;
            (!n.is_empty()).then(|| n.to_owned())
        })
        .expect("a named dynamic symbol");
    drop(img);
    let map = tmp("invalid-inputs").join("sym-map");
    std::fs::write(&map, format!("{name} {name}_renamed\n")).unwrap();
    let f = b.poke("invalid-gnuhash-buckets", gnuhash_off, &[0; 4]);
    refused(
        &f,
        &["--rename-dynamic-symbols", map.to_str().unwrap()],
        "hash table header out of range",
    );
    let f = b.poke(
        "invalid-gnuhash-maskwords",
        gnuhash_off + 8,
        &0x7fff_ffffu32.to_le_bytes(),
    );
    refused(
        &f,
        &["--rename-dynamic-symbols", map.to_str().unwrap()],
        "hash table header out of range",
    );
    assert_eq!(run(&["--print-rpath", f.to_str().unwrap()]).0, 0);

    // The program header table, out of bounds in either field, and checked
    // before the section header entry size (upstream's invalid-phdr-issue-64
    // has both wrong).
    let f = b.poke("invalid-phdr-offset", 32, &max64);
    refused(&f, &["--print-rpath"], "program header table out of bounds");
    let mut d = b.data.clone();
    d[32..40].copy_from_slice(&max64);
    d[58..60].copy_from_slice(&48u16.to_le_bytes());
    refused(
        &b.write("invalid-phdr-issue-64", &d),
        &["--print-rpath"],
        "program header table out of bounds",
    );

    // sh_addralign == 0 is valid per the spec.
    let note = b.section(".rodata");
    let f = b.poke("valid-note-addralign-zero", b.field(note, 48), &[0; 8]);
    let (code, err, _) = run(&[
        "--set-rpath",
        "/x",
        "--output",
        "/dev/null",
        f.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "{err}");
}

/// The header-level refusals observed on the reference, and that none of
/// them is a crash or a hang.
#[test]
#[allow(clippy::too_many_lines)]
fn header_corruptions_are_refused_in_the_references_words() {
    if !fixtures::zig_available() {
        return;
    }
    let b = Base::load();
    let max64 = u64::MAX.to_le_bytes();
    let with = |at: usize, bytes: &[u8]| {
        let mut d = b.data.clone();
        d[at..at + bytes.len()].copy_from_slice(bytes);
        d
    };
    let check = |name: &str, data: &[u8], message: &str| {
        let f = b.write(name, data);
        refused(&f, &["--print-rpath"], message);
        refused(&f, &["--set-rpath", "/x"], message);
    };
    check("empty", &[], "missing ELF header");
    check("magic-only", &b.data[..4], "missing ELF header");
    check("ident-only", &b.data[..16], "missing ELF header");
    check("short", &b.data[..63], "missing ELF header");
    check("short-52", &b.data[..52], "missing ELF header");
    check(
        "bad-class",
        &with(4, &[5]),
        "ELF executable is not 32 or 64 bit",
    );
    check("bad-data", &with(5, &[3]), "wrong ELF type");
    check("bad-version", &with(6, &[0]), "unsupported ELF version");
    check("bad-version-2", &with(6, &[2]), "unsupported ELF version");
    check(
        "etype-rel",
        &with(16, &1u16.to_le_bytes()),
        "wrong ELF type",
    );
    check(
        "etype-core",
        &with(16, &4u16.to_le_bytes()),
        "wrong ELF type",
    );
    // The reference's order (report/review-fixes/hdr-order.txt): the
    // length before EI_CLASS, the magic after the length, EI_VERSION before
    // EI_CLASS and EI_DATA, the type before the tables.
    let both = |at: usize, bytes: &[u8], at2: usize, bytes2: &[u8]| {
        let mut d = with(at, bytes);
        d[at2..at2 + bytes2.len()].copy_from_slice(bytes2);
        d
    };
    let mut short = b.data[..51].to_vec();
    short[4] = 1; // a 32-bit class, whose 52 bytes 51 is still short of
    check("short-51-class1", &short, "missing ELF header");
    check("bad-magic-full", &with(0, b"\0"), "not an ELF executable");
    check(
        "class-and-version",
        &both(4, &[5], 6, &[0]),
        "unsupported ELF version",
    );
    check(
        "data-and-version",
        &both(5, &[3], 6, &[0]),
        "unsupported ELF version",
    );
    check(
        "class-and-data",
        &both(4, &[5], 5, &[3]),
        "ELF executable is not 32 or 64 bit",
    );
    let mut rel = with(16, &1u16.to_le_bytes());
    rel[40..48].copy_from_slice(&max64); // and a section table past the end
    check("etype-before-tables", &rel, "wrong ELF type");
    let mut rel = with(16, &1u16.to_le_bytes());
    rel[54..56].copy_from_slice(&0u16.to_le_bytes()); // and a bad e_phentsize
    check("etype-before-phentsize", &rel, "wrong ELF type");
    check(
        "phoff-huge",
        &with(32, &max64),
        "program header table out of bounds",
    );
    // A count of 0xffff is read literally (PN_XNUM with no real count in
    // section 0); the table is placed at the file's end so that it runs past
    // it whatever the fixture's size (a 0xffff-entry table fits in a 4 MB one).
    let mut d = with(
        32,
        &u64::try_from(b.data.len() - 2 * 56).unwrap().to_le_bytes(),
    );
    d[56..58].copy_from_slice(&0xffffu16.to_le_bytes());
    check("phnum-huge", &d, "program header table out of bounds");
    check(
        "shoff-huge",
        &with(40, &max64),
        "section header table out of bounds",
    );
    check(
        "shnum-huge",
        &with(60, &0xfffeu16.to_le_bytes()),
        "section header table out of bounds",
    );
    check(
        "phentsize-0",
        &with(54, &0u16.to_le_bytes()),
        "program headers have wrong size",
    );
    check(
        "phentsize-1",
        &with(54, &1u16.to_le_bytes()),
        "program headers have wrong size",
    );
    check(
        "shentsize-0",
        &with(58, &0u16.to_le_bytes()),
        "section headers have wrong size",
    );
    // e_ehsize is the reference's to ignore, and ours to not trip over.
    for ehsize in [0u16, 63, 4096] {
        let f = b.write(
            &format!("ehsize-{ehsize}"),
            &with(52, &ehsize.to_le_bytes()),
        );
        let (code, err, _) = run(&[
            "--set-rpath",
            "/x",
            "--output",
            "/dev/null",
            f.to_str().unwrap(),
        ]);
        assert_eq!(code, 0, "e_ehsize {ehsize}: {err}");
    }
    // Trailing bytes are not ours to judge.
    let mut d = b.data.clone();
    d.extend(std::iter::repeat_n(0x5a, 4096));
    let f = b.write("trailing", &d);
    assert_eq!(
        run(&[
            "--set-rpath",
            "/x",
            "--output",
            "/dev/null",
            f.to_str().unwrap()
        ])
        .0,
        0
    );
}

/// The dynamic string table, read as the reference reads it: a string past
/// its end is "string table index out of bounds", a table without a final
/// NUL is "string table is not NUL-terminated", whatever the operation that
/// reads it; a .dynamic without a terminator takes reads but no entry
/// additions; and a version-need record is only checked when it is used.
#[test]
#[allow(clippy::too_many_lines)]
fn dynamic_strings_are_checked_as_read() {
    if !fixtures::zig_available() {
        return;
    }
    let b = Base::load();
    let dynsec = b.section(".dynamic");
    let dynstr = b.section(".dynstr");
    let dyn_off = usize::try_from(b.u64_at(b.field(dynsec, 24))).unwrap();
    let dyn_size = usize::try_from(b.u64_at(b.field(dynsec, 32))).unwrap();
    let str_off = usize::try_from(b.u64_at(b.field(dynstr, 24))).unwrap();
    let str_size = usize::try_from(b.u64_at(b.field(dynstr, 32))).unwrap();
    let mut d = b.data.clone();
    // The last byte of .dynstr is not a NUL.
    d[str_off + str_size - 1] = b'A';
    let f = b.write("dynstr-noterm", &d);
    refused(&f, &["--print-rpath"], "string table is not NUL-terminated");
    refused(
        &f,
        &["--print-needed"],
        "string table is not NUL-terminated",
    );
    // An edit that reads no string still works.
    assert_eq!(
        run(&[
            "--set-os-abi",
            "GNU",
            "--output",
            "/dev/null",
            f.to_str().unwrap()
        ])
        .0,
        0
    );
    // Size zero, one, huge.
    let f = b.poke("dynstr-size-0", b.field(dynstr, 32), &[0; 8]);
    refused(&f, &["--print-rpath"], "string table is not NUL-terminated");
    let f = b.poke("dynstr-size-1", b.field(dynstr, 32), &1u64.to_le_bytes());
    refused(&f, &["--print-rpath"], "string table index out of bounds");
    let f = b.poke(
        "dynstr-size-huge",
        b.field(dynstr, 32),
        &u64::MAX.to_le_bytes(),
    );
    refused(&f, &["--print-rpath"], "data offset extends past file end");

    // Every DT_NEEDED name is looked up when the rpath is read or set, as
    // the reference does; DT_SONAME only by --print-soname.
    let img = patchelf_rust::parser::parse(&b.data).unwrap();
    let entries: Vec<(i64, u64)> = img
        .dynamic
        .iter()
        .take_while(|e| e.tag != 0)
        .map(|e| (e.tag, e.val))
        .collect();
    drop(img);
    let at = |tag: i64| {
        entries
            .iter()
            .enumerate()
            .find(|(_, (t, _))| *t == tag)
            .map(|(i, _)| dyn_off + i * 16 + 8)
    };
    let needed = at(1).expect("a DT_NEEDED entry");
    let f = b.poke("needed-oob", needed, &(1u64 << 40).to_le_bytes());
    refused(&f, &["--print-needed"], "string table index out of bounds");
    refused(&f, &["--print-rpath"], "string table index out of bounds");
    refused(
        &f,
        &["--set-rpath", "/x"],
        "string table index out of bounds",
    );
    assert_eq!(run(&["--print-interpreter", f.to_str().unwrap()]).0, 0);
    assert_eq!(
        run(&[
            "--set-os-abi",
            "GNU",
            "--output",
            "/dev/null",
            f.to_str().unwrap()
        ])
        .0,
        0
    );

    // A .dynamic with no DT_NULL: reads see the entries, the ops that add
    // one are refused in the reference's words, the others are not.
    let mut d = b.data.clone();
    d[dyn_off..dyn_off + dyn_size].fill(0xff);
    let f = b.write("no-null", &d);
    assert_eq!(run(&["--print-needed", f.to_str().unwrap()]).0, 0);
    assert_eq!(run(&["--print-rpath", f.to_str().unwrap()]).0, 0);
    for op in [
        vec!["--set-rpath", "/x"],
        vec!["--add-rpath", "/x"],
        vec!["--add-needed", "libq.so"],
        vec!["--add-debug-tag"],
        vec!["--no-default-lib"],
    ] {
        refused(&f, &op, "setSubstr: write extends past end of section");
    }
    for op in [
        vec!["--remove-rpath"],
        vec!["--shrink-rpath"],
        vec!["--remove-needed", "libc.so.6"],
        vec!["--replace-needed", "libabsent.so", "libq.so"],
        vec!["--set-os-abi", "GNU"],
        vec!["--clear-execstack"],
    ] {
        let out = tmp("invalid-inputs").join("out");
        let mut all: Vec<&str> = op.clone();
        all.extend(["--output", out.to_str().unwrap(), f.to_str().unwrap()]);
        let (code, err, _) = run(&all);
        assert_eq!(code, 0, "{op:?}: {err}");
    }
    // An empty .dynamic (size 0) is the same, and the file is left alone.
    let f = b.poke("dyn-size-0", b.field(dynsec, 32), &[0; 8]);
    assert_eq!(run(&["--print-rpath", f.to_str().unwrap()]).0, 0);
    refused(
        &f,
        &["--set-rpath", "/x"],
        "setSubstr: write extends past end of section",
    );
    // An odd size: the whole entries are read, the tail left alone.
    let f = b.poke(
        "dynsec-size-odd",
        b.field(dynsec, 32),
        &((dyn_size + 1) as u64).to_le_bytes(),
    );
    let (code, err, _) = run(&[
        "--set-rpath",
        "/x",
        "--output",
        "/dev/null",
        f.to_str().unwrap(),
    ]);
    assert_eq!(code, 0, "{err}");

    // What the library makes of the file without a terminator: the entries
    // are there, the terminator is not.
    let bytes = std::fs::read(tmp("invalid-inputs").join("no-null")).unwrap();
    let img = patchelf_rust::parser::parse(&bytes).unwrap();
    assert!(!img.dynamic.is_empty() && img.dynamic.last().unwrap().tag != 0);
    let f = b.poke("dyn-size-0", b.field(dynsec, 32), &[0; 8]);
    let bytes = std::fs::read(&f).unwrap();
    let img = patchelf_rust::parser::parse(&bytes).unwrap();
    assert_eq!(img.shdrs[dynsec].sh_type, sht::DYNAMIC);
    assert_eq!(img.dynamic.len(), 0);
}
