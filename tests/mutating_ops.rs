//! Growing mutating ops validated against the reference patchelf, plus
//! execution checks for the cases that stay loadable.

mod fixtures;

use fixtures::{
    assert_dynstr_synced, assert_runs, copy, copy_from, guard, ours, out, patch, sample,
};
use std::path::Path;
use std::process::Command;

#[test]
fn set_interpreter_grows_and_runs() {
    let Some(reference) = guard() else { return };
    let src = sample("exe-dyn-le");
    assert_runs(&src);

    // Symlink the working loader under a longer path so the grown interpreter
    // still resolves and the binary remains runnable.
    let interp = out(&reference, "--print-interpreter", &src);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("loaderdir-with-a-long-name");
    std::fs::create_dir_all(&dir).unwrap();
    let link = dir.join("ld-linux-renamed-long.so.2");
    let _ = std::fs::remove_file(&link);
    std::os::unix::fs::symlink(interp.trim(), &link).unwrap();

    let bin = copy("exe-dyn-le", "interp");
    let want = link.to_str().unwrap();
    patch(&bin, &["--set-interpreter", want]);

    assert_eq!(out(&reference, "--print-interpreter", &bin).trim(), want);
    assert_runs(&bin);
}

/// A shorter interpreter path is rewritten in place, as the reference
/// rewrites it: `.interp` keeps its offset and ends at the new NUL, the
/// `PT_INTERP` with it, and nothing else in the file moves (no relayout for
/// a PIE or an `ET_EXEC`). What followed of the old path is zeroed, and the
/// reference reads the result back.
#[test]
fn set_interpreter_shorter_rewrites_in_place() {
    use patchelf_rust::ir::pt;
    const PATH: &[u8] = b"/x/ld.so\0";
    let Some(reference) = guard() else { return };
    for (fixture, tag) in [("exe-dyn-le", "pie"), ("exe-nopie-le", "exec")] {
        let bin = copy(fixture, &format!("interp-short-{tag}"));
        let before = std::fs::read(&bin).unwrap();
        let img = patchelf_rust::parser::parse(&before).unwrap();
        let i = img.find_section(".interp").unwrap();
        let (off, size) = (img.shdrs[i].offset, img.shdrs[i].size);
        let off_at = usize::try_from(off).unwrap();
        let size_at = usize::try_from(size).unwrap();
        let interp = patchelf_rust::ir::cstr(&img.section_data[i], 0)
            .unwrap()
            .to_owned();
        let shape = |img: &patchelf_rust::ir::ElfImage<'_>| {
            (
                img.phdrs.len(),
                img.phdrs.iter().filter(|p| p.p_type == pt::LOAD).count(),
                img.phdrs
                    .iter()
                    .find(|p| p.p_type == pt::LOAD)
                    .map(|p| p.vaddr),
                img.ehdr.phoff,
            )
        };
        let before_shape = shape(&img);
        assert!(
            size_at > PATH.len(),
            "the fixture's interpreter is longer than /x/ld.so"
        );
        // The bytes the edit may touch: the path, the two header tables
        // (the section's size, the segment's) and nothing else.
        let pht = usize::try_from(img.ehdr.phoff).unwrap()
            ..usize::try_from(img.ehdr.phoff + (img.phdrs.len() * 56) as u64).unwrap();
        let sht = usize::try_from(img.ehdr.shoff).unwrap()
            ..usize::try_from(img.ehdr.shoff + (img.shdrs.len() * 64) as u64).unwrap();
        drop(img);

        patch(&bin, &["--set-interpreter", "/x/ld.so"]);
        let after = std::fs::read(&bin).unwrap();
        assert_eq!(after.len(), before.len(), "{tag}: the file grew or shrank");
        let img = patchelf_rust::parser::parse(&after).unwrap();
        let i = img.find_section(".interp").unwrap();
        assert_eq!(
            (img.shdrs[i].offset, img.shdrs[i].size),
            (off, PATH.len() as u64),
            "{tag}"
        );
        assert_eq!(&after[off_at..off_at + PATH.len()], PATH);
        // The rest of the old path is dead, and written as zeros.
        let tail = &after[off_at + PATH.len()..off_at + size_at];
        assert!(
            tail.iter().all(|&b| b == 0),
            "{tag}: {:?} left after the path",
            String::from_utf8_lossy(tail)
        );
        let seg = img.phdrs.iter().find(|p| p.p_type == pt::INTERP).unwrap();
        assert_eq!(
            (seg.offset, seg.filesz, seg.memsz),
            (off, PATH.len() as u64, PATH.len() as u64),
            "{tag}"
        );
        assert_eq!(shape(&img), before_shape, "{tag}: something moved");
        // Everything but the path and its tail is byte for byte the input.
        for (k, (x, y)) in before.iter().zip(&after).enumerate() {
            if x != y {
                assert!(
                    (off_at..off_at + size_at).contains(&k) || pht.contains(&k) || sht.contains(&k),
                    "{tag}: byte {k:#x} changed"
                );
            }
        }
        assert_eq!(
            out(&reference, "--print-interpreter", &bin).trim(),
            "/x/ld.so"
        );
        assert_eq!(out(ours(), "--print-interpreter", &bin).trim(), "/x/ld.so");

        // One that resolves, so the result runs: a symlink shorter than the
        // original path (a temp dir that is long defeats this; then skip).
        let dir = std::env::temp_dir().join("ld.so");
        let _ = std::fs::remove_file(&dir);
        std::os::unix::fs::symlink(&interp, &dir).unwrap();
        let link = dir.to_str().unwrap();
        if link.len() < size_at {
            let bin = copy(fixture, &format!("interp-short-run-{tag}"));
            patch(&bin, &["--set-interpreter", link]);
            assert_runs(&bin);
        }
    }
}

#[test]
fn set_soname_on_shared_object() {
    let Some(reference) = guard() else { return };
    let lib = copy("so-soname-le", "soname");
    patch(
        &lib,
        &["--set-soname", "librenamed-with-a-much-longer-name.so.7"],
    );
    assert_eq!(
        out(&reference, "--print-soname", &lib).trim(),
        "librenamed-with-a-much-longer-name.so.7"
    );
}

#[test]
fn add_then_remove_needed_round_trips() {
    let Some(reference) = guard() else { return };
    let src = sample("exe-dyn-le");
    let before = out(&reference, "--print-needed", &src);

    let bin = copy("exe-dyn-le", "needed");
    patch(&bin, &["--add-needed", "libextra-placeholder.so.9"]);
    let after_add = out(&reference, "--print-needed", &bin);
    assert!(
        after_add.lines().any(|l| l == "libextra-placeholder.so.9"),
        "added lib missing: {after_add:?}"
    );

    patch(&bin, &["--remove-needed", "libextra-placeholder.so.9"]);
    assert_eq!(out(&reference, "--print-needed", &bin), before);
    // The bogus entry is gone, so the binary loads again.
    assert_runs(&bin);
}

#[test]
fn replace_needed_changes_entry() {
    let Some(reference) = guard() else { return };
    let src = sample("exe-dyn-le");
    let needed = out(&reference, "--print-needed", &src);
    let first = needed.lines().next().unwrap();

    let bin = copy("exe-dyn-le", "replace");
    patch(
        &bin,
        &["--replace-needed", first, "libreplacement-longer-name.so.3"],
    );
    let after = out(&reference, "--print-needed", &bin);
    assert!(
        after
            .lines()
            .any(|l| l == "libreplacement-longer-name.so.3")
    );
    assert!(!after.lines().any(|l| l == first));
}

/// Names in the `.gnu.version_r` records of `file`, in order.
fn verneed_files(file: &Path) -> Vec<String> {
    use patchelf_rust::ir::sht;
    let buf = std::fs::read(file).unwrap();
    let img = patchelf_rust::parser::parse(&buf).unwrap();
    let big = img.enc.endian == patchelf_rust::ir::Endian::Big;
    let u32_at = |b: &[u8], o: usize| {
        let a = b[o..o + 4].try_into().unwrap();
        if big {
            u32::from_be_bytes(a)
        } else {
            u32::from_le_bytes(a)
        }
    };
    let dynstr = img.dynstr().unwrap();
    let Some(v) = img.shdrs.iter().position(|s| s.sh_type == sht::GNU_VERNEED) else {
        return Vec::new();
    };
    let data = &img.section_data[v];
    let mut names = Vec::new();
    let mut off = 0;
    while let Some(rec) = data.get(off..off + 16) {
        names.push(
            patchelf_rust::ir::cstr(dynstr, u64::from(u32_at(rec, 4)))
                .unwrap()
                .to_owned(),
        );
        let next = u32_at(rec, 12) as usize;
        if next < 16 {
            break;
        }
        off += next;
    }
    names
}

/// Run `file` with `dir` on `LD_LIBRARY_PATH`, skipping when its loader is
/// absent (the `x86_64` fixtures do not run on other hosts).
fn assert_runs_with_libdir(file: &Path, dir: &Path) {
    let buf = std::fs::read(file).unwrap();
    let img = patchelf_rust::parser::parse(&buf).unwrap();
    if let Some(seg) = img
        .phdrs
        .iter()
        .find(|p| p.p_type == patchelf_rust::ir::pt::INTERP)
    {
        let interp = String::from_utf8_lossy(
            &buf[usize::try_from(seg.offset).unwrap()
                ..usize::try_from(seg.offset + seg.filesz).unwrap()],
        )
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
    let status = Command::new(file)
        .env("LD_LIBRARY_PATH", dir)
        .status()
        .unwrap();
    assert!(
        status.success(),
        "{} failed to run: {status:?}",
        file.display()
    );
}

/// A replacement the old name ends with ("libver.so.1" -> "ver.so.1", the
/// basename case upstream's replace-needed checks) is already in the string
/// table: the references point into the old string and nothing is written, so
/// the file does not grow. The reference's `DT_NEEDED` does the same (its
/// `vn_file` appends a copy; both read as the new name).
#[test]
fn replace_needed_with_a_suffix_reuses_the_string() {
    let Some(reference) = guard() else { return };
    let src = sample("exe-ver-le");
    let before = std::fs::read(&src).unwrap();
    let img = patchelf_rust::parser::parse(&before).unwrap();
    let old = img.dynstr().unwrap().to_vec();
    let old_off = img
        .dynamic
        .iter()
        .find(|d| d.tag == patchelf_rust::ir::dt::NEEDED)
        .unwrap()
        .val;
    assert_eq!(patchelf_rust::ir::cstr(&old, old_off), Some("libver.so.1"));
    drop(img);

    let bin = copy("exe-ver-le", "replace-suffix");
    patch(&bin, &["--replace-needed", "libver.so.1", "ver.so.1"]);
    let after = std::fs::read(&bin).unwrap();
    assert_eq!(after.len(), before.len(), "file grew");
    let img = patchelf_rust::parser::parse(&after).unwrap();
    assert_eq!(img.dynstr().unwrap(), old, ".dynstr changed");
    let needed: Vec<u64> = img
        .dynamic
        .iter()
        .filter(|d| d.tag == patchelf_rust::ir::dt::NEEDED)
        .map(|d| d.val)
        .collect();
    assert_eq!(needed[0], old_off + 3, "not pointed into the old string");
    assert_eq!(
        verneed_files(&bin),
        vec!["ver.so.1".to_string(), "libc.so.6".to_string()]
    );
    assert_eq!(
        out(&reference, "--print-needed", &bin).lines().next(),
        Some("ver.so.1")
    );

    // The whole name is a suffix of itself: nothing changes at all.
    let again = copy("exe-ver-le", "replace-same");
    patch(&again, &["--replace-needed", "libver.so.1", "libver.so.1"]);
    assert_eq!(std::fs::read(&again).unwrap(), before);

    // A prefix is not a suffix: appended.
    let bin = copy("exe-ver-le", "replace-prefix");
    patch(&bin, &["--replace-needed", "libver.so.1", "libver.so"]);
    assert!(std::fs::metadata(&bin).unwrap().len() > before.len() as u64);
}

/// `--replace-needed` repoints the `.gnu.version_r` records naming the old
/// library too: the loader matches them against the objects it loaded, and
/// glibc aborts on a record naming a library that is not there.
#[test]
fn replace_needed_keeps_version_needs_consistent() {
    let Some(reference) = guard() else { return };
    let src = sample("exe-ver-le");
    assert_eq!(
        verneed_files(&src),
        vec!["libver.so.1".to_string(), "libc.so.6".to_string()]
    );

    let tmp = Path::new(env!("CARGO_TARGET_TMPDIR")).join("replace-ver");
    std::fs::create_dir_all(&tmp).unwrap();
    std::fs::copy(sample("so-ver-le"), tmp.join("libver-renamed.so.1")).unwrap();
    let bin = copy("exe-ver-le", "replace-ver");
    patch(
        &bin,
        &["--replace-needed", "libver.so.1", "libver-renamed.so.1"],
    );

    assert_eq!(
        verneed_files(&bin),
        vec!["libver-renamed.so.1".to_string(), "libc.so.6".to_string()]
    );
    let needed = out(&reference, "--print-needed", &bin);
    assert!(needed.lines().any(|l| l == "libver-renamed.so.1"));
    assert_runs_with_libdir(&bin, &tmp);

    // The reference makes the same edit; both outputs name the new library
    // everywhere the old one was named.
    let theirs = copy("exe-ver-le", "replace-ver-ref");
    assert!(
        Command::new(&reference)
            .args(["--replace-needed", "libver.so.1", "libver-renamed.so.1"])
            .arg(&theirs)
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(verneed_files(&theirs), verneed_files(&bin));
}

#[test]
fn remove_rpath_clears_runpath_keeps_needed() {
    let Some(reference) = guard() else { return };
    let src = sample("exe-dyn-le");
    assert_eq!(
        out(&reference, "--print-rpath", &src).trim(),
        "/opt/custom/lib"
    );
    let needed = out(&reference, "--print-needed", &src);

    let bin = copy("exe-dyn-le", "norpath");
    patch(&bin, &["--remove-rpath"]);
    assert_eq!(out(&reference, "--print-rpath", &bin).trim(), "");
    assert_eq!(out(&reference, "--print-needed", &bin), needed);
}

#[test]
fn set_rpath_grows_and_stays_loadable() {
    let Some(reference) = guard() else { return };
    let src = sample("exe-dyn-le");
    assert_runs(&src);
    let needed = out(&reference, "--print-needed", &src);
    let interp = out(&reference, "--print-interpreter", &src);

    let bin = copy("exe-dyn-le", "rpath");
    let long = "/a/very/long/custom/runpath/that/will/not/fit/in/place/lib";
    patch(&bin, &["--set-rpath", long]);

    assert_eq!(out(&reference, "--print-rpath", &bin).trim(), long);
    assert_eq!(out(&reference, "--print-needed", &bin), needed);
    assert_eq!(out(&reference, "--print-interpreter", &bin), interp);
    assert_dynstr_synced(&bin);
    assert_runs(&bin);
}

#[test]
fn set_rpath_on_non_pie_executable() {
    let Some(reference) = guard() else { return };
    let src = sample("exe-nopie-le");
    assert_runs(&src);

    let bin = copy("exe-nopie-le", "rpath");
    let long = "/a/much/longer/rpath/than/before/for/the/exec/path/lib";
    patch(&bin, &["--set-rpath", long]);

    assert_eq!(out(&reference, "--print-rpath", &bin).trim(), long);
    assert_dynstr_synced(&bin);
    assert_runs(&bin);
}

#[test]
fn add_rpath_appends_to_existing() {
    let Some(reference) = guard() else { return };
    let src = sample("exe-dyn-le");
    let before = out(&reference, "--print-rpath", &src);
    let before = before.trim();

    let bin = copy("exe-dyn-le", "addrpath");
    patch(&bin, &["--add-rpath", "/new/dir/here"]);
    assert_eq!(
        out(&reference, "--print-rpath", &bin).trim(),
        format!("{before}:/new/dir/here")
    );
    assert_runs(&bin);
}

#[test]
fn force_rpath_uses_dt_rpath_tag() {
    let Some(reference) = guard() else { return };
    let bin = copy("exe-dyn-le", "forcerpath");
    patch(
        &bin,
        &["--force-rpath", "--set-rpath", "/forced/path/longlonglong"],
    );

    assert_eq!(
        out(&reference, "--print-rpath", &bin).trim(),
        "/forced/path/longlonglong"
    );
    let img_buf = std::fs::read(&bin).unwrap();
    let img = patchelf_rust::parser::parse(&img_buf).unwrap();
    assert!(
        img.dynamic
            .iter()
            .any(|d| d.tag == patchelf_rust::ir::dt::RPATH),
        "expected DT_RPATH after --force-rpath"
    );
    assert!(
        !img.dynamic
            .iter()
            .any(|d| d.tag == patchelf_rust::ir::dt::RUNPATH),
        "DT_RUNPATH should have been converted"
    );
    assert_runs(&bin);
}

#[test]
fn set_os_abi_changes_ident() {
    let Some(reference) = guard() else { return };
    let bin = copy("exe-dyn-le", "osabi");
    patch(&bin, &["--set-os-abi", "freebsd"]);
    assert_eq!(out(&reference, "--print-os-abi", &bin).trim(), "FreeBSD");
}

#[test]
fn execstack_set_then_clear() {
    let Some(reference) = guard() else { return };
    let bin = copy("exe-dyn-le", "execstack");

    patch(&bin, &["--set-execstack"]);
    assert_eq!(
        out(&reference, "--print-execstack", &bin).trim(),
        "execstack: X"
    );
    assert_runs(&bin);

    patch(&bin, &["--clear-execstack"]);
    assert_eq!(
        out(&reference, "--print-execstack", &bin).trim(),
        "execstack: -"
    );
    assert_runs(&bin);
}

#[test]
fn no_default_lib_sets_flag() {
    if !fixtures::zig_available() {
        eprintln!("skipping: zig not on PATH");
        return;
    }
    let bin = copy("exe-dyn-le", "nodeflib");
    patch(&bin, &["--no-default-lib"]);
    let img_buf = std::fs::read(&bin).unwrap();
    let img = patchelf_rust::parser::parse(&img_buf).unwrap();
    let flags1 = img
        .dynamic
        .iter()
        .find(|d| d.tag == patchelf_rust::ir::dt::FLAGS_1)
        .expect("DT_FLAGS_1 present");
    assert_ne!(flags1.val & patchelf_rust::ir::df1::NODEFLIB, 0);
}

#[test]
fn add_debug_tag_inserts_exactly_one() {
    use patchelf_rust::ir::dt;
    if !fixtures::zig_available() {
        eprintln!("skipping: zig not on PATH");
        return;
    }
    // The fixture already has a DT_DEBUG; strip it, then applying the op twice
    // must leave exactly one.
    let orig = std::fs::read(sample("exe-dyn-le")).unwrap();
    let mut img = patchelf_rust::parser::parse(&orig).unwrap();
    img.dynamic.retain(|d| d.tag != dt::DEBUG);

    let mut report = patchelf_rust::ops::Report { lines: vec![] };
    for _ in 0..2 {
        patchelf_rust::ops::apply(
            &mut img,
            &patchelf_rust::cli::Operation::AddDebugTag,
            &patchelf_rust::ops::Modifiers::default(),
            &mut report,
        )
        .unwrap();
    }
    assert_eq!(img.dynamic.iter().filter(|d| d.tag == dt::DEBUG).count(), 1);
}

#[test]
fn shrink_rpath_drops_useless_dirs() {
    let Some(reference) = guard() else { return };
    let src = sample("exe-dyn-le");
    let first_needed = out(&reference, "--print-needed", &src)
        .lines()
        .next()
        .unwrap()
        .to_owned();

    // A directory that holds one of the needed libs (any matching-machine ELF
    // works) is kept; an empty directory is dropped.
    let tmp = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let good = tmp.join("rpath-good");
    let bad = tmp.join("rpath-bad");
    std::fs::create_dir_all(&good).unwrap();
    std::fs::create_dir_all(&bad).unwrap();
    std::fs::copy(&src, good.join(&first_needed)).unwrap();

    let bin = copy("exe-dyn-le", "shrink");
    let rpath = format!("{}:{}", good.display(), bad.display());
    patch(&bin, &["--set-rpath", &rpath]);
    patch(&bin, &["--shrink-rpath"]);

    assert_eq!(
        out(&reference, "--print-rpath", &bin).trim(),
        good.to_str().unwrap()
    );
    // Not executed: the placeholder libc in the kept dir would shadow the real
    // one at load time. Shrink correctness is checked via the readback above.
}

#[test]
fn clear_symbol_version_matches_reference() {
    let Some(reference) = guard() else { return };
    let bin_ours = copy("exe-dyn-le", "clearver-ours");
    let bin_ref = copy("exe-dyn-le", "clearver-ref");

    patch(&bin_ours, &["--clear-symbol-version", "abort"]);
    let r = Command::new(&reference)
        .args(["--clear-symbol-version", "abort"])
        .arg(&bin_ref)
        .status()
        .unwrap();
    assert!(r.success());

    // The .gnu.version arrays must match byte-for-byte.
    let a_buf = std::fs::read(&bin_ours).unwrap();
    let a = patchelf_rust::parser::parse(&a_buf).unwrap();
    let b_buf = std::fs::read(&bin_ref).unwrap();
    let b = patchelf_rust::parser::parse(&b_buf).unwrap();
    let ai = a.find_section(".gnu.version").unwrap();
    let bi = b.find_section(".gnu.version").unwrap();
    assert_eq!(a.section_data[ai], b.section_data[bi]);
    assert_runs(&bin_ours);
}

#[test]
fn print_needed_works_without_section_headers() {
    if !fixtures::zig_available() {
        return;
    }
    // Strip the section header table (zero e_shoff/e_shnum/e_shstrndx) from an
    // ELF64 LE shared object; the dynamic info must still be read from segments.
    let mut data = std::fs::read(sample("so-aarch64-le")).unwrap();
    data[0x28..0x30].fill(0); // e_shoff
    data[0x3c..0x3e].fill(0); // e_shnum
    data[0x3e..0x40].fill(0); // e_shstrndx
    let bin = Path::new(env!("CARGO_TARGET_TMPDIR")).join("no-shdr.so");
    std::fs::write(&bin, &data).unwrap();

    let img_buf = std::fs::read(&bin).unwrap();
    let img = patchelf_rust::parser::parse(&img_buf).unwrap();
    assert!(img.shdrs.is_empty(), "section headers should be gone");

    let out = Command::new(env!("CARGO_BIN_EXE_patchelf-rust"))
        .args(["--print-needed"])
        .arg(&bin)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let needed = String::from_utf8(out.stdout).unwrap();
    assert!(
        needed.lines().any(|n| n.starts_with("libc")),
        "got {needed:?}"
    );
}

#[test]
fn print_interpreter_works_without_section_headers() {
    if !fixtures::zig_available() {
        return;
    }
    // Strip the section header table from a dynamic executable; the
    // interpreter must still be read from PT_INTERP. Reference patchelf
    // refuses such a file outright.
    let mut data = std::fs::read(sample("exe-dyn-le")).unwrap();
    data[0x28..0x30].fill(0); // e_shoff
    data[0x3c..0x3e].fill(0); // e_shnum
    data[0x3e..0x40].fill(0); // e_shstrndx
    let bin = Path::new(env!("CARGO_TARGET_TMPDIR")).join("no-shdr-exe");
    std::fs::write(&bin, &data).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_patchelf-rust"))
        .args(["--print-interpreter"])
        .arg(&bin)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8(out.stdout).unwrap().contains("ld-linux"),
        "expected an ld.so path"
    );
}

/// Shared objects are often linked without a `PT_PHDR` segment. The loader then
/// finds the program header table via `e_phoff`, so a relayout must still work:
/// it just has no `PT_PHDR` entry to re-point.
#[test]
fn relayout_without_pt_phdr() {
    use patchelf_rust::ir::pt;
    if !fixtures::zig_available() {
        return;
    }
    let data = std::fs::read(sample("exe-dyn-le")).unwrap();
    let mut img = patchelf_rust::parser::parse(&data).unwrap();
    img.phdrs.retain(|p| p.p_type != pt::PHDR);

    let rpath = "/a/deliberately/long/rpath/that/forces/a/full/relayout";
    let mods = patchelf_rust::ops::Modifiers::default();
    let mut report = patchelf_rust::ops::Report::default();
    patchelf_rust::ops::apply(
        &mut img,
        &patchelf_rust::cli::Operation::SetRpath(rpath.into()),
        &mods,
        &mut report,
    )
    .unwrap();
    let mut out = Vec::new();
    patchelf_rust::layout::finalize(&mut img, &data, None, false, false, &mut out).unwrap();

    let re = patchelf_rust::parser::parse(&out).unwrap();
    assert!(re.phdrs.iter().all(|p| p.p_type != pt::PHDR));
    assert!(re.phdrs.iter().any(|p| p.p_type == pt::LOAD));
    assert_eq!(patchelf_rust::rpath::read(&re).unwrap(), rpath);
}

#[test]
fn repeated_patching_reuses_the_appended_region() {
    let Some(_reference) = guard() else { return };
    let bin = copy("exe-dyn-le", "coalesce");

    let load_count = |p: &Path| {
        let img_buf = std::fs::read(p).unwrap();
        let img = patchelf_rust::parser::parse(&img_buf).unwrap();
        img.phdrs
            .iter()
            .filter(|h| h.p_type == patchelf_rust::ir::pt::LOAD)
            .count()
    };

    patch(
        &bin,
        &["--set-rpath", "/opt/first/aaaaaaaaaaaaaaaaaaaaaaaa/bbbb"],
    );
    let after_first = load_count(&bin);
    for n in 0..4 {
        patch(
            &bin,
            &[
                "--set-rpath",
                &format!("/opt/run{n}/cccccccccccccccccccc/dddd"),
            ],
        );
        assert_eq!(
            load_count(&bin),
            after_first,
            "added a PT_LOAD on re-patch {n}"
        );
    }
    assert_runs(&bin);
}

/// The loader's GNU hash lookup, walked by hand: bucket by `hash % nbuckets`,
/// then the chain while the low bit of each word (the end-of-chain mark)
/// is clear, comparing the full hash and finally the name.
fn gnu_lookup(dynsym: &[u8], dynstr: &[u8], gnu_hash: &[u8], name: &str) -> Option<usize> {
    let u32_at = |o: usize| u32::from_le_bytes(gnu_hash[o..o + 4].try_into().unwrap());
    let (nbuckets, symndx, maskwords) =
        (u32_at(0) as usize, u32_at(4) as usize, u32_at(8) as usize);
    let buckets_off = 16 + maskwords * 8;
    let chain_off = buckets_off + nbuckets * 4;
    let mut h = 5381u32;
    for c in name.bytes() {
        h = h.wrapping_mul(33).wrapping_add(u32::from(c));
    }
    let mut i = u32_at(buckets_off + (h as usize % nbuckets) * 4) as usize;
    if i < symndx {
        return None;
    }
    loop {
        let word = u32_at(chain_off + (i - symndx) * 4);
        if word | 1 == h | 1 {
            let st_name = u32::from_le_bytes(dynsym[i * 24..i * 24 + 4].try_into().unwrap());
            if patchelf_rust::ir::cstr(dynstr, u64::from(st_name)) == Some(name) {
                return Some(i);
            }
        }
        if word & 1 != 0 {
            return None;
        }
        i += 1;
    }
}

/// The `SysV` hash lookup for comparison.
fn sysv_lookup(dynsym: &[u8], dynstr: &[u8], hash: &[u8], name: &str) -> Option<usize> {
    let u32_at = |o: usize| u32::from_le_bytes(hash[o..o + 4].try_into().unwrap());
    let nbucket = u32_at(0) as usize;
    let nchain = u32_at(4) as usize;
    let first = dynsym.len() / 24 - nchain;
    let mut h = 0u32;
    for c in name.bytes() {
        h = (h << 4).wrapping_add(u32::from(c));
        let g = h & 0xf000_0000;
        if g != 0 {
            h ^= g >> 24;
        }
        h &= !g;
    }
    let mut i = u32_at(8 + (h as usize % nbucket) * 4) as usize;
    while i != 0 {
        let st_name = u32::from_le_bytes(dynsym[i * 24..i * 24 + 4].try_into().unwrap());
        if patchelf_rust::ir::cstr(dynstr, u64::from(st_name)) == Some(name) {
            return Some(i);
        }
        i = u32_at(8 + nbucket * 4 + (i - first) * 4) as usize;
    }
    None
}

/// Panic naming the first position where `a` and `b` differ.
fn first_difference<T: PartialEq + std::fmt::Debug>(a: &[T], b: &[T], what: &str) {
    assert_eq!(a.len(), b.len(), "{what}: record counts differ");
    if let Some(i) = (0..a.len()).find(|&i| a[i] != b[i]) {
        panic!(
            "{what}: record {i} differs\n  ours: {:?}\n  ref:  {:?}",
            a[i], b[i]
        );
    }
}

/// Name and record of every dynamic symbol of `img`, with `st_shndx` replaced
/// by the name of the section it points to ("UNDEF" for `SHN_UNDEF`), so two
/// outputs that number their sections differently still compare equal.
fn dynsym_records(img: &patchelf_rust::ir::ElfImage<'_>) -> Vec<(String, Vec<u8>, String)> {
    let i = img.find_section(".dynsym").unwrap();
    let dynstr = img.dynstr().unwrap();
    img.section_data[i]
        .as_chunks::<24>()
        .0
        .iter()
        .map(|rec| {
            let st_name = u32::from_le_bytes(rec[0..4].try_into().unwrap());
            let shndx = u16::from_le_bytes(rec[6..8].try_into().unwrap()) as usize;
            let mut masked = rec.to_vec();
            masked[6..8].fill(0);
            let section = match shndx {
                0 => "UNDEF".to_string(),
                n => img.section_name(n).unwrap_or("?").to_string(),
            };
            (
                patchelf_rust::ir::cstr(dynstr, u64::from(st_name))
                    .unwrap()
                    .to_owned(),
                masked,
                section,
            )
        })
        .collect()
}

/// Renaming must rebuild the GNU and `SysV` hash tables, the version array and
/// the relocation indices over a symbol table grouped by bucket, byte for byte
/// as the reference does. The one tolerated difference is `st_shndx`: the
/// reference moves the sections it relocates to the end of the section header
/// table, renumbering every section after them, while we keep the input's
/// order; symbols must still name the same sections.
#[test]
fn rename_dynamic_symbols_matches_reference() {
    let Some(reference) = guard() else { return };
    let src = sample("exe-dyn-le");

    // First dynamic symbol with a plain name, found via our own parser.
    let img_buf = std::fs::read(&src).unwrap();
    let img = patchelf_rust::parser::parse(&img_buf).unwrap();
    let dynsym = img.find_section(".dynsym").unwrap();
    let dynstr = img.find_section(".dynstr").unwrap();
    let name = (0..img.section_data[dynsym].len() / 24)
        .filter_map(|i| {
            let b = &img.section_data[dynsym][i * 24..];
            let st_name = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            patchelf_rust::ir::cstr(&img.section_data[dynstr], u64::from(st_name))
        })
        .find(|n| n.bytes().next().is_some_and(|c| c.is_ascii_alphabetic()))
        .unwrap()
        .to_owned();

    let map = Path::new(env!("CARGO_TARGET_TMPDIR")).join("rename.map");
    std::fs::write(&map, format!("{name} {name}_renamed\n")).unwrap();

    let ours = copy("exe-dyn-le", "rename-ours");
    let theirs = copy("exe-dyn-le", "rename-ref");
    patch(&ours, &["--rename-dynamic-symbols", map.to_str().unwrap()]);
    assert!(
        Command::new(&reference)
            .args(["--rename-dynamic-symbols", map.to_str().unwrap()])
            .arg(&theirs)
            .status()
            .unwrap()
            .success()
    );

    let a_buf = std::fs::read(&ours).unwrap();
    let a = patchelf_rust::parser::parse(&a_buf).unwrap();
    let b_buf = std::fs::read(&theirs).unwrap();
    let b = patchelf_rust::parser::parse(&b_buf).unwrap();
    for sec in [".gnu.hash", ".hash", ".gnu.version", ".dynstr"] {
        let (i, j) = (a.find_section(sec).unwrap(), b.find_section(sec).unwrap());
        assert_eq!(
            a.section_data[i], b.section_data[j],
            "{sec} differs from reference"
        );
    }
    assert_eq!(
        dynsym_records(&a),
        dynsym_records(&b),
        ".dynsym differs from reference"
    );

    // Both hash tables must find every hashed symbol under its new name, and
    // the old name, by name and by position alike.
    let names: Vec<String> = dynsym_records(&a).into_iter().map(|(n, _, _)| n).collect();
    let (ds, st, gh, sh) = (
        &a.section_data[a.find_section(".dynsym").unwrap()],
        a.dynstr().unwrap(),
        &a.section_data[a.find_section(".gnu.hash").unwrap()],
        &a.section_data[a.find_section(".hash").unwrap()],
    );
    let symndx = u32::from_le_bytes(gh[4..8].try_into().unwrap()) as usize;
    let nchain = u32::from_le_bytes(sh[4..8].try_into().unwrap()) as usize;
    assert!(names.iter().any(|n| n == &format!("{name}_renamed")));
    assert!(!names.iter().any(|n| n == &name));
    for (i, n) in names.iter().enumerate() {
        if n.is_empty() {
            continue;
        }
        if i >= symndx {
            assert_eq!(gnu_lookup(ds, st, gh, n), Some(i), "GNU lookup of {n}");
        }
        if i >= names.len() - nchain {
            assert_eq!(sysv_lookup(ds, st, sh, n), Some(i), "SysV lookup of {n}");
        }
        assert_eq!(gnu_lookup(ds, st, gh, &format!("{n}_no_such_symbol")), None);
    }
}

/// GNU ld emits a `.gnu.hash` with a `symndx` but no chain array for an
/// executable that exports nothing (upstream's many-syms-main). Renaming its
/// symbols rewrites the names and leaves the empty table, the symbol order and
/// the version array alone, as the reference does; it used to panic writing
/// the first chain word.
#[test]
fn rename_symbols_on_an_empty_gnu_hash_keeps_it_empty() {
    let Some(reference) = guard() else { return };
    // Give exe-dyn-le the degenerate table: one bucket, one bloom word, no chain.
    let mut data = std::fs::read(sample("exe-dyn-le")).unwrap();
    let img = patchelf_rust::parser::parse(&data).unwrap();
    let gh = img.find_section(".gnu.hash").unwrap();
    let shoff = usize::try_from(img.ehdr.shoff).unwrap();
    let shentsize = img.ehdr.shentsize as usize;
    let sh_size_off = shoff + gh * shentsize + 32;
    let sh_offset = usize::try_from(img.shdrs[gh].offset).unwrap();
    data[sh_size_off..sh_size_off + 8].copy_from_slice(&28u64.to_le_bytes());
    data[sh_offset..sh_offset + 28].fill(0);
    data[sh_offset..sh_offset + 4].copy_from_slice(&1u32.to_le_bytes()); // nbuckets
    data[sh_offset + 4..sh_offset + 8].copy_from_slice(&1u32.to_le_bytes()); // symndx
    data[sh_offset + 8..sh_offset + 12].copy_from_slice(&1u32.to_le_bytes()); // maskwords
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("empty-gnu-hash");
    std::fs::create_dir_all(&dir).unwrap();
    let src = dir.join("empty");
    std::fs::write(&src, &data).unwrap();
    let img = patchelf_rust::parser::parse(&data).unwrap();
    assert_eq!(img.section_data[gh].len(), 28);

    let names: Vec<String> = dynsym_records(&img)
        .into_iter()
        .map(|(n, _, _)| n)
        .filter(|n| !n.is_empty())
        .collect();
    let map = dir.join("map");
    let mut text = String::new();
    for n in &names {
        std::fmt::Write::write_fmt(&mut text, format_args!("{n} {n}_x\n")).unwrap();
    }
    std::fs::write(&map, text).unwrap();

    let ours = copy_from(&src, "empty-ours");
    let theirs = copy_from(&src, "empty-ref");
    patch(&ours, &["--rename-dynamic-symbols", map.to_str().unwrap()]);
    assert!(
        Command::new(&reference)
            .args(["--rename-dynamic-symbols", map.to_str().unwrap()])
            .arg(&theirs)
            .status()
            .unwrap()
            .success()
    );

    let a_buf = std::fs::read(&ours).unwrap();
    let a = patchelf_rust::parser::parse(&a_buf).unwrap();
    let b_buf = std::fs::read(&theirs).unwrap();
    let b = patchelf_rust::parser::parse(&b_buf).unwrap();
    let gh_a = a.find_section(".gnu.hash").unwrap();
    assert_eq!(
        &a.section_data[gh_a][..16],
        &data[sh_offset..sh_offset + 16]
    );
    assert_eq!(a.section_data[gh_a].len(), 28);
    let renamed: Vec<String> = names.iter().map(|n| format!("{n}_x")).collect();
    assert_eq!(
        dynsym_records(&a)
            .into_iter()
            .map(|(n, _, _)| n)
            .filter(|n| !n.is_empty())
            .collect::<Vec<_>>(),
        renamed,
        "names change, order does not"
    );
    let va = a.find_section(".gnu.version").unwrap();
    let vb = b.find_section(".gnu.version").unwrap();
    assert_eq!(a.section_data[va], b.section_data[vb]);
    first_difference(&dynsym_records(&a), &dynsym_records(&b), ".dynsym");
}

#[test]
fn build_resolution_cache_matches_reference() {
    let Some(reference) = guard() else { return };
    let src = sample("exe-dyn-le");
    let needed = out(&reference, "--print-needed", &src);

    // A run-path directory holding (placeholder) files for each needed lib.
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("ldcache-dir");
    std::fs::create_dir_all(&dir).unwrap();
    for lib in needed.lines() {
        std::fs::copy(&src, dir.join(lib)).unwrap();
    }

    let mk = |tag: &str| {
        let bin = copy("exe-dyn-le", tag);
        patch(&bin, &["--set-rpath", dir.to_str().unwrap()]);
        bin
    };
    let ours = mk("ldcache-ours");
    let theirs = mk("ldcache-ref");
    patch(&ours, &["--build-resolution-cache"]);
    assert!(
        Command::new(&reference)
            .arg("--build-resolution-cache")
            .arg(&theirs)
            .status()
            .unwrap()
            .success()
    );

    let a_buf = std::fs::read(&ours).unwrap();
    let a = patchelf_rust::parser::parse(&a_buf).unwrap();
    let b_buf = std::fs::read(&theirs).unwrap();
    let b = patchelf_rust::parser::parse(&b_buf).unwrap();
    let ai = a.find_section(".note.nixos.ldcache").expect("note written");
    let bi = b.find_section(".note.nixos.ldcache").unwrap();
    assert_eq!(
        a.section_data[ai], b.section_data[bi],
        "ld-cache note differs"
    );

    // The note must be covered by a PT_NOTE segment.
    assert!(
        a.phdrs
            .iter()
            .any(|p| p.p_type == patchelf_rust::ir::pt::NOTE && p.vaddr == a.shdrs[ai].addr)
    );
}

#[test]
fn no_clobber_appends_a_fresh_region() {
    let Some(_reference) = guard() else { return };
    let bin = copy("exe-dyn-le", "noclobber");
    let loads = |p: &Path| {
        patchelf_rust::parser::parse(&std::fs::read(p).unwrap())
            .unwrap()
            .phdrs
            .iter()
            .filter(|h| h.p_type == patchelf_rust::ir::pt::LOAD)
            .count()
    };

    patch(
        &bin,
        &["--set-rpath", "/opt/first/aaaaaaaaaaaaaaaaaaaaaaaaaaaa"],
    );
    let before = loads(&bin);
    // With clobbering disabled the prior region is not reused, so a new
    // PT_LOAD is added rather than reclaimed.
    patch(
        &bin,
        &[
            "--no-clobber-old-sections",
            "--set-rpath",
            "/opt/second/bbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        ],
    );
    assert!(loads(&bin) > before, "expected a fresh PT_LOAD");
    assert_runs(&bin);
}

#[test]
fn adds_gnu_stack_segment_when_absent() {
    use patchelf_rust::ir::{pf, pt};
    if !fixtures::zig_available() {
        return;
    }
    let orig = std::fs::read(sample("exe-dyn-le")).unwrap();
    let mut img = patchelf_rust::parser::parse(&orig).unwrap();
    // Drop every slot the op could otherwise reuse, forcing a fresh phdr.
    img.phdrs
        .retain(|p| p.p_type != pt::GNU_STACK && p.p_type != pt::NULL);
    let before = img.phdrs.len();

    let mut report = patchelf_rust::ops::Report { lines: vec![] };
    patchelf_rust::ops::apply(
        &mut img,
        &patchelf_rust::cli::Operation::SetExecstack,
        &patchelf_rust::ops::Modifiers::default(),
        &mut report,
    )
    .unwrap();
    assert_eq!(img.phdrs.len(), before + 1, "a new phdr should be appended");

    let mut bytes = Vec::new();
    patchelf_rust::layout::finalize(&mut img, &orig, None, false, false, &mut bytes).unwrap();
    let out = patchelf_rust::parser::parse(&bytes).unwrap();
    let gs = out
        .phdrs
        .iter()
        .find(|p| p.p_type == pt::GNU_STACK)
        .expect("PT_GNU_STACK present");
    // A fresh executable stack is exactly R|W|X.
    assert_eq!(gs.flags, pf::R | pf::W | pf::X, "stack flags");
    // The segment carries no file content and needs no address.
    assert_eq!((gs.offset, gs.vaddr, gs.filesz, gs.memsz), (0, 0, 0, 0));
}

fn ldcache_note(p: &Path) -> Vec<u8> {
    let img_buf = std::fs::read(p).unwrap();
    let img = patchelf_rust::parser::parse(&img_buf).unwrap();
    let i = img
        .find_section(".note.nixos.ldcache")
        .expect("ld-cache note written");
    img.section_data[i].to_vec()
}

/// $ORIGIN (and other token/hwcaps dirs) cannot be resolved at patch time, so
/// the directory is recorded as a `?` hint rather than a `=` absolute path.
#[test]
fn build_resolution_cache_records_unresolvable_hint() {
    let Some(reference) = guard() else { return };
    let mk = |tag: &str| {
        let bin = copy("exe-dyn-le", tag);
        patch(&bin, &["--set-rpath", "$ORIGIN/../lib"]);
        bin
    };
    let ours = mk("ldcache-hint-ours");
    let theirs = mk("ldcache-hint-ref");
    patch(&ours, &["--build-resolution-cache"]);
    assert!(
        Command::new(&reference)
            .arg("--build-resolution-cache")
            .arg(&theirs)
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(ldcache_note(&ours), ldcache_note(&theirs));
}

/// A lib found under several run-path directories yields one note entry whose
/// resolved paths are joined with ':'.
#[test]
fn build_resolution_cache_joins_multiple_dirs() {
    let Some(reference) = guard() else { return };
    let src = sample("exe-dyn-le");
    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("ldcache-multi");
    let (d1, d2) = (base.join("a"), base.join("b"));
    std::fs::create_dir_all(&d1).unwrap();
    std::fs::create_dir_all(&d2).unwrap();
    for lib in out(&reference, "--print-needed", &src).lines() {
        std::fs::copy(&src, d1.join(lib)).unwrap();
        std::fs::copy(&src, d2.join(lib)).unwrap();
    }
    let rpath = format!("{}:{}", d1.display(), d2.display());
    let mk = |tag: &str| {
        let bin = copy("exe-dyn-le", tag);
        patch(&bin, &["--set-rpath", &rpath]);
        bin
    };
    let ours = mk("ldcache-multi-ours");
    let theirs = mk("ldcache-multi-ref");
    patch(&ours, &["--build-resolution-cache"]);
    assert!(
        Command::new(&reference)
            .arg("--build-resolution-cache")
            .arg(&theirs)
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(ldcache_note(&ours), ldcache_note(&theirs));
}

#[test]
fn build_resolution_cache_refreshes_in_place() {
    use patchelf_rust::ir::pt;
    let Some(reference) = guard() else { return };
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("ldcache-refresh-dir");
    std::fs::create_dir_all(&dir).unwrap();
    let src = sample("exe-dyn-le");
    for lib in out(&reference, "--print-needed", &src).lines() {
        std::fs::copy(&src, dir.join(lib)).unwrap();
    }

    let bin = copy("exe-dyn-le", "ldcache-refresh");
    patch(&bin, &["--set-rpath", dir.to_str().unwrap()]);
    patch(&bin, &["--build-resolution-cache"]);
    // An intervening relayout moves the note; a second build must refresh it,
    // not append a duplicate, and keep its PT_NOTE anchored.
    patch(&bin, &["--add-needed", "libfoo.so.1"]);
    patch(&bin, &["--build-resolution-cache"]);

    let img_buf = std::fs::read(&bin).unwrap();
    let img = patchelf_rust::parser::parse(&img_buf).unwrap();
    let notes: Vec<usize> = (0..img.shdrs.len())
        .filter(|&i| img.section_name(i) == Some(".note.nixos.ldcache"))
        .collect();
    assert_eq!(notes.len(), 1, "exactly one ld-cache note section");
    let addr = img.shdrs[notes[0]].addr;
    assert!(
        img.phdrs
            .iter()
            .any(|p| p.p_type == pt::NOTE && p.vaddr == addr),
        "PT_NOTE must stay anchored on the note after a move"
    );
}

/// `DT_MIPS_RLD_MAP_REL` stores the offset from its own slot to .`rld_map`, so it
/// must satisfy `value == rld_map_addr - slot_offset - dynamic_addr` in the
/// emitted binary regardless of how .dynamic was rewritten.
fn assert_rld_map_rel_valid(bin: &Path) {
    use patchelf_rust::ir::{Class, dt, sht};
    let img_buf = std::fs::read(bin).unwrap();
    let img = patchelf_rust::parser::parse(&img_buf).unwrap();
    let sec_addr = |i: usize| img.shdrs[i].addr;
    let dyn_addr = sec_addr(
        img.shdrs
            .iter()
            .position(|s| s.sh_type == sht::DYNAMIC)
            .unwrap(),
    );
    let rld = sec_addr(img.find_section(".rld_map").unwrap());
    let stride = if img.enc.class == Class::Elf32 { 8 } else { 16 };
    let (i, e) = img
        .dynamic
        .iter()
        .enumerate()
        .find(|(_, d)| d.tag == dt::MIPS_RLD_MAP_REL)
        .expect("fixture must carry DT_MIPS_RLD_MAP_REL");
    let mut expect = rld.wrapping_sub(i as u64 * stride).wrapping_sub(dyn_addr);
    if img.enc.class == Class::Elf32 {
        expect &= 0xffff_ffff;
    }
    assert_eq!(e.val, expect, "DT_MIPS_RLD_MAP_REL offset is stale");
}

/// A relayout that moves .dynamic must recompute `DT_MIPS_RLD_MAP_REL` and keep
/// `PT_MIPS_ABIFLAGS` anchored to .MIPS.abiflags.
#[test]
fn mips_relayout_fixes_arch_specific_fields() {
    use patchelf_rust::ir::pt;
    if !fixtures::zig_available() {
        return;
    }
    let bin = copy("exe-mips-be", "mips-relayout");
    // Adds a DT_NEEDED entry and a .dynstr string, growing both and forcing a
    // relayout that relocates .dynamic.
    patch(&bin, &["--add-needed", "libextra.so.1"]);
    assert_rld_map_rel_valid(&bin);

    let img_buf = std::fs::read(&bin).unwrap();
    let img = patchelf_rust::parser::parse(&img_buf).unwrap();
    let af = img.find_section(".MIPS.abiflags").unwrap();
    let seg = img
        .phdrs
        .iter()
        .find(|p| p.p_type == pt::MIPS_ABIFLAGS)
        .expect("PT_MIPS_ABIFLAGS segment");
    assert_eq!(
        seg.vaddr, img.shdrs[af].addr,
        "PT_MIPS_ABIFLAGS not anchored"
    );
    assert_eq!(seg.offset, img.shdrs[af].offset);
    assert_eq!(seg.filesz, img.shdrs[af].size);
}

/// Removing a dynamic entry ahead of `DT_MIPS_RLD_MAP_REL` shifts its slot up,
/// changing the slot-relative offset even though nothing is relocated.
#[test]
fn mips_remove_needed_fixes_rld_map_rel() {
    if !fixtures::zig_available() {
        return;
    }
    let bin = copy("exe-mips-be", "mips-remove");
    patch(&bin, &["--remove-needed", "libc.so.6"]);
    assert_rld_map_rel_valid(&bin);
}
