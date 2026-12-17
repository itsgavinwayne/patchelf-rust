//! `--build-resolution-cache`: the life cycle of the ld-cache note, locked to
//! the rules observed on the reference binary (report/observations/r7-*.txt):
//! what goes into the descriptor, which edits drop the note, and how a note
//! that disagrees with the file is refused.

mod fixtures;

use fixtures::{assert_runs, copy, ours, patch, sample};
use patchelf_rust::ir::{ElfImage, pt};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Run our patchelf-rust with `args` and return (success, stderr).
fn try_patch(args: &[&str]) -> (bool, String) {
    let o = Command::new(ours()).args(args).output().unwrap();
    (
        o.status.success(),
        String::from_utf8_lossy(&o.stderr).into_owned(),
    )
}

fn parse(p: &Path) -> ElfImage<'static> {
    // The buffer is leaked so the borrowed image can be returned; test-sized.
    let buf: &'static [u8] = Box::leak(std::fs::read(p).unwrap().into_boxed_slice());
    patchelf_rust::parser::parse(buf).unwrap()
}

fn note(img: &ElfImage<'_>) -> usize {
    img.find_section(".note.nixos.ldcache")
        .expect("ld-cache note present")
}

/// (note sections, `PT_NOTE`s, `PT_LOAD`s) of the file.
fn shape(p: &Path) -> (usize, usize, usize) {
    let img = parse(p);
    let notes = (0..img.shdrs.len())
        .filter(|&i| img.section_name(i) == Some(".note.nixos.ldcache"))
        .count();
    (
        notes,
        img.phdrs.iter().filter(|p| p.p_type == pt::NOTE).count(),
        img.phdrs.iter().filter(|p| p.p_type == pt::LOAD).count(),
    )
}

/// The note the rules would write for `img` now.
fn expected_note(img: &ElfImage<'_>) -> Vec<u8> {
    let needed = patchelf_rust::ops::needed_bytes(img).unwrap();
    let rpath = patchelf_rust::rpath::read_bytes(img).unwrap();
    patchelf_rust::ldcache::note_bytes(
        &patchelf_rust::ldcache::resolve(&needed, &rpath),
        img.enc.endian,
    )
    .unwrap()
}

fn tmp(name: &str) -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join(name)
}

/// A run-path directory holding a (placeholder) file for every library the
/// fixture needs, so the run path resolves each of them.
fn libdir(name: &str) -> PathBuf {
    let dir = tmp(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let src = sample("exe-dyn-le");
    let img = parse(&src);
    for lib in patchelf_rust::ops::needed(&img).unwrap() {
        std::fs::copy(&src, dir.join(lib)).unwrap();
    }
    dir
}

/// A copy of the dynamic fixture with `rpath` and a cache note our patchelf-rust
/// wrote for it; the note is the file's last section, covered by a `PT_NOTE`.
fn cached(tag: &str, rpath: &str) -> PathBuf {
    let bin = copy("exe-dyn-le", tag);
    patch(&bin, &["--set-rpath", rpath]);
    let (ok, err) = try_patch(&["--build-resolution-cache", bin.to_str().unwrap()]);
    assert!(ok, "build failed: {err}");
    assert!(err.is_empty(), "build warned: {err}");
    let img = parse(&bin);
    assert_eq!(note(&img), img.shdrs.len() - 1);
    assert_eq!(img.section_data[note(&img)], expected_note(&img));
    let addr = img.shdrs[note(&img)].addr;
    assert!(
        img.phdrs
            .iter()
            .any(|p| p.p_type == pt::NOTE && p.vaddr == addr)
    );
    bin
}

/// Whether the `PT_NOTE`s went from `before` to `after` by exactly the
/// note's own segment.
fn dropped(before: (usize, usize, usize), after: (usize, usize, usize)) -> bool {
    after.0 == 0 && after.1 + 1 == before.1
}

#[test]
fn rpath_and_needed_edits_drop_the_note_and_no_ops_keep_it() {
    if !fixtures::zig_available() {
        return;
    }
    let a = libdir("ldcache-edit-a");
    let b = libdir("ldcache-edit-b");
    std::fs::create_dir_all(b.join("empty")).unwrap();
    let (sa, sb) = (a.to_str().unwrap(), b.to_str().unwrap());
    let base = base_shape(sa);

    // Each changes the run path or the needed set: the note goes with its
    // PT_NOTE, and what remains is a whole file.
    for (tag, rpath, args) in [
        ("set", sa, vec!["--set-rpath", sb]),
        ("add", sa, vec!["--add-rpath", sb]),
        ("remove", sa, vec!["--remove-rpath"]),
        (
            "shrink",
            &format!("{sa}:{}", b.join("empty").display()),
            vec!["--shrink-rpath", "--allowed-rpath-prefixes", sb],
        ),
        ("rmneeded", sa, vec!["--remove-needed", "libc.so.6"]),
        ("addneeded", sa, vec!["--add-needed", "libextra.so"]),
        (
            "replneeded",
            sa,
            vec!["--replace-needed", "libc.so.6", "libc.so.7"],
        ),
    ] {
        let bin = cached(&format!("ldcache-drop-{tag}"), rpath);
        let before = shape(&bin);
        assert_eq!(before, (1, base.0 + 1, base.1), "setup");
        let (ok, err) = try_patch(&[args.as_slice(), &[bin.to_str().unwrap()]].concat());
        assert!(ok, "{tag}: {err}");
        let after = shape(&bin);
        assert!(dropped(before, after), "{tag}: {before:?} -> {after:?}");
        // The file is still whole: it parses and its section links resolve.
        let img = parse(&bin);
        assert!(
            img.shdrs
                .iter()
                .all(|s| (s.link as usize) < img.shdrs.len())
        );
    }

    // After the note is gone a rebuild resolves the new inputs.
    let bin = cached("ldcache-drop-then-build", sa);
    patch(&bin, &["--set-rpath", sb]);
    assert_eq!(shape(&bin).0, 0);
    let (ok, err) = try_patch(&["--build-resolution-cache", bin.to_str().unwrap()]);
    assert!(ok, "{err}");
    let img = parse(&bin);
    assert_eq!(shape(&bin).0, 1);
    assert_eq!(img.section_data[note(&img)], expected_note(&img));
    assert!(String::from_utf8_lossy(&img.section_data[note(&img)]).contains(sb));

    // Edits that change nothing keep the note, byte for byte.
    for (tag, args) in [
        ("same", vec!["--set-rpath", sa]),
        ("rmabsent", vec!["--remove-needed", "libabsent.so"]),
        (
            "replabsent",
            vec!["--replace-needed", "libabsent.so", "libother.so"],
        ),
        ("noopshrink", vec!["--shrink-rpath"]),
        (
            "interp",
            vec!["--set-interpreter", "/a/longer/interpreter/path/ld.so"],
        ),
        ("debugtag", vec!["--add-debug-tag"]),
    ] {
        let bin = cached(&format!("ldcache-keep-{tag}"), sa);
        let want = parse(&bin).section_data[note(&parse(&bin))].to_vec();
        let (ok, err) = try_patch(&[args.as_slice(), &[bin.to_str().unwrap()]].concat());
        assert!(ok, "{tag}: {err}");
        let img = parse(&bin);
        assert_eq!(shape(&bin).0, 1, "{tag}: note dropped");
        assert_eq!(img.section_data[note(&img)], want, "{tag}: note changed");
        assert!(
            img.phdrs
                .iter()
                .any(|p| p.p_type == pt::NOTE && p.vaddr == img.shdrs[note(&img)].addr),
            "{tag}: PT_NOTE not on the note"
        );
    }

    // With --output the input keeps its note.
    let bin = cached("ldcache-keep-output", sa);
    let out = tmp("ldcache-keep-output.copy");
    let (ok, err) = try_patch(&[
        "--set-rpath",
        sb,
        "--output",
        out.to_str().unwrap(),
        bin.to_str().unwrap(),
    ]);
    assert!(ok, "{err}");
    assert_eq!(shape(&bin).0, 1);
    assert_eq!(shape(&out).0, 0);
}

/// (`PT_NOTE`s, `PT_LOAD`s) of a fixture copy carrying `rpath` but no note.
fn base_shape(rpath: &str) -> (usize, usize) {
    let bin = copy("exe-dyn-le", "ldcache-base-shape");
    patch(&bin, &["--set-rpath", rpath]);
    let (_, s, l) = shape(&bin);
    (s, l)
}

/// Flip a byte of the note's descriptor in `p`, as a tool that wrote a
/// different cache would have left it.
fn corrupt_note(p: &Path) {
    let mut buf = std::fs::read(p).unwrap();
    let img = parse(p);
    let s = &img.shdrs[note(&img)];
    let at = usize::try_from(s.offset + 24).unwrap(); // inside the descriptor
    buf[at] ^= 1;
    std::fs::write(p, buf).unwrap();
}

/// Add a foreign note section to `img` the way `objcopy --add-section` does:
/// `SHT_NOTE`, not allocated, at the end of the section list.
fn add_foreign_note(img: &mut ElfImage<'_>, bytes: &[u8]) {
    use patchelf_rust::ir::{Shdr, sht};
    let shstr = img.ehdr.shstrndx as usize;
    let name = u32::try_from(img.section_data[shstr].len()).unwrap();
    img.section_data[shstr]
        .to_mut()
        .extend_from_slice(b".note.nixos.ldcache\0");
    img.shdrs.push(Shdr {
        name,
        sh_type: sht::NOTE,
        flags: 0,
        addr: 0,
        offset: 0,
        size: bytes.len() as u64,
        link: 0,
        info: 0,
        addralign: 1,
        entsize: 0,
    });
    img.section_data
        .push(std::borrow::Cow::Owned(bytes.to_vec()));
}

#[test]
fn a_mismatching_note_is_refused_and_a_matching_one_left_alone() {
    use patchelf_rust::cli::Operation;
    use patchelf_rust::ops::{Modifiers, Report};
    if !fixtures::zig_available() {
        return;
    }
    let dir = libdir("ldcache-stale");
    let rpath = dir.to_str().unwrap();
    let bin = cached("ldcache-stale-bin", rpath);

    // Rebuilding an up-to-date cache is a no-op, down to the bytes.
    let before = std::fs::read(&bin).unwrap();
    let (ok, err) = try_patch(&["--build-resolution-cache", bin.to_str().unwrap()]);
    assert!(ok, "{err}");
    assert!(err.is_empty(), "unexpected output: {err}");
    assert_eq!(std::fs::read(&bin).unwrap(), before);

    // A note saying something else is refused, without touching the file.
    corrupt_note(&bin);
    let tampered = std::fs::read(&bin).unwrap();
    let (ok, err) = try_patch(&["--build-resolution-cache", bin.to_str().unwrap()]);
    assert!(!ok, "a stale note was accepted");
    assert!(err.contains("already present"), "{err}");
    assert!(!err.contains("No such file"), "{err}");
    assert_eq!(std::fs::read(&bin).unwrap(), tampered, "file changed");

    // The check comes before the "nothing to resolve" bail-out: with the run
    // path gone and a note a tool put back, the answer is the same error.
    let mut img = parse(&cached("ldcache-stale-norpath", rpath));
    let mut report = Report::default();
    patchelf_rust::ops::apply(
        &mut img,
        &Operation::RemoveRpath,
        &Modifiers::default(),
        &mut report,
    )
    .unwrap();
    assert!(img.find_section(".note.nixos.ldcache").is_none());
    add_foreign_note(&mut img, b"stale");
    let err = patchelf_rust::ops::apply(
        &mut img,
        &Operation::BuildResolutionCache,
        &Modifiers::default(),
        &mut report,
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("already present"), "{err}");

    // And a foreign note carrying exactly what would be written is fine.
    let mut img = parse(&cached("ldcache-stale-foreign-ok", rpath));
    let mut report = Report::default();
    patchelf_rust::ops::apply(
        &mut img,
        &Operation::RemoveRpath,
        &Modifiers::default(),
        &mut report,
    )
    .unwrap();
    let fresh = expected_note(&parse(&cached("ldcache-stale-foreign-src", rpath)));
    patchelf_rust::ops::apply(
        &mut img,
        &Operation::SetRpath(rpath.to_owned()),
        &Modifiers::default(),
        &mut report,
    )
    .unwrap();
    add_foreign_note(&mut img, &fresh);
    patchelf_rust::ops::apply(
        &mut img,
        &Operation::BuildResolutionCache,
        &Modifiers::default(),
        &mut report,
    )
    .unwrap();
    let i = img.find_section(".note.nixos.ldcache").unwrap();
    assert_eq!(img.section_data[i].as_ref(), fresh, "untouched");

    // --force-rpath is also refused through the library API.
    let err = patchelf_rust::ops::apply(
        &mut img,
        &Operation::BuildResolutionCache,
        &Modifiers {
            force_rpath: true,
            ..Modifiers::default()
        },
        &mut report,
    )
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("cannot be combined with --force-rpath"),
        "{err}"
    );
}

#[test]
fn warnings_and_rejections_match_the_reference() {
    if !fixtures::zig_available() {
        return;
    }
    let dir = libdir("ldcache-warn");
    let empty = tmp("ldcache-warn-empty");
    let _ = std::fs::remove_dir_all(&empty);
    std::fs::create_dir_all(&empty).unwrap();

    // No run path: a warning, success, no note.
    let bin = copy("exe-dyn-le", "ldcache-warn-norpath");
    patch(&bin, &["--remove-rpath"]);
    let (ok, err) = try_patch(&["--build-resolution-cache", bin.to_str().unwrap()]);
    assert!(ok, "{err}");
    assert_eq!(
        err,
        "warning: --build-resolution-cache: no DT_NEEDED entries or run path to resolve; no cache \
         written\n"
    );
    assert!(parse(&bin).find_section(".note.nixos.ldcache").is_none());

    // No needed entries at all, with a run path.
    let bin = copy("exe-dyn-le", "ldcache-warn-noneeded");
    patch(&bin, &["--set-rpath", dir.to_str().unwrap()]);
    let libs = patchelf_rust::ops::needed(&parse(&bin)).unwrap();
    assert!(libs.len() > 1);
    for lib in libs {
        patch(&bin, &["--remove-needed", &lib]);
    }
    let (ok, err) = try_patch(&["--build-resolution-cache", bin.to_str().unwrap()]);
    assert!(ok, "{err}");
    assert!(
        err.contains("no DT_NEEDED entries or run path to resolve"),
        "{err}"
    );

    // A run path that resolves nothing.
    let bin = copy("exe-dyn-le", "ldcache-warn-unresolved");
    patch(&bin, &["--set-rpath", empty.to_str().unwrap()]);
    let (ok, err) = try_patch(&["--build-resolution-cache", bin.to_str().unwrap()]);
    assert!(ok, "{err}");
    assert_eq!(
        err,
        "warning: --build-resolution-cache: no libraries resolved against the run path; no cache \
         written\n"
    );
    assert!(parse(&bin).find_section(".note.nixos.ldcache").is_none());

    // It is a flag, as with the reference: named twice, it builds once and
    // warns once.
    let bin = copy("exe-dyn-le", "ldcache-warn-twice");
    patch(&bin, &["--remove-rpath"]);
    let (ok, err) = try_patch(&[
        "--build-resolution-cache",
        "--build-resolution-cache",
        bin.to_str().unwrap(),
    ]);
    assert!(ok, "{err}");
    assert_eq!(err.lines().count(), 1, "{err}");

    // --force-rpath is refused, before anything is read.
    let bin = copy("exe-dyn-le", "ldcache-warn-force");
    let (ok, err) = try_patch(&[
        "--force-rpath",
        "--build-resolution-cache",
        bin.to_str().unwrap(),
    ]);
    assert!(!ok);
    assert_eq!(
        err,
        "patchelf-rust: --build-resolution-cache cannot be combined with --force-rpath\n"
    );
    assert!(parse(&bin).find_section(".note.nixos.ldcache").is_none());
}

#[test]
fn a_dedicated_load_for_the_note_goes_with_it() {
    let Some(reference) = fixtures::guard() else {
        return;
    };
    let dir = libdir("ldcache-own-load");
    let rpath = dir.to_str().unwrap();
    // The reference gives the note a PT_LOAD of its own.
    let bin = copy("exe-dyn-le", "ldcache-own-load-bin");
    patch(&bin, &["--set-rpath", rpath]);
    assert!(
        Command::new(&reference)
            .args(["--build-resolution-cache", bin.to_str().unwrap()])
            .status()
            .unwrap()
            .success()
    );
    let img = parse(&bin);
    let note_addr = img.shdrs[note(&img)].addr;
    let loads = img.phdrs.iter().filter(|p| p.p_type == pt::LOAD).count();
    assert!(
        img.phdrs
            .iter()
            .any(|p| p.p_type == pt::LOAD && p.vaddr == note_addr),
        "the reference's note has its own LOAD"
    );
    let note_segs = img.phdrs.iter().filter(|p| p.p_type == pt::NOTE).count();

    // An rpath edit drops the note, its PT_NOTE and that LOAD.
    patch(&bin, &["--set-rpath", "/somewhere/else/entirely"]);
    let img = parse(&bin);
    assert_eq!(shape(&bin), (0, note_segs - 1, loads - 1));
    assert!(
        img.phdrs
            .iter()
            .filter(|p| p.p_type == pt::NOTE)
            .all(|p| !(p.vaddr..p.vaddr + p.filesz).contains(&note_addr)),
        "a PT_NOTE still covers where the note was"
    );
    assert!(
        img.shdrs.iter().all(|s| s.addr != note_addr),
        "a section still lives where the note was"
    );
    // Section indices: e_shstrndx and the links name real sections.
    let n = img.shdrs.len();
    assert_eq!(
        img.section_name(img.ehdr.shstrndx as usize),
        Some(".shstrtab")
    );
    for (i, s) in img.shdrs.iter().enumerate() {
        if matches!(
            s.sh_type,
            patchelf_rust::ir::sht::DYNSYM
                | patchelf_rust::ir::sht::DYNAMIC
                | patchelf_rust::ir::sht::GNU_VERNEED
        ) {
            assert!((s.link as usize) < n, "section {i}: sh_link out of range");
        }
    }
    assert_runs(&bin);
}

/// A `--build-resolution-cache` that precedes the edits in the same command
/// describes the file the command leaves behind, as with the reference: the
/// edits run first and the cache is built last, instead of being built and
/// then dropped by them (which also left a zero-length `PT_NOTE`, the
/// unplaced note's placeholder, in the table).
#[test]
#[allow(clippy::too_many_lines)]
fn a_cache_requested_before_the_edits_describes_the_result() {
    use patchelf_rust::cli::Operation;
    use patchelf_rust::ir::pt;
    if !fixtures::zig_available() {
        return;
    }
    let dir = libdir("ldcache-order");
    let rpath = dir.to_str().unwrap();
    let src = sample("exe-dyn-le");
    let (_, base_segs, _) = shape(&{
        let b = copy("exe-dyn-le", "ldcache-order-base");
        patch(&b, &["--set-rpath", rpath]);
        b
    });

    // Cache, then a new run path: one note, resolved against the new path.
    let bin = copy("exe-dyn-le", "ldcache-order-set");
    let out = tmp("ldcache-order-set.out");
    let (ok, err) = try_patch(&[
        "--build-resolution-cache",
        "--set-rpath",
        rpath,
        "--output",
        out.to_str().unwrap(),
        bin.to_str().unwrap(),
    ]);
    assert!(ok, "{err}");
    assert_eq!(
        shape(&out).1,
        base_segs + 1,
        "one PT_NOTE for the note, no stray segment"
    );
    let img = parse(&out);
    assert_eq!(img.section_data[note(&img)], expected_note(&img));
    assert!(
        img.phdrs
            .iter()
            .all(|p| p.p_type != pt::NOTE || p.filesz != 0),
        "no zero-length PT_NOTE"
    );

    // Cache, then a library removed: the note does not name it.
    let bin = copy("exe-dyn-le", "ldcache-order-rm");
    let out = tmp("ldcache-order-rm.out");
    let (ok, err) = try_patch(&[
        "--build-resolution-cache",
        "--remove-needed",
        "libpthread.so.0",
        "--set-rpath",
        rpath,
        "--output",
        out.to_str().unwrap(),
        bin.to_str().unwrap(),
    ]);
    assert!(ok, "{err}");
    let img = parse(&out);
    let desc = img.section_data[note(&img)].to_vec();
    assert!(
        !desc.windows(11).any(|w| w == b"libpthread"),
        "a removed library is cached"
    );
    assert_eq!(desc, expected_note(&img));
    assert_eq!(shape(&out).1, base_segs + 1);

    // The reference builds the same note from the same command.
    let note_of = |bin_tool: &Path, args: &[&str], tag: &str| -> Vec<u8> {
        let out = tmp(&format!("ldcache-order-{tag}.out"));
        let mut all: Vec<&str> = args.to_vec();
        all.extend(["--output", out.to_str().unwrap(), src.to_str().unwrap()]);
        let o = Command::new(bin_tool).args(&all).status().unwrap();
        assert!(o.success(), "{tag}: {}", bin_tool.display());
        let img = parse(&out);
        img.section_data[note(&img)].to_vec()
    };
    if let Some(reference) = fixtures::guard() {
        for (tag, args) in [
            (
                "set",
                vec!["--build-resolution-cache", "--set-rpath", rpath],
            ),
            (
                "rm",
                vec![
                    "--build-resolution-cache",
                    "--remove-needed",
                    "libpthread.so.0",
                    "--set-rpath",
                    rpath,
                ],
            ),
        ] {
            assert_eq!(
                note_of(ours(), &args, &format!("ours-{tag}")),
                note_of(&reference, &args, &format!("ref-{tag}")),
                "note differs from the reference's ({tag})"
            );
        }
    }

    // Through the library, op by op: a cache built before an edit is dropped
    // by it, placeholder and all.
    let mut img = parse(&{
        let b = copy("exe-dyn-le", "ldcache-order-lib");
        patch(&b, &["--set-rpath", rpath]);
        b
    });
    let mut report = patchelf_rust::ops::Report::default();
    let mods = patchelf_rust::ops::Modifiers::default();
    patchelf_rust::ops::apply(
        &mut img,
        &Operation::BuildResolutionCache,
        &mods,
        &mut report,
    )
    .unwrap();
    let with_placeholder = img.phdrs.len();
    assert!(
        img.phdrs
            .iter()
            .any(|p| p.p_type == pt::NOTE && p.filesz == 0),
        "the placeholder"
    );
    patchelf_rust::ops::apply(
        &mut img,
        &Operation::SetRpath("/elsewhere".into()),
        &mods,
        &mut report,
    )
    .unwrap();
    assert!(img.find_section(".note.nixos.ldcache").is_none());
    assert_eq!(
        img.phdrs.len(),
        with_placeholder - 1,
        "the placeholder went with the note"
    );
    assert!(
        img.phdrs
            .iter()
            .all(|p| p.p_type != pt::NOTE || p.filesz != 0)
    );
    // While apply_all, the order the command line uses, builds it last.
    let mut img = parse(&{
        let b = copy("exe-dyn-le", "ldcache-order-lib2");
        patch(&b, &["--set-rpath", rpath]);
        b
    });
    patchelf_rust::ops::apply_all(
        &mut img,
        &[
            Operation::BuildResolutionCache,
            Operation::SetRpath(rpath.to_owned()),
        ],
        &mods,
        &mut report,
    )
    .unwrap();
    assert_eq!(img.section_data[note(&img)], expected_note(&img));
}

#[test]
fn the_note_follows_the_reference_for_hints() {
    let Some(reference) = fixtures::guard() else {
        return;
    };
    let missing = tmp("ldcache-hint-missing");
    let _ = std::fs::remove_dir_all(&missing);
    let rpath = format!(":$ORIGIN:{}:/relative", missing.display());
    let theirs = copy("exe-dyn-le", "ldcache-hint-ref");
    patch(&theirs, &["--set-rpath", &rpath]);
    assert!(
        Command::new(&reference)
            .args(["--build-resolution-cache", theirs.to_str().unwrap()])
            .status()
            .unwrap()
            .success()
    );
    let ours = copy("exe-dyn-le", "ldcache-hint-ours");
    patch(&ours, &["--set-rpath", &rpath]);
    patch(&ours, &["--build-resolution-cache"]);
    let (a, b) = (parse(&ours), parse(&theirs));
    assert_eq!(
        a.section_data[note(&a)],
        b.section_data[note(&b)],
        "descriptor differs from the reference's"
    );
}
