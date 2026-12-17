//! Inputs the reference accepts and we used to refuse (upstream's
//! no-rpath-pie-powerpc, no-rpath-sparc, phdr-corruption, empty-note,
//! contiguous-note-sections and no-dynamic-section): a writable and executable
//! `PT_LOAD`, segments that are not page-congruent, an entry point outside any
//! executable segment, a `PT_INTERP` that frames other bytes than `.interp`, a
//! `.dynamic` that `strip --only-keep-debug` turned into `SHT_NOBITS`. The
//! engine takes the input's properties as they are and only validates what it
//! lays down itself. Each case starts from a fixture and patches header bytes
//! (ELF64 little-endian layout).

mod fixtures;

use fixtures::{assert_runs, copy, copy_from, ours, patch, sample, zig_available};
use patchelf_rust::ir::{pf, pt, shf, sht};
use patchelf_rust::parser;
use std::path::Path;
use std::process::Command;

fn long_rpath() -> String {
    format!("/nix/store/{}-glibc/lib", "x".repeat(300))
}

/// Read a file into a leaked image, for inspection.
fn read(file: &Path) -> patchelf_rust::ir::ElfImage<'static> {
    let data: &'static [u8] = Box::leak(std::fs::read(file).unwrap().into_boxed_slice());
    parser::parse(data).unwrap()
}

fn loads<'a>(img: &'a patchelf_rust::ir::ElfImage<'_>) -> Vec<&'a patchelf_rust::ir::Phdr> {
    img.phdrs.iter().filter(|p| p.p_type == pt::LOAD).collect()
}

/// File offset of the bytes of a field in a program header: `idx` is the
/// position in the table, `field` one of "flags", "offset", "vaddr", "filesz".
fn phdr_field(img: &patchelf_rust::ir::ElfImage<'_>, idx: usize, field: &str) -> usize {
    let base = usize::try_from(img.ehdr.phoff).unwrap() + idx * img.ehdr.phentsize as usize;
    base + match field {
        "flags" => 4,
        "offset" => 8,
        "vaddr" => 16,
        "filesz" => 32,
        _ => unreachable!(),
    }
}

fn set_u32(data: &mut [u8], at: usize, v: u32) {
    data[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn set_u64(data: &mut [u8], at: usize, v: u64) {
    data[at..at + 8].copy_from_slice(&v.to_le_bytes());
}

/// Position of the first `PT_LOAD`, and of the one carrying `flags`.
fn load_index(img: &patchelf_rust::ir::ElfImage<'_>, want: u32) -> usize {
    img.phdrs
        .iter()
        .position(|p| p.p_type == pt::LOAD && p.flags & want == want)
        .unwrap()
}

/// Run our binary with `args` on `file`; return (success, stderr).
fn run(args: &[&str], file: &Path) -> (bool, String) {
    let out = Command::new(ours()).args(args).arg(file).output().unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// A writable and executable `PT_LOAD` (old toolchains, custom linker scripts)
/// is accepted: the segment keeps its flags, the new segment is not writable
/// and executable, and the binary still runs.
#[test]
fn writable_and_executable_load_is_taken_as_is() {
    if !zig_available() {
        return;
    }
    let file = copy("exe-dyn-le", "rwe");
    let mut data = std::fs::read(&file).unwrap();
    let img = parser::parse(&data).unwrap();
    let text = img
        .phdrs
        .iter()
        .position(|p| p.p_type == pt::LOAD && p.flags & pf::X != 0)
        .unwrap();
    let at = phdr_field(&img, text, "flags");
    drop(img);
    set_u32(&mut data, at, pf::R | pf::W | pf::X);
    std::fs::write(&file, &data).unwrap();

    patch(&file, &["--set-rpath", &long_rpath()]);
    let img = read(&file);
    assert_eq!(img.phdrs[text].flags, pf::R | pf::W | pf::X, "flags kept");
    let new = loads(&img).into_iter().max_by_key(|p| p.offset).unwrap();
    assert!(new.flags & pf::X == 0, "new LOAD {new:?} is executable");
    drop(img);
    assert_eq!(
        fixtures::out(ours(), "--print-rpath", &file).trim(),
        long_rpath()
    );
    assert_runs(&file);
}

/// A `PT_LOAD` whose offset and address disagree modulo the page is accepted
/// and left alone; the segment the engine adds is congruent.
#[test]
fn non_congruent_load_is_taken_as_is() {
    if !zig_available() {
        return;
    }
    let file = copy("exe-dyn-le", "incongruent");
    let mut data = std::fs::read(&file).unwrap();
    let img = parser::parse(&data).unwrap();
    let second = load_index(&img, pf::W);
    let (offset, vaddr) = (img.phdrs[second].offset, img.phdrs[second].vaddr);
    let at = phdr_field(&img, second, "offset");
    drop(img);
    set_u64(&mut data, at, offset + 4);
    std::fs::write(&file, &data).unwrap();

    let (ok, err) = run(&["--set-rpath", &long_rpath()], &file);
    assert!(ok, "refused: {err}");
    let img = read(&file);
    let kept = &img.phdrs[second];
    assert_eq!(
        (kept.offset, kept.vaddr),
        (offset + 4, vaddr),
        "segment changed"
    );
    assert_ne!(kept.offset % 0x1000, kept.vaddr % 0x1000);
    let new = loads(&img).into_iter().max_by_key(|p| p.offset).unwrap();
    assert_eq!(new.offset % 0x1000, new.vaddr % 0x1000, "new LOAD {new:?}");
    // The in-memory layout is the input's: this one is not run.
}

/// An entry point outside any executable segment (upstream's
/// contiguous-note-sections) is left as it is.
#[test]
fn entry_outside_executable_load_is_taken_as_is() {
    if !zig_available() {
        return;
    }
    let file = copy("exe-dyn-le", "entry");
    let mut data = std::fs::read(&file).unwrap();
    let img = parser::parse(&data).unwrap();
    let rodata = load_index(&img, pf::R);
    assert_eq!(img.phdrs[rodata].flags & pf::X, 0);
    let entry = img.phdrs[rodata].vaddr + 0x10;
    drop(img);
    set_u64(&mut data, 0x18, entry);
    std::fs::write(&file, &data).unwrap();

    let (ok, err) = run(&["--set-rpath", &long_rpath()], &file);
    assert!(ok, "refused: {err}");
    assert_eq!(read(&file).ehdr.entry, entry, "entry changed");
}

/// A `PT_INTERP` that frames other bytes than `.interp` (a linker script can
/// put a note there) is accepted, and once `.interp` moves the segment frames
/// the section, as the reference's output does.
#[test]
fn interp_segment_follows_the_interp_section() {
    if !zig_available() {
        return;
    }
    let file = copy("exe-notes-le", "interp-frame");
    let mut data = std::fs::read(&file).unwrap();
    let img = parser::parse(&data).unwrap();
    let note = img.find_section(".note.ABI-tag").unwrap();
    let interp = img
        .phdrs
        .iter()
        .position(|p| p.p_type == pt::INTERP)
        .unwrap();
    let (n_off, n_addr, n_size) = {
        let s = &img.shdrs[note];
        (s.offset, s.addr, s.size)
    };
    let (off_at, va_at, sz_at) = (
        phdr_field(&img, interp, "offset"),
        phdr_field(&img, interp, "vaddr"),
        phdr_field(&img, interp, "filesz"),
    );
    drop(img);
    set_u64(&mut data, off_at, n_off);
    set_u64(&mut data, va_at, n_addr);
    set_u64(&mut data, sz_at, n_size);
    std::fs::write(&file, &data).unwrap();

    let (ok, err) = run(&["--set-interpreter", "/lib/ld-linux-x86-64.so.2"], &file);
    assert!(ok, "refused: {err}");
    let img = read(&file);
    let i = img.find_section(".interp").unwrap();
    let seg = img.phdrs.iter().find(|p| p.p_type == pt::INTERP).unwrap();
    assert_eq!(
        (seg.offset, seg.vaddr, seg.filesz),
        (img.shdrs[i].offset, img.shdrs[i].addr, img.shdrs[i].size)
    );
    assert_eq!(
        patchelf_rust::ir::cstr(&img.section_data[i], 0),
        Some("/lib/ld-linux-x86-64.so.2")
    );
}

/// A `.dynamic` turned into `SHT_NOBITS` (`strip --only-keep-debug`, with the
/// segment emptied): `--print-rpath` prints an empty rpath, as the reference
/// does, and the other reads behave as on any file without dynamic entries.
#[test]
fn nobits_dynamic_prints_an_empty_rpath() {
    if !zig_available() {
        return;
    }
    let file = copy("exe-dyn-le", "nobits-dynamic");
    let mut data = std::fs::read(&file).unwrap();
    let img = parser::parse(&data).unwrap();
    let dyn_sec = img
        .shdrs
        .iter()
        .position(|s| s.sh_type == sht::DYNAMIC)
        .unwrap();
    let sh_type_at =
        usize::try_from(img.ehdr.shoff).unwrap() + dyn_sec * img.ehdr.shentsize as usize + 4;
    let dyn_seg = img
        .phdrs
        .iter()
        .position(|p| p.p_type == pt::DYNAMIC)
        .unwrap();
    let (sz_at, msz_at) = (
        phdr_field(&img, dyn_seg, "filesz"),
        phdr_field(&img, dyn_seg, "filesz") + 8,
    );
    drop(img);
    set_u32(&mut data, sh_type_at, sht::NOBITS);
    set_u64(&mut data, sz_at, 0);
    set_u64(&mut data, msz_at, 0);
    std::fs::write(&file, &data).unwrap();
    let img = read(&file);
    assert!(img.shdrs[dyn_sec].sh_type == sht::NOBITS && img.dynamic.is_empty());
    drop(img);

    let out = Command::new(ours())
        .arg("--print-rpath")
        .arg(&file)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.stdout, b"\n", "an empty rpath, as a line");
    assert!(!run(&["--print-needed"], &file).0, "names need the table");
    assert!(
        !run(&["--print-soname"], &file).0,
        "the name needs the table"
    );
    // The interpreter section is intact here (a real debug file has it as
    // SHT_NOBITS too, which the reference refuses outright).
    assert!(run(&["--print-interpreter"], &file).0);
    let (ok, err) = run(&["--print-execstack"], &file);
    assert!(ok, "{err}");
    assert!(!run(&["--set-rpath", "/x"], &file).0, "nothing to edit");
}

/// The reference rewrites the segment table of a relaid-out file so that every
/// `PT_NOTE` covers exactly one note section, moved or not.
#[test]
fn every_note_gets_its_own_segment() {
    if !zig_available() {
        return;
    }
    let notes = |img: &patchelf_rust::ir::ElfImage<'_>| -> Vec<(u64, u64)> {
        img.phdrs
            .iter()
            .filter(|p| p.p_type == pt::NOTE)
            .map(|p| (p.offset, p.filesz))
            .collect()
    };
    let sections = |img: &patchelf_rust::ir::ElfImage<'_>| -> Vec<(u64, u64)> {
        (0..img.shdrs.len())
            .filter(|&i| img.shdrs[i].sh_type == sht::NOTE && img.shdrs[i].flags & shf::ALLOC != 0)
            .map(|i| (img.shdrs[i].offset, img.shdrs[i].size))
            .collect()
    };

    // Both notes move with the first `PT_LOAD`: one segment each.
    let file = copy("exe-notes-le", "notes-moved");
    let before = read(&file);
    assert_eq!(
        notes(&before).len(),
        1,
        "fixture: one PT_NOTE over two notes"
    );
    assert_eq!(sections(&before).len(), 2);
    drop(before);
    patch(&file, &["--set-rpath", &long_rpath()]);
    let after = read(&file);
    let mut n = notes(&after);
    let mut s = sections(&after);
    n.sort_unstable();
    s.sort_unstable();
    assert_eq!(n, s, "one PT_NOTE per note section");
    assert_eq!(n.len(), 2);
    drop(after);
    assert_runs(&file);

    // The notes in the data segment stay, the one in the header segment moves:
    // the kept pair is split where it is.
    let file = copy_from(&sample("exe-late-notes-le"), "notes-mixed");
    let before = read(&file);
    assert_eq!(notes(&before).len(), 2, "fixture: a lone note and a pair");
    assert_eq!(sections(&before).len(), 3);
    drop(before);
    patch(&file, &["--set-rpath", &long_rpath()]);
    let after = read(&file);
    let mut n = notes(&after);
    let mut s = sections(&after);
    n.sort_unstable();
    s.sort_unstable();
    assert_eq!(n, s, "one PT_NOTE per note section, kept ones included");
    drop(after);
    assert_runs(&file);

    // A rewrite that leaves the table alone (nothing grew) normalizes nothing.
    let file = copy("exe-notes-le", "notes-kept");
    patch(&file, &["--set-rpath", "/x"]);
    let after = read(&file);
    assert_eq!(notes(&after).len(), 1, "no relayout, no normalization");
}

/// A relayout the engine refuses leaves the input untouched and no temporary
/// file behind. The trigger: the grown `.dynstr` is the target of a
/// relocation, so the engine cannot move it without breaking the relocation,
/// and says so before any file is created.
#[test]
fn refused_relayout_leaves_no_temp_file() {
    if !zig_available() {
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("lenient-refused");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("bin");
    fixtures::copy_to(&sample("exe-dyn-le"), &file);
    let mut data = std::fs::read(&file).unwrap();
    let img = parser::parse(&data).unwrap();
    let dynstr = img.shdrs[img.find_section(".dynstr").unwrap()].addr;
    let rela = img.find_section(".rela.dyn").unwrap();
    let r_offset_at = usize::try_from(img.shdrs[rela].offset).unwrap();
    drop(img);
    set_u64(&mut data, r_offset_at, dynstr);
    std::fs::write(&file, &data).unwrap();

    let (ok, err) = run(&["--set-rpath", &long_rpath()], &file);
    assert!(!ok, "moved a relocation target");
    assert!(err.contains(".rela.dyn"), "{err}");
    assert_eq!(std::fs::read(&file).unwrap(), data, "input was modified");
    let entries: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(
        entries,
        vec![std::ffi::OsString::from("bin")],
        "temporary file left behind"
    );
}
