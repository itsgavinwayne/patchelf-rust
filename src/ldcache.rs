//! The NixOS ld-cache note (`--build-resolution-cache`): bake the outcome of
//! the run-path search for each `DT_NEEDED` library into a note, so a loader
//! can skip that search. The rules are the reference's, observed on its
//! binary (`report/observations/r7-*.txt`):
//!
//! * One entry per `DT_NEEDED` name without a slash, in name order; a name
//!   with a slash is opened directly by the loader and gets nothing.
//! * Per run-path component (`DT_RUNPATH`, else `DT_RPATH`), in order: a
//!   component that cannot be searched now is recorded for every library as
//!   the hint `?<component>` (a bare `?` for an empty one); a component that
//!   can, as `=<component>/<lib>` for each library found readable in it, and
//!   nothing for the others. A component is a hint when it is not absolute,
//!   holds a dynamic-string token (`$ORIGIN`...), is not a directory the
//!   patching user may enter, or holds a `glibc-hwcaps` directory (the loader
//!   looks there first, so a plain hit is not the whole answer). A directory
//!   the user cannot list resolves nothing, silently.
//! * An existing note is compared with the one these rules produce: equal, the
//!   file is up to date and nothing is written; different, the file is refused
//!   ("already present"), since a cache that disagrees with its inputs was
//!   built from other inputs and must not be trusted or patched up.
//! * Any edit of the run path or the `DT_NEEDED` set drops the note (section
//!   and `PT_NOTE`): see [`remove`], which the ops call once they changed
//!   either.

use std::collections::BTreeMap;
use std::path::Path;

use rustix::fs::{Access, access};

use crate::error::{Error, Result};
use crate::ir::{self, ElfImage, Endian, Phdr, shf, sht};
use crate::ops::{Modifiers, needed_bytes, require_dynamic};

/// Name of the note section.
pub const SECTION: &str = ".note.nixos.ldcache";
/// Note type: the NixOS ld-cache.
const NT_NIXOS_LD_CACHE: u32 = 0x63a8_6cb6;
/// Owner string, `NixOS\0`.
const OWNER: &[u8] = b"NixOS\0";
/// First reserved symbol section index (`SHN_LORESERVE`): values from here
/// up are not section numbers.
const SHN_LORESERVE: u16 = 0xff00;

/// How [`build`] left the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// The note was added.
    Written,
    /// The note present already says what this run would have written.
    UpToDate,
    /// No `DT_NEEDED` entries or no run path: nothing to look up.
    NoInputs,
    /// Every library was looked up and none was found or hinted at.
    NothingResolved,
}

/// # Errors
/// `--force-rpath` was requested too, the file has no dynamic section, or a
/// note is present that does not match what would be written now.
pub(crate) fn build(image: &mut ElfImage<'_>, mods: &Modifiers) -> Result<Outcome> {
    if mods.force_rpath {
        return Err(Error::Cli(
            "--build-resolution-cache cannot be combined with --force-rpath".into(),
        ));
    }
    require_dynamic(image)?;
    let needed = needed_bytes(image)?;
    let runpath = crate::rpath::read_bytes(image)?;
    let cache = resolve(&needed, &runpath);
    let note = note_bytes(&cache, image.enc.endian)?;
    if let Some(idx) = image.find_section(SECTION) {
        if image.section_data[idx].as_ref() == note.as_slice() {
            return Ok(Outcome::UpToDate);
        }
        return Err(Error::Missing(
            "--build-resolution-cache: a resolution cache note is already present; rebuild from \
             an unpatched binary"
                .into(),
        ));
    }
    if needed.is_empty() || runpath.is_empty() {
        return Ok(Outcome::NoInputs);
    }
    if cache.is_empty() {
        return Ok(Outcome::NothingResolved);
    }
    add_note_section(image, &note)?;
    Ok(Outcome::Written)
}

/// The warning that goes with an outcome that wrote nothing.
pub(crate) fn warning(outcome: Outcome) -> Option<&'static str> {
    match outcome {
        Outcome::NoInputs => Some("no DT_NEEDED entries or run path to resolve; no cache written"),
        Outcome::NothingResolved => {
            Some("no libraries resolved against the run path; no cache written")
        }
        Outcome::Written | Outcome::UpToDate => None,
    }
}

/// What each library resolves to: its entries, in run-path order, joined by
/// `:` (the reference's format). Libraries and the run path are byte strings,
/// as the file spells them, and so are the entries. `needed` as
/// [`ops::needed_bytes`] lists it and `runpath` as the rpath reads; pure, so
/// the rules are unit-tested below.
#[must_use]
pub fn resolve(needed: &[Vec<u8>], runpath: &[u8]) -> BTreeMap<Vec<u8>, Vec<u8>> {
    let libs: Vec<&[u8]> = needed
        .iter()
        .filter(|l| !l.contains(&b'/'))
        .map(Vec::as_slice)
        .collect();
    let mut cache: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
    for dir in split(runpath, b':') {
        if !searchable(dir) {
            for lib in &libs {
                push(&mut cache, lib, &[b"?", dir].concat());
            }
            continue;
        }
        // Listing it is how the reference looks a library up; a directory
        // that may be entered but not read yields nothing.
        if access(os(dir), Access::READ_OK).is_err() {
            continue;
        }
        for lib in &libs {
            let mut path = dir.to_vec();
            path.push(b'/');
            path.extend_from_slice(lib);
            if access(os(&path), Access::READ_OK).is_ok() {
                push(&mut cache, lib, &[b"=", path.as_slice()].concat());
            }
        }
    }
    cache
}

/// A byte string as a path, whatever its encoding.
fn os(bytes: &[u8]) -> &std::ffi::OsStr {
    std::os::unix::ffi::OsStrExt::from_bytes(bytes)
}

/// Split a byte string at `sep`, keeping empty pieces (as `str::split` does).
fn split(bytes: &[u8], sep: u8) -> impl Iterator<Item = &[u8]> {
    bytes.split(move |&b| b == sep)
}

/// Append `entry` to `lib`'s list.
fn push(cache: &mut BTreeMap<Vec<u8>, Vec<u8>>, lib: &[u8], entry: &[u8]) {
    let e = cache.entry(lib.to_vec()).or_default();
    if !e.is_empty() {
        e.push(b':');
    }
    e.extend_from_slice(entry);
}

/// Whether `dir` can be searched as it is: an absolute directory without a
/// dynamic-string token that the patching user may enter and that holds no
/// `glibc-hwcaps` directory. Anything else can only be searched at run time.
fn searchable(dir: &[u8]) -> bool {
    dir.starts_with(b"/")
        && !dir.contains(&b'$')
        && std::fs::metadata(os(dir)).is_ok_and(|m| m.is_dir())
        && access(os(dir), Access::EXEC_OK).is_ok()
        && !Path::new(os(dir)).join("glibc-hwcaps").exists()
}

/// The note's bytes: an `Elf_Nhdr` (owner, descriptor size, type), the owner
/// padded to 4 bytes, then the descriptor, `lib\0entries\0` per library and a
/// final `\0`, padded to 4. The library names are the file's bytes, in byte
/// order (which is how the loader sorts nothing; the reference's `std::map`
/// over `std::string` orders them the same way).
///
/// # Errors
/// A descriptor beyond 4 GiB, which no string table can hold.
pub fn note_bytes(cache: &BTreeMap<Vec<u8>, Vec<u8>>, e: Endian) -> Result<Vec<u8>> {
    let mut desc = Vec::new();
    for (lib, entries) in cache {
        desc.extend_from_slice(lib);
        desc.push(0);
        desc.extend_from_slice(entries);
        desc.push(0);
    }
    desc.push(0);
    let descsz = u32::try_from(desc.len())
        .map_err(|_| Error::Unsupported("ld-cache descriptor exceeds 32-bit size".into()))?;
    let mut descsz_b = [0u8; 4];
    e.write_u32(&mut descsz_b, 0, descsz);
    let mut typesz = [0u8; 4];
    e.write_u32(&mut typesz, 0, NT_NIXOS_LD_CACHE);

    let mut note = Vec::with_capacity(16 + desc.len() + 3);
    note.extend_from_slice(&[u8::try_from(OWNER.len()).unwrap_or(0), 0, 0, 0]);
    note.extend_from_slice(&descsz_b);
    note.extend_from_slice(&typesz);
    note.extend_from_slice(OWNER);
    while note.len() % 4 != 0 {
        note.push(0);
    }
    note.extend_from_slice(&desc);
    while note.len() % 4 != 0 {
        note.push(0);
    }
    Ok(note)
}

/// Append the note as an allocated `SHT_NOTE` section plus a `PT_NOTE` over
/// it; the layout engine assigns their place.
///
/// # Errors
/// The file has no section header string table (stripped headers).
fn add_note_section(image: &mut ElfImage<'_>, note: &[u8]) -> Result<()> {
    let shstr = image.ehdr.shstrndx as usize;
    if image.section_data.get(shstr).is_none() {
        return Err(Error::Missing("no section header string table".into()));
    }
    let name_off = u32::try_from(image.section_data[shstr].len())
        .map_err(|_| Error::Unsupported(".shstrtab too large".into()))?;
    let mut name = SECTION.as_bytes().to_vec();
    name.push(0);
    image.section_data[shstr].to_mut().extend_from_slice(&name);

    image.shdrs.push(ir::Shdr {
        name: name_off,
        sh_type: sht::NOTE,
        flags: shf::ALLOC,
        addr: 0,
        offset: 0,
        size: 0, // shorter than its data: the layout engine places it
        link: 0,
        info: 0,
        addralign: 4,
        entsize: 0,
    });
    image
        .section_data
        .push(std::borrow::Cow::Owned(note.to_vec()));
    // A placeholder until the layout engine places the section: it points
    // the segment at the section once it has an offset and address.
    image.phdrs.push(Phdr {
        p_type: ir::pt::NOTE,
        flags: ir::pf::R,
        offset: 0,
        vaddr: 0,
        paddr: 0,
        filesz: 0,
        memsz: 0,
        align: 4,
    });
    Ok(())
}

/// Drop the note section, the `PT_NOTE` that frames it (or the placeholder
/// of a note added in this run and not yet placed) and a `PT_LOAD` that held
/// nothing but the note (the reference gives the note its own), and renumber
/// what referred to the sections after it. The note's bytes become a dead
/// range the layout engine writes as zeros.
pub(crate) fn remove(image: &mut ElfImage<'_>) {
    let Some(idx) = image.find_section(SECTION) else {
        return;
    };
    let s = image.shdrs.remove(idx);
    image.section_data.remove(idx);
    if s.sh_type != sht::NOBITS && s.size != 0 {
        let end = s.offset.saturating_add(s.size);
        image.dead.push((s.offset, end));
    }
    renumber_sections(image, idx);
    drop_note_segments(image, &s);
}

/// A byte range, as a file offset or an address.
#[derive(Clone, Copy)]
struct Range {
    start: u64,
    end: u64,
}

impl Range {
    fn of(off: u64, len: u64) -> Self {
        Self {
            start: off,
            end: off.saturating_add(len),
        }
    }
    fn holds(&self, a: u64) -> bool {
        a >= self.start && a < self.end
    }
}

/// Remove the `PT_NOTE`s over the note (one covering more than the note keeps
/// the rest) and a `PT_LOAD` that held only the note.
fn drop_note_segments(image: &mut ElfImage<'_>, s: &ir::Shdr) {
    let file = Range::of(s.offset, s.size);
    let mem = Range::of(s.addr, s.size);
    // A note this run added and never placed (size 0) has the placeholder
    // PT_NOTE that [`add_note_section`] pushed for it, all zero but its type
    // and alignment; it goes with the section rather than staying in the
    // table as a segment of no bytes at address 0.
    let placeholder = s.size == 0;
    let mut kept = Vec::with_capacity(image.phdrs.len());
    for p in std::mem::take(&mut image.phdrs) {
        if placeholder && p.p_type == ir::pt::NOTE && p.filesz == 0 && p.memsz == 0 {
            continue;
        }
        if p.p_type == ir::pt::NOTE && p.filesz != 0 {
            let seg = Range::of(p.offset, p.filesz);
            if seg.start <= file.start && file.end <= seg.end {
                // Before and after the note, in file offsets and addresses
                // alike (the two agree here, as the segment covers the note).
                let lead = file.start - seg.start;
                let trail = seg.end - file.end;
                let addr = p.vaddr + lead;
                if lead != 0 {
                    kept.push(Phdr {
                        filesz: lead,
                        memsz: lead,
                        ..p.clone()
                    });
                }
                if trail != 0 {
                    kept.push(Phdr {
                        offset: file.end,
                        vaddr: addr + (file.end - file.start),
                        paddr: addr + (file.end - file.start),
                        filesz: trail,
                        memsz: trail,
                        ..p.clone()
                    });
                }
                continue;
            }
        }
        if p.p_type == ir::pt::LOAD && holds_only(image, &p, &mem) {
            continue;
        }
        kept.push(p);
    }
    image.phdrs = kept;
}

/// Whether the `PT_LOAD` `p` covers the note and nothing else that stays.
fn holds_only(image: &ElfImage<'_>, p: &Phdr, note: &Range) -> bool {
    let range = Range::of(p.vaddr, p.memsz);
    if p.filesz != p.memsz || !(p.vaddr <= note.start && note.end <= range.end) {
        return false;
    }
    let other_section = image
        .shdrs
        .iter()
        .any(|s| s.flags & shf::ALLOC != 0 && range.holds(s.addr));
    let other_segment = image.phdrs.iter().any(|q| {
        q.p_type != ir::pt::LOAD
            && q.p_type != ir::pt::NOTE
            && q.filesz != 0
            && range.holds(q.vaddr)
    });
    let table = Range::of(p.offset, p.filesz).holds(image.ehdr.phoff);
    let entry = range.holds(image.ehdr.entry);
    !(other_section || other_segment || table || entry)
}

/// Section indices above `removed` (already gone from `shdrs`) name one
/// section lower now: `e_shstrndx`, every `sh_link` (the string, symbol and
/// hash tables point at their companions by index), the `sh_info` of
/// relocation sections (the section they apply to) and the `st_shndx` of
/// symbols (one naming the removed section itself becomes `SHN_UNDEF`).
/// Reserved indices (`SHN_ABS` and up) are not section numbers.
fn renumber_sections(image: &mut ElfImage<'_>, removed: usize) {
    let removed = u32::try_from(removed).unwrap_or(u32::MAX);
    // The highest index that survives (one below the count the input had).
    let last = u32::try_from(image.shdrs.len()).unwrap_or(u32::MAX);
    let lower = |i: u32| i > removed && i <= last;
    if lower(image.ehdr.shstrndx) {
        image.ehdr.shstrndx -= 1;
    }
    for s in &mut image.shdrs {
        if lower(s.link) {
            s.link -= 1;
        }
        if matches!(s.sh_type, sht::REL | sht::RELA) && lower(s.info) {
            s.info -= 1;
        }
    }
    for i in 0..image.shdrs.len() {
        if !matches!(image.shdrs[i].sh_type, sht::SYMTAB | sht::DYNSYM) {
            continue;
        }
        // st_shndx: a u16 at offset 6 of both Elf32_Sym and Elf64_Sym.
        let data = image.section_data[i].to_mut();
        for rec in data.chunks_exact_mut(if image.enc.class == ir::Class::Elf64 {
            24
        } else {
            16
        }) {
            if let Some(shndx) = rec.get_mut(6..8) {
                let v = image.enc.endian.read_u16(shndx, 0);
                let w = if u32::from(v) == removed {
                    0
                } else if lower(u32::from(v)) && v < SHN_LORESERVE {
                    v - 1
                } else {
                    v
                };
                image.enc.endian.write_u16(shndx, 0, w);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{note_bytes, resolve};
    use crate::ir::{ElfImage, Endian, Phdr, pt, shf, sht};
    use std::borrow::Cow;
    use std::collections::BTreeMap;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    type Cache = BTreeMap<Vec<u8>, Vec<u8>>;

    /// Byte strings from the test's text.
    fn b(s: &str) -> Vec<u8> {
        s.as_bytes().to_vec()
    }

    fn need(names: &[&str]) -> Vec<Vec<u8>> {
        names.iter().map(|n| b(n)).collect()
    }

    fn entries<'a>(cache: &'a Cache, lib: &str) -> &'a [u8] {
        cache.get(lib.as_bytes()).map_or(&[], Vec::as_slice)
    }

    /// A scratch tree of run-path components: `libs` holds `libfoo.so`,
    /// `empty` nothing, `hw` the library and a `glibc-hwcaps` directory,
    /// `notadir` is a plain file, and `missing` does not exist.
    fn tree() -> (tempfile::TempDir, String, String, String, String, String) {
        let dir = tempfile::tempdir().unwrap();
        let p = |n: &str| dir.path().join(n);
        std::fs::create_dir_all(p("libs")).unwrap();
        std::fs::write(p("libs/libfoo.so"), b"elf").unwrap();
        std::fs::create_dir_all(p("empty")).unwrap();
        std::fs::create_dir_all(p("hw/glibc-hwcaps")).unwrap();
        std::fs::write(p("hw/libfoo.so"), b"elf").unwrap();
        std::fs::write(p("notadir"), b"x").unwrap();
        let s = |n: &str| p(n).to_str().unwrap().to_owned();
        let names: Vec<String> = ["libs", "empty", "hw", "notadir", "missing"]
            .iter()
            .map(|n| s(n))
            .collect();
        let mut it = names.into_iter();
        (
            dir,
            it.next().unwrap(),
            it.next().unwrap(),
            it.next().unwrap(),
            it.next().unwrap(),
            it.next().unwrap(),
        )
    }

    /// Every observed rule of the reference, one run path at a time: the
    /// expected strings are what `readelf -p .note.nixos.ldcache` showed
    /// (`report/observations/r7-reference.txt`).
    #[test]
    fn entries_follow_the_observed_rules() {
        let (_tmp, libs, empty, hw, notadir, missing) = tree();
        let needed = need(&["libc.so.6", "libfoo.so", "sub/libfoo.so", "/abs/lib.so"]);
        let bytes = |s: String| s.into_bytes();

        let c = resolve(&needed, b"$ORIGIN");
        assert_eq!(entries(&c, "libc.so.6"), b"?$ORIGIN");
        assert_eq!(entries(&c, "libfoo.so"), b"?$ORIGIN");
        assert!(
            !c.contains_key(b"sub/libfoo.so".as_slice()),
            "a slash name is never looked up"
        );

        let c = resolve(&needed, &bytes(format!(":{libs}")));
        assert_eq!(entries(&c, "libc.so.6"), b"?");
        assert_eq!(
            entries(&c, "libfoo.so"),
            bytes(format!("?:={libs}/libfoo.so"))
        );

        let c = resolve(&needed, &bytes(format!("relative/dir:{libs}")));
        assert_eq!(
            entries(&c, "libfoo.so"),
            bytes(format!("?relative/dir:={libs}/libfoo.so"))
        );

        let c = resolve(&needed, &bytes(format!("{missing}:{libs}:/also/missing")));
        assert_eq!(
            entries(&c, "libfoo.so"),
            bytes(format!("?{missing}:={libs}/libfoo.so:?/also/missing"))
        );
        assert_eq!(
            entries(&c, "libc.so.6"),
            bytes(format!("?{missing}:?/also/missing"))
        );

        let c = resolve(&needed, &bytes(format!("{libs}:")));
        assert_eq!(
            entries(&c, "libfoo.so"),
            bytes(format!("={libs}/libfoo.so:?"))
        );

        let c = resolve(&needed, &bytes(format!("{notadir}:{libs}")));
        assert_eq!(
            entries(&c, "libfoo.so"),
            bytes(format!("?{notadir}:={libs}/libfoo.so"))
        );

        let c = resolve(&needed, &bytes(format!("{hw}:{libs}")));
        assert_eq!(
            entries(&c, "libfoo.so"),
            bytes(format!("?{hw}:={libs}/libfoo.so"))
        );

        let c = resolve(&needed, &bytes(format!("{empty}:{libs}")));
        assert_eq!(
            entries(&c, "libfoo.so"),
            bytes(format!("={libs}/libfoo.so"))
        );
        assert_eq!(entries(&c, "libc.so.6"), b"");

        let c = resolve(&needed, &bytes(format!("{libs}:{libs}")));
        assert_eq!(
            entries(&c, "libfoo.so"),
            bytes(format!("={libs}/libfoo.so:={libs}/libfoo.so"))
        );

        let c = resolve(&needed, b"::");
        assert_eq!(entries(&c, "libfoo.so"), b"?:?:?");

        // The same name twice is looked up twice.
        let c = resolve(&need(&["libfoo.so", "libfoo.so"]), &b(&libs));
        assert_eq!(
            entries(&c, "libfoo.so"),
            bytes(format!("={libs}/libfoo.so:={libs}/libfoo.so"))
        );

        // Names and directories that are not UTF-8 go through as their bytes.
        let mut odd = b("lib");
        odd.extend_from_slice(b"\xff.so");
        let mut odd_dir = b(&missing);
        odd_dir.extend_from_slice(b"\xfe");
        let c = resolve(&[odd.clone()], &odd_dir);
        let (key, val) = c.iter().next().unwrap();
        assert_eq!(key, &odd);
        assert_eq!(val, &[b"?", odd_dir.as_slice()].concat());
        // A library of such a name resolves under a good directory too.
        std::fs::write(Path::new(&libs).join(OsStr::from_bytes(&odd)), b"elf").unwrap();
        let c = resolve(&[odd.clone()], &b(&libs));
        let mut want = b("=");
        want.extend_from_slice(format!("{libs}/").as_bytes());
        want.extend_from_slice(&odd);
        assert_eq!(c[odd.as_slice()], want);

        // (`build` never asks with an empty run path: that is "nothing to resolve".)
        assert!(resolve(&[], &b(&libs)).is_empty());
    }

    /// The note is `Elf_Nhdr` + `NixOS\0\0\0` + descriptor + padding; the
    /// descriptor is `lib\0entries\0` per library in byte order and a final
    /// `\0`. The bytes are the reference's (`objcopy --only-section` on its
    /// output).
    #[test]
    fn note_bytes_match_the_reference() {
        let mut cache = Cache::new();
        cache.insert(b("libfoo.so"), b("=/tmp/x/libfoo.so"));
        let n = note_bytes(&cache, Endian::Little).unwrap();
        let mut want = vec![
            0x06, 0, 0, 0, // namesz
            0x1d, 0, 0, 0, // descsz: "libfoo.so\0=/tmp/x/libfoo.so\0\0" is 29
            0xb6, 0x6c, 0xa8, 0x63, // type
        ];
        want.extend_from_slice(b"NixOS\0\0\0");
        want.extend_from_slice(b"libfoo.so\0=/tmp/x/libfoo.so\0\0");
        want.extend_from_slice(&[0; 3]);
        assert_eq!(n, want);
        // Big-endian only changes the header words.
        let be = note_bytes(&cache, Endian::Big).unwrap();
        assert_eq!(&be[4..8], &[0, 0, 0, 0x1d]);
        assert_eq!(&be[16..], &n[16..]);
        // Padding: a descriptor of 17 bytes (the reference's `?:?:?` note
        // for one library) is followed by 3 zero bytes.
        let mut cache = Cache::new();
        cache.insert(b("libc.so.6"), b("?:?:?"));
        let n = note_bytes(&cache, Endian::Little).unwrap();
        assert_eq!(n.len() % 4, 0);
        assert_eq!(&n[12..16], b"NixO");
        assert_eq!(&n[4..8], &[17, 0, 0, 0]);
        assert_eq!(&n[n.len() - 3..], &[0, 0, 0]);
        // A name in bytes that are not UTF-8 goes in as those bytes.
        let mut cache = Cache::new();
        let mut odd = b("lib");
        odd.extend_from_slice(b"\xff.so");
        cache.insert(odd.clone(), b("?/x"));
        let n = note_bytes(&cache, Endian::Little).unwrap();
        let mut name = odd.clone();
        name.push(0);
        assert!(n.windows(name.len()).any(|w| w == name), "{n:?}");
    }

    /// An image with the note at section 1 and a string of sections after it,
    /// to see what [`super::remove`] renumbers: `.dynsym` (links `.dynstr`)
    /// whose symbols name sections 1, 5 and 8 and `SHN_ABS`; `.rela.dyn`
    /// (links `.dynsym`, applies to section 5); `.text`; `.symtab` (links
    /// `.strtab`, `sh_info` a count); `.strtab`; `.shstrtab` (the name table).
    /// Segments: a `PT_LOAD` over only the note, one over `.text`, a
    /// `PT_NOTE` over exactly the note, one over the note and 0xc0 more bytes
    /// after it, and one elsewhere.
    #[allow(clippy::too_many_lines)]
    fn image_with_note() -> (Vec<u8>, ElfImage<'static>) {
        use crate::ir::{Class, DynEntry, Ehdr, Encoding, Shdr, pf};
        const NAMES: [&str; 9] = [
            "",
            ".note.nixos.ldcache",
            ".dynsym",
            ".dynstr",
            ".rela.dyn",
            ".text",
            ".symtab",
            ".strtab",
            ".shstrtab",
        ];
        // A string table of `names` (the empty one first), and each name's
        // offset in it.
        let strtab = |names: &[&str]| {
            let mut v = vec![0u8];
            let mut at = Vec::new();
            for n in names {
                if n.is_empty() {
                    at.push(0);
                    continue;
                }
                at.push(u32::try_from(v.len()).unwrap());
                v.extend_from_slice(n.as_bytes());
                v.push(0);
            }
            (v, at)
        };
        let (shstr, names) = strtab(&NAMES);
        let (dynstr, _) = strtab(&["", "foo"]);
        let (strtab_, _) = strtab(&["", "bar"]);
        let sh = |i: usize, ty: u32, link: u32, info: u32, off: u64, size: u64, addr: u64| Shdr {
            name: names[i],
            sh_type: ty,
            flags: if addr != 0 { shf::ALLOC } else { 0 },
            addr,
            offset: off,
            size,
            link,
            info,
            addralign: 1,
            entsize: 0,
        };
        let shdrs = vec![
            sh(0, 0, 0, 0, 0, 0, 0),
            sh(1, sht::NOTE, 0, 0, 0x100, 0x40, 0x1000),
            sh(2, sht::DYNSYM, 3, 1, 0x200, 4 * 24, 0x2000),
            sh(3, sht::STRTAB, 0, 0, 0x300, 0x20, 0x2100),
            sh(4, sht::RELA, 2, 5, 0x400, 24, 0x2200),
            sh(5, sht::PROGBITS, 0, 0, 0x500, 0x100, 0x2300),
            sh(6, sht::SYMTAB, 7, 2, 0x600, 4 * 24, 0),
            sh(7, sht::STRTAB, 0, 0, 0x700, 0x20, 0),
            sh(8, sht::STRTAB, 0, 0, 0x800, shstr.len() as u64, 0),
        ];
        let mut symtab = Vec::new();
        for shndx in [1u16, 5, 0xfff1, 8] {
            symtab.extend_from_slice(&1u32.to_le_bytes());
            let shndx = shndx.to_le_bytes();
            symtab.extend_from_slice(&[0x10, 0, shndx[0], shndx[1]]);
            symtab.extend_from_slice(&0x2300u64.to_le_bytes());
            symtab.extend_from_slice(&[0u8; 8]); // st_size
        }
        let mut note = note_bytes(&BTreeMap::new(), Endian::Little).unwrap();
        note.resize(0x40, 0);
        let mut rela = vec![0u8; 24];
        rela[8..12].copy_from_slice(&5u32.to_le_bytes());
        let section_data = vec![
            Cow::Borrowed(&[][..]),
            Cow::Owned(note),
            Cow::Owned(symtab.clone()),
            Cow::Owned(dynstr),
            Cow::Owned(rela),
            Cow::Owned(vec![0x90u8; 0x100]),
            Cow::Owned(symtab),
            Cow::Owned(strtab_),
            Cow::Owned(shstr),
        ];
        let ph = |ty: u32, off: u64, vaddr: u64, filesz: u64| Phdr {
            p_type: ty,
            flags: pf::R,
            offset: off,
            vaddr,
            paddr: vaddr,
            filesz,
            memsz: filesz,
            align: 4,
        };
        let phdrs = vec![
            ph(pt::PHDR, 0x40, 0x40, 0xe0),
            ph(pt::NOTE, 0x100, 0x1000, 0x40),
            ph(pt::NOTE, 0x100, 0x1000, 0x100),
            ph(pt::NOTE, 0x504, 0x2304, 0x20),
            ph(pt::LOAD, 0x100, 0x1000, 0x40),
            ph(pt::LOAD, 0x500, 0x2300, 0x100),
        ];
        let ehdr = Ehdr {
            e_type: 3,
            machine: 62,
            version: 1,
            entry: 0x2300,
            phoff: 0x40,
            shoff: 0x900,
            flags: 0,
            ehsize: 64,
            phentsize: 56,
            shentsize: 64,
            shstrndx: 8,
            os_abi: 0,
            abi_version: 0,
            ident: [0; 16],
        };
        let img = ElfImage {
            enc: Encoding {
                class: Class::Elf64,
                endian: Endian::Little,
            },
            ehdr,
            phdrs,
            shdrs,
            section_data,
            dynamic: vec![DynEntry { tag: 0, val: 0 }],
            dynstr_fallback: None,
            interp_fallback: None,
            dead: Vec::new(),
        };
        (Vec::new(), img)
    }

    /// Removing the note renumbers what came after it and drops its segments.
    #[test]
    fn remove_renumbers_sections_and_drops_segments() {
        use crate::ir::pt;
        let (_, mut img) = image_with_note();
        super::remove(&mut img);
        assert_eq!(img.shdrs.len(), 8);
        assert_eq!(img.ehdr.shstrndx, 7);
        assert_eq!(img.section_name(7), Some(".shstrtab"));
        // sh_link one lower, sh_info of relocations too, symtab's count kept.
        assert_eq!((img.shdrs[1].link, img.shdrs[1].info), (2, 1));
        assert_eq!((img.shdrs[3].link, img.shdrs[3].info), (1, 4));
        assert_eq!((img.shdrs[5].link, img.shdrs[5].info), (6, 2));
        // st_shndx: the removed section is SHN_UNDEF, others one lower,
        // SHN_ABS kept.
        let shndx: Vec<u16> = img.section_data[1]
            .as_chunks::<24>()
            .0
            .iter()
            .map(|r| u16::from_le_bytes([r[6], r[7]]))
            .collect();
        assert_eq!(shndx, vec![0, 4, 0xfff1, 7]);
        // Segments: the LOAD over only the note and its exact PT_NOTE are
        // gone, the wider PT_NOTE keeps what followed the note, the others
        // stay.
        let kinds: Vec<(u32, u64, u64)> = img
            .phdrs
            .iter()
            .map(|p| (p.p_type, p.offset, p.filesz))
            .collect();
        assert_eq!(
            kinds,
            vec![
                (pt::PHDR, 0x40, 0xe0),
                (pt::NOTE, 0x140, 0xc0),
                (pt::NOTE, 0x504, 0x20),
                (pt::LOAD, 0x500, 0x100),
            ]
        );
        assert_eq!(img.phdrs[1].vaddr, 0x1040);
        // The note's bytes are dead.
        assert_eq!(img.dead, vec![(0x100, 0x140)]);

        // Without a note, nothing happens.
        super::remove(&mut img);
        assert_eq!(img.shdrs.len(), 8);
        assert_eq!(img.dead.len(), 1);
    }
}
