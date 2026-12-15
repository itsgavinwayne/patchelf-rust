//! Pure transforms on [`ir::ElfImage`]. Never compute offsets or touch I/O;
//! relayout happens once afterwards in the layout engine.

use std::collections::BTreeMap;
use std::path::Path;

use crate::cli::Operation;
use crate::error::{Error, Result};
use crate::ir::{self, ElfImage, dt, sht};

/// Output from `--print-*` operations.
#[derive(Debug, Default)]
pub struct Report {
    pub lines: Vec<String>,
}

impl Report {
    fn push(&mut self, line: impl Into<String>) {
        self.lines.push(line.into());
    }
}

/// Global modifiers that affect how the rpath operations behave, mirroring
/// patchelf's --force-rpath and --allowed-rpath-prefixes flags.
#[derive(Debug, Default)]
pub struct Modifiers {
    pub force_rpath: bool,
    pub allowed_rpath_prefixes: Vec<String>,
    pub debug: bool,
}

/// # Errors
/// Returns an error if the operation cannot be applied, e.g. a required section
/// or dynamic tag is missing or the input is malformed.
pub fn apply(
    image: &mut ElfImage<'_>,
    op: &Operation,
    mods: &Modifiers,
    report: &mut Report,
) -> Result<()> {
    if mods.debug {
        eprintln!("{}: applying {op:?}", crate::identity::name());
    }
    match op {
        Operation::PrintInterpreter => report.push(interpreter(image)?),
        Operation::PrintOsAbi => report.push(os_abi_name(image.ehdr.os_abi)),
        Operation::PrintSoname => {
            if let Some(s) = soname(image)? {
                report.push(s);
            }
        }
        Operation::PrintRpath => report.push(crate::rpath::read(image)?),
        Operation::PrintNeeded => {
            for lib in needed(image)? {
                report.push(lib);
            }
        }
        Operation::PrintExecstack => report.push(format!("execstack: {}", execstack(image))),
        Operation::RemoveRpath => edit_resolved(image, |i| {
            crate::rpath::remove(i);
            Ok(())
        })?,
        Operation::SetRpath(path) => {
            edit_resolved(image, |i| {
                crate::rpath::set(i, path.as_bytes(), mods.force_rpath)
            })?;
        }
        Operation::AddRpath(path) => {
            edit_resolved(image, |i| crate::rpath::add(i, path, mods.force_rpath))?;
        }
        Operation::ShrinkRpath => edit_resolved(image, |i| crate::rpath::shrink(i, mods))?,
        Operation::ForceRpath | Operation::AllowedRpathPrefixes(_) => {}
        Operation::SetInterpreter(p) => set_interpreter(image, p)?,
        Operation::SetSoname(name) => set_soname(image, name)?,
        Operation::AddNeeded(lib) => edit_resolved(image, |i| add_needed(i, lib))?,
        Operation::RemoveNeeded(lib) => edit_resolved(image, |i| remove_needed(i, lib))?,
        Operation::ReplaceNeeded { old, new } => {
            edit_resolved(image, |i| replace_needed(i, old, new))?;
        }
        Operation::SetOsAbi(name) => set_os_abi(image, name)?,
        Operation::NoDefaultLib => no_default_lib(image)?,
        Operation::AddDebugTag => add_debug_tag(image)?,
        Operation::ClearExecstack => modify_execstack(image, false),
        Operation::SetExecstack => modify_execstack(image, true),
        Operation::ClearSymbolVersion(sym) => clear_symbol_version(image, sym)?,
        Operation::RenameDynamicSymbols(path) => {
            crate::symbols::rename_dynamic_symbols(image, &parse_symbol_map(path)?)?;
        }
        Operation::BuildResolutionCache => {
            let outcome = crate::ldcache::build(image, mods)?;
            if let Some(w) = crate::ldcache::warning(outcome) {
                eprintln!("warning: --build-resolution-cache: {w}");
            }
        }
        Operation::SetEntryStub(file) => crate::stub::set(image, file)?,
    }
    Ok(())
}

/// Apply `ops` to `image` in order, except that `--build-resolution-cache`
/// runs once, after every edit of the run path and the `DT_NEEDED` set in
/// the same command, as the reference does: it is a flag there, and its
/// cache describes the file the command leaves behind, not the one it
/// found (the edits would otherwise drop the note they just saw built).
///
/// # Errors
/// As [`apply`], for the first op that fails.
pub fn apply_all(
    image: &mut ElfImage<'_>,
    ops: &[Operation],
    mods: &Modifiers,
    report: &mut Report,
) -> Result<()> {
    let cache = ops
        .iter()
        .any(|op| matches!(op, Operation::BuildResolutionCache));
    for op in ops {
        if !matches!(op, Operation::BuildResolutionCache) {
            apply(image, op, mods, report)?;
        }
    }
    if cache {
        apply(image, &Operation::BuildResolutionCache, mods, report)?;
    }
    Ok(())
}

/// Run an edit of the run path or the `DT_NEEDED` set, then drop the
/// ld-cache note once it changed either: the note records what the run path
/// resolves to, and a cache for another run path would mislead the loader. An
/// edit that changes nothing (setting the rpath it already has, removing a
/// library it does not need) keeps the note, as the reference does.
fn edit_resolved(
    image: &mut ElfImage<'_>,
    edit: impl FnOnce(&mut ElfImage<'_>) -> Result<()>,
) -> Result<()> {
    let inputs = |i: &ElfImage<'_>| crate::rpath::read_bytes(i).ok().zip(needed_bytes(i).ok());
    let before = inputs(image);
    edit(image)?;
    if inputs(image) != before {
        crate::ldcache::remove(image);
    }
    Ok(())
}

/// Drop `DT_RPATH/DT_RUNPATH`. The trailing `DT_NULL` is retained, so the encoded
/// array only shrinks and the edit stays in place.
/// Parse a symbol rename map: whitespace-separated `old new` pairs, one per
/// line, blank lines ignored (the patchelf `NAME_MAP_FILE` format).
fn parse_symbol_map(path: &Path) -> Result<BTreeMap<String, String>> {
    let text = std::fs::read_to_string(path).map_err(|source| Error::Io {
        path: path.to_path_buf(),
        source: source.into(),
    })?;
    let mut map = BTreeMap::new();
    for line in text.lines() {
        let mut it = line.split_whitespace();
        match (it.next(), it.next()) {
            (Some(old), Some(new)) => {
                map.insert(old.to_string(), new.to_string());
            }
            (None, _) => {}
            (Some(_), None) => {
                return Err(Error::Cli(format!("malformed symbol map line: {line:?}")));
            }
        }
    }
    Ok(map)
}

pub(crate) fn dynstr_append(buf: &mut Vec<u8>, s: &[u8]) -> u64 {
    let off = buf.len() as u64;
    buf.extend_from_slice(s);
    buf.push(0);
    off
}

/// Store `s` in the dynamic string table in place of the string at `old`
/// (if any), the way the reference does it, and return where `s` lives.
///
/// The string at `old` is shared when anything else names bytes of it: a
/// string-valued dynamic entry other than the `replaced` ones (they are
/// being repointed), a dynamic symbol, a version-need file or version name. A shared string is left alone and `s` is appended (the reference's
/// shared-rpath rule: overwriting it would rename a symbol). Otherwise `s` is
/// written into the slot when it fits, padded with `X` up to the old length so
/// nothing stale stays readable; when it does not fit, the old string is
/// filled with `X` and `s` is appended. Writing the same string again changes
/// nothing.
pub(crate) fn dynstr_set(
    image: &mut ElfImage<'_>,
    dynstr_idx: usize,
    old: Option<u64>,
    replaced: &[usize],
    s: &[u8],
) -> u64 {
    let Some(off) = old else {
        return dynstr_append(image.section_data[dynstr_idx].to_mut(), s);
    };
    let off = ir::usize_at(off);
    let buf = image.section_data[dynstr_idx].to_mut();
    let Some(old_len) = ir::cstr_bytes(buf, off as u64).map(<[u8]>::len) else {
        return dynstr_append(buf, s);
    };
    if buf[off..off + old_len] == *s {
        return off as u64;
    }
    let shared = shared_string(image, dynstr_idx, off, old_len, replaced);
    let buf = image.section_data[dynstr_idx].to_mut();
    if shared {
        return dynstr_append(buf, s);
    }
    if s.len() <= old_len {
        buf[off..off + s.len()].copy_from_slice(s);
        buf[off + s.len()] = 0;
        let pad = (off + s.len() + 1).min(off + old_len);
        buf[pad..off + old_len].fill(b'X');
        return off as u64;
    }
    buf[off..off + old_len].fill(b'X');
    dynstr_append(buf, s)
}

/// Whether anything other than the `replaced` dynamic entries names a byte of
/// `dynstr[off..off + len]`.
fn shared_string(
    image: &ElfImage<'_>,
    dynstr_idx: usize,
    off: usize,
    len: usize,
    replaced: &[usize],
) -> bool {
    let buf = &image.section_data[dynstr_idx];
    let (start, end) = (off as u64, (off + len) as u64);
    // A reference at `r` overlaps when its string and ours share a byte.
    let overlaps = |r: u64| {
        let l = ir::cstr_bytes(buf, r).map_or(0, <[u8]>::len) as u64;
        r < end && start < r + l
    };
    image
        .dynamic
        .iter()
        .enumerate()
        .filter(|(i, d)| !replaced.contains(i) && dt::STRING_TAGS.contains(&d.tag))
        .any(|(_, d)| overlaps(d.val))
        || symbol_names(image).into_iter().any(overlaps)
        || version_names(image).into_iter().any(overlaps)
}

/// Offsets into `.dynstr` of the names in the dynamic symbol table
/// (`SHT_DYNSYM`; `st_name` leads each record in both classes).
fn symbol_names(image: &ElfImage<'_>) -> Vec<u64> {
    let sym_size = if image.enc.class == ir::Class::Elf64 {
        24
    } else {
        16
    };
    let Some(i) = image.shdrs.iter().position(|s| s.sh_type == sht::DYNSYM) else {
        return Vec::new();
    };
    let data = &image.section_data[i];
    data.chunks_exact(sym_size)
        .map(|rec| u64::from(image.enc.endian.read_u32(rec, 0)))
        .collect()
}

/// Offsets into `.dynstr` of the names in the version-need records (the file
/// and its version names) and in the version-definition records.
fn version_names(image: &ElfImage<'_>) -> Vec<u64> {
    let e = image.enc.endian;
    let records_of = |sec_type: u32| -> Option<&[u8]> {
        image
            .shdrs
            .iter()
            .position(|s| s.sh_type == sec_type)
            .map(|i| image.section_data[i].as_ref())
    };
    let mut out = Vec::new();
    if let Some(data) = records_of(sht::GNU_VERNEED) {
        for off in verneed_records(data, e) {
            out.push(u64::from(verneed_file(data, e, off)));
            let count = usize::from(e.read_u16(data, off + 2));
            let mut aux = off + e.read_u32(data, off + 8) as usize;
            for _ in 0..count {
                let Some(rec) = data.get(aux..aux + VERNEED_LEN) else {
                    break;
                };
                out.push(u64::from(e.read_u32(rec, 8)));
                let next = e.read_u32(rec, 12) as usize;
                if next < VERNEED_LEN {
                    break;
                }
                aux += next;
            }
        }
    }
    if let Some(data) = records_of(sht::GNU_VERDEF) {
        for off in verdef_records(data, e) {
            let count = usize::from(e.read_u16(data, off + VD_CNT));
            let mut aux = off + e.read_u32(data, off + VD_AUX) as usize;
            for _ in 0..count {
                let Some(rec) = data.get(aux..aux + 8) else {
                    break;
                };
                out.push(u64::from(e.read_u32(rec, 0)));
                let next = e.read_u32(rec, 4) as usize;
                if next < 8 {
                    break;
                }
                aux += next;
            }
        }
    }
    out
}

/// Size of an `Elf_Verdef` record (`vd_version`, `vd_flags`, `vd_ndx`,
/// `vd_cnt`, `vd_hash`, `vd_aux`, `vd_next`), the same in both classes, and
/// the offsets of `vd_cnt`, `vd_aux` and `vd_next` in it. Its aux entries
/// (`Elf_Verdaux`: `vda_name`, `vda_next`) are 8 bytes.
const VERDEF_LEN: usize = 20;
const VD_CNT: usize = 6;
const VD_AUX: usize = 12;
const VD_NEXT: usize = 16;

/// Offsets of the `Elf_Verdef` records in `.gnu.version_d`, chained by
/// `vd_next`.
fn verdef_records(data: &[u8], e: ir::Endian) -> Vec<usize> {
    let mut offs = Vec::new();
    let mut off = 0;
    while let Some(rec) = data.get(off..off + VERDEF_LEN) {
        offs.push(off);
        let next = e.read_u32(rec, VD_NEXT) as usize;
        if next < VERDEF_LEN {
            break;
        }
        off += next;
    }
    offs
}

pub(crate) fn dynstr_section(image: &ElfImage<'_>) -> Result<usize> {
    image
        .find_section(".dynstr")
        .ok_or_else(|| Error::Missing("cannot find section .dynstr".into()))
}

/// Replace the interpreter path. A longer one grows `.interp` and the layout
/// engine moves it; a shorter or equal one is rewritten in place, as the
/// reference does: the section (and the `PT_INTERP` that frames it) end at
/// the new NUL, what follows of the old path is dead.
fn set_interpreter(image: &mut ElfImage<'_>, new: &str) -> Result<()> {
    let idx = image
        .find_section(".interp")
        .ok_or_else(|| Error::Missing("cannot find section .interp".into()))?;
    let mut bytes = new.as_bytes().to_vec();
    bytes.push(0);
    let old = image.shdrs[idx].size;
    let len = bytes.len() as u64;
    if len <= old {
        let s = &image.shdrs[idx];
        let off = s.offset;
        if len < old {
            image.dead.push((off + len, off + old));
        }
        image.shdrs[idx].size = len;
        // The segment frames the section, whatever it framed before (a
        // linker script can put a note under PT_INTERP), as after a relayout.
        let addr = image.shdrs[idx].addr;
        for p in &mut image.phdrs {
            if p.p_type == ir::pt::INTERP {
                p.offset = off;
                p.vaddr = addr;
                p.paddr = addr;
                p.filesz = len;
                p.memsz = len;
            }
        }
    }
    image.section_data[idx] = std::borrow::Cow::Owned(bytes);
    Ok(())
}

/// Only meaningful for shared objects; a no-op on executables, matching patchelf.
fn set_soname(image: &mut ElfImage<'_>, name: &str) -> Result<()> {
    if image.ehdr.e_type != ir::et::DYN {
        return Ok(());
    }
    require_dynamic(image)?;
    let dynstr_idx = dynstr_section(image)?;
    let existing = image.dynamic.iter().position(|d| d.tag == dt::SONAME);
    if existing.is_none() {
        require_terminated(image)?;
    }
    let old = existing.map(|i| image.dynamic[i].val);
    let off = dynstr_set(
        image,
        dynstr_idx,
        old,
        &existing.into_iter().collect::<Vec<_>>(),
        name.as_bytes(),
    );
    match existing {
        Some(i) => image.dynamic[i].val = off,
        None => image.dynamic.insert(
            0,
            ir::DynEntry {
                tag: dt::SONAME,
                val: off,
            },
        ),
    }
    Ok(())
}

fn add_needed(image: &mut ElfImage<'_>, lib: &str) -> Result<()> {
    require_terminated(image)?;
    require_dynamic(image)?;
    let dynstr_idx = dynstr_section(image)?;
    let off = dynstr_append(image.section_data[dynstr_idx].to_mut(), lib.as_bytes());
    image.dynamic.insert(
        0,
        ir::DynEntry {
            tag: dt::NEEDED,
            val: off,
        },
    );
    Ok(())
}

fn remove_needed(image: &mut ElfImage<'_>, lib: &str) -> Result<()> {
    require_dynamic(image)?;
    let strtab = image.dynstr_checked()?;
    let targets: Vec<u64> = image
        .dynamic
        .iter()
        .filter(|d| d.tag == dt::NEEDED)
        .filter(|d| {
            image
                .dynstr_bytes(strtab, d.val)
                .is_ok_and(|name| name == lib.as_bytes())
        })
        .map(|d| d.val)
        .collect();
    image
        .dynamic
        .retain(|d| d.tag != dt::NEEDED || !targets.contains(&d.val));
    Ok(())
}

fn replace_needed(image: &mut ElfImage<'_>, old: &str, new: &str) -> Result<()> {
    require_dynamic(image)?;
    let dynstr_idx = dynstr_section(image)?;
    // Names compare as bytes, the way the loader compares them.
    let strtab = image.dynstr_checked()?;
    let naming_old = |off: u64| {
        image
            .dynstr_bytes(strtab, off)
            .is_ok_and(|n| n == old.as_bytes())
    };
    let needed: Vec<(usize, u64)> = image
        .dynamic
        .iter()
        .enumerate()
        .filter(|(_, d)| d.tag == dt::NEEDED && naming_old(d.val))
        .map(|(i, d)| (i, d.val))
        .collect();
    // The version-need records name the library each set of versions is
    // imported from separately from `DT_NEEDED`; the loader matches that name
    // against the objects it loaded, so a stale one breaks version lookup
    // (glibc aborts on it).
    // The version-need records are looked up by name too, so their file
    // names must be readable whether or not they match.
    let naming_verneed = |off: u32| -> Result<bool> {
        Ok(image.dynstr_bytes(strtab, u64::from(off))? == old.as_bytes())
    };
    let mut records: Vec<(usize, usize)> = Vec::new();
    if let Some(v) = verneed_section(image) {
        for off in verneed_records(&image.section_data[v], image.enc.endian) {
            let file = verneed_file(&image.section_data[v], image.enc.endian, off);
            if naming_verneed(file)? {
                records.push((v, off));
            }
        }
    }
    if needed.is_empty() && records.is_empty() {
        return Ok(());
    }
    // A name the old one ends with is already in the table: point into it,
    // a few bytes further (upstream's "libfoo.so" -> "foo.so" must not grow
    // the file). Anything else is appended once, for every reference.
    let into_old = old.ends_with(new);
    let delta = if into_old {
        (old.len() - new.len()) as u64
    } else {
        0
    };
    let appended =
        (!into_old).then(|| dynstr_append(image.section_data[dynstr_idx].to_mut(), new.as_bytes()));
    let new_off = |old_off: u64| appended.unwrap_or(old_off + delta);
    for &(i, old_off) in &needed {
        image.dynamic[i].val = new_off(old_off);
    }
    for (v, off) in records {
        let data = image.section_data[v].to_mut();
        let old_file = u64::from(image.enc.endian.read_u32(data, off + VN_FILE));
        let new_file = u32::try_from(new_off(old_file))
            .map_err(|_| Error::Parse(".dynstr exceeds 32-bit vn_file range".into()))?;
        image.enc.endian.write_u32(data, off + VN_FILE, new_file);
    }
    Ok(())
}

/// The `.gnu.version_r` section, found by type so a renamed section still
/// counts.
fn verneed_section(image: &ElfImage<'_>) -> Option<usize> {
    image
        .shdrs
        .iter()
        .position(|s| s.sh_type == sht::GNU_VERNEED)
}

/// Size of an `Elf_Verneed` record (`vn_version`, `vn_cnt`, `vn_file`, `vn_aux`,
/// `vn_next`), the same in both classes, and the offset of `vn_file` in it.
const VERNEED_LEN: usize = 16;
const VN_FILE: usize = 4;

/// Offsets of the `Elf_Verneed` records in `.gnu.version_r`: chained by
/// `vn_next` until a record whose `vn_next` is 0. A chain that runs out of the
/// section ends the walk, and so does a step that would not advance.
fn verneed_records(data: &[u8], e: ir::Endian) -> Vec<usize> {
    let mut offs = Vec::new();
    let mut off = 0;
    while let Some(rec) = data.get(off..off + VERNEED_LEN) {
        offs.push(off);
        let next = e.read_u32(rec, 12) as usize;
        if next < VERNEED_LEN {
            break;
        }
        off += next;
    }
    offs
}

/// `vn_file` of the record at `off`: an offset into `.dynstr`.
fn verneed_file(data: &[u8], e: ir::Endian, off: usize) -> u32 {
    e.read_u32(data, off + VN_FILE)
}

/// Set the `.gnu.version` entry to 1 (`VER_NDX_GLOBAL`) for every dynamic symbol
/// named `sym`. In-place: the versym array keeps its size.
fn clear_symbol_version(image: &mut ElfImage<'_>, sym: &str) -> Result<()> {
    const VER_NDX_GLOBAL: u16 = 1;
    let dynsym = image
        .find_section(".dynsym")
        .ok_or_else(|| Error::Missing("cannot find section .dynsym".into()))?;
    let dynstr = dynstr_section(image)?;
    let versym = image
        .find_section(".gnu.version")
        .ok_or_else(|| Error::Missing("cannot find section .gnu.version".into()))?;

    let e = image.enc.endian;
    let sym_size = if image.enc.class == ir::Class::Elf64 {
        24
    } else {
        16
    };
    let count = image.section_data[dynsym].len() / sym_size;
    if image.section_data[versym].len() < count * 2 {
        return Err(Error::Parse("versym smaller than dynsym".into()));
    }

    for i in 0..count {
        // st_name (u32) is the first field of both Elf32_Sym and Elf64_Sym.
        let st_name = e.read_u32(&image.section_data[dynsym], i * sym_size);
        if ir::cstr(&image.section_data[dynstr], u64::from(st_name)) == Some(sym) {
            e.write_u16(image.section_data[versym].to_mut(), i * 2, VER_NDX_GLOBAL);
        }
    }
    Ok(())
}

fn dyn_insert_front(image: &mut ElfImage<'_>, tag: i64, val: u64) {
    image.dynamic.insert(0, ir::DynEntry { tag, val });
}

fn no_default_lib(image: &mut ElfImage<'_>) -> Result<()> {
    require_terminated(image)?;
    require_dynamic(image)?;
    if !image.dynamic.iter().any(|d| d.tag == dt::FLAGS_1) {
        require_terminated(image)?;
    }
    match image.dynamic.iter_mut().find(|d| d.tag == dt::FLAGS_1) {
        Some(d) => d.val |= ir::df1::NODEFLIB,
        None => dyn_insert_front(image, dt::FLAGS_1, ir::df1::NODEFLIB),
    }
    Ok(())
}

fn add_debug_tag(image: &mut ElfImage<'_>) -> Result<()> {
    require_terminated(image)?;
    require_dynamic(image)?;
    if !image.dynamic.iter().any(|d| d.tag == dt::DEBUG) {
        require_terminated(image)?;
        dyn_insert_front(image, dt::DEBUG, 0);
    }
    Ok(())
}

fn set_os_abi(image: &mut ElfImage<'_>, name: &str) -> Result<()> {
    let abi = abi_code(name).ok_or_else(|| Error::Cli("unrecognized OS ABI".into()))?;
    image.ehdr.ident[7] = abi; // EI_OSABI; written verbatim by the codec
    image.ehdr.os_abi = abi;
    Ok(())
}

/// `EI_OSABI` code for a human name, or None if unrecognized.
fn abi_code(name: &str) -> Option<u8> {
    Some(match name.trim().to_ascii_lowercase().as_str() {
        "system v" | "system-v" | "sysv" => 0,
        "hp-ux" => 1,
        "netbsd" => 2,
        "linux" | "gnu" => 3,
        "gnu hurd" | "gnu-hurd" | "hurd" => 4,
        "solaris" => 6,
        "aix" => 7,
        "irix" => 8,
        "freebsd" => 9,
        "tru64" => 10,
        "openbsd" => 12,
        "openvms" => 13,
        _ => return None,
    })
}

/// Toggle `PF_X` on `PT_GNU_STACK`. When the segment is absent, reuse a spare
/// `PT_NULL` slot if there is one, else append a new entry (the layout engine
/// relocates the program header table to make room). `PT_GNU_STACK` carries no
/// file content, so a fresh entry needs no offset/address assignment.
fn modify_execstack(image: &mut ElfImage<'_>, set: bool) {
    if let Some(p) = image
        .phdrs
        .iter_mut()
        .find(|p| p.p_type == ir::pt::GNU_STACK)
    {
        p.flags = with_execstack(p.flags, set);
        return;
    }
    let new = ir::Phdr {
        p_type: ir::pt::GNU_STACK,
        flags: with_execstack(ir::pf::R | ir::pf::W, set),
        offset: 0,
        vaddr: 0,
        paddr: 0,
        filesz: 0,
        memsz: 0,
        align: 1,
    };
    match image.phdrs.iter_mut().find(|p| p.p_type == ir::pt::NULL) {
        Some(p) => *p = new,
        None => image.phdrs.push(new),
    }
}

/// The ops that add a dynamic entry write it at the `DT_NULL` that ends the
/// array; without one there is nowhere to write. The message is the
/// reference's: its write helper fails on such a file in these words, and
/// scripts match on them.
pub(crate) fn require_terminated(image: &ElfImage<'_>) -> Result<()> {
    if image.dynamic.last().is_some_and(|d| d.tag == dt::NULL) {
        return Ok(());
    }
    // An array that is empty because there is no dynamic section at all is
    // reported as that; one that is empty because the section holds nothing
    // (or holds entries but no terminator) is the write's failure.
    let has_section = image.shdrs.iter().any(|s| s.sh_type == sht::DYNAMIC)
        || image.phdrs.iter().any(|p| p.p_type == ir::pt::DYNAMIC);
    if image.dynamic.is_empty() && !has_section {
        Err(Error::Missing("no .dynamic section".into()))
    } else {
        Err(Error::Missing(
            "setSubstr: write extends past end of section".into(),
        ))
    }
}

/// One warning per symbol table entry that names a section without a name,
/// as the reference prints them when it rewrites the symbol tables: it
/// renumbers such entries by section name, and an unnamed one cannot be.
/// We never renumber, so nothing is skipped here; the file is still odd
/// enough to be told about. `tables` are the symbol tables in index order.
pub fn warn_unnamed_sections(image: &ElfImage<'_>) {
    for (i, shndx) in unnamed_section_refs(image) {
        eprintln!(
            "warning: symbol table entry refers to an unnamed section (index {shndx}), skipping"
        );
        let _ = i;
    }
}

/// `(symbol table, section)` for every symbol entry naming a section (by a
/// plain, non-reserved index) whose name is empty, in table then symbol order.
#[must_use]
pub fn unnamed_section_refs(image: &ElfImage<'_>) -> Vec<(usize, u32)> {
    let mut out = Vec::new();
    let ptr = if image.enc.class == ir::Class::Elf64 {
        24
    } else {
        16
    };
    for (t, s) in image.shdrs.iter().enumerate() {
        if !matches!(s.sh_type, sht::SYMTAB | sht::DYNSYM) {
            continue;
        }
        for rec in image.section_data[t].chunks_exact(ptr) {
            let shndx = u32::from(image.enc.endian.read_u16(rec, 6));
            if shndx == 0 || shndx >= 0xff00 || shndx as usize >= image.shdrs.len() {
                continue;
            }
            if image.section_name(shndx as usize) == Some("") {
                out.push((t, shndx));
            }
        }
    }
    out
}

pub(crate) fn require_dynamic(image: &ElfImage<'_>) -> Result<()> {
    if image.has_dynamic() {
        Ok(())
    } else {
        Err(Error::Missing("no .dynamic section".into()))
    }
}

/// Like [`require_dynamic`], satisfied by a `.dynamic` section or segment with
/// no entries in it (a `strip --only-keep-debug` file): reading works on
/// those, printing nothing, where editing has nothing to edit.
pub(crate) fn require_dynamic_section(image: &ElfImage<'_>) -> Result<()> {
    if image.has_dynamic()
        || image.shdrs.iter().any(|s| s.sh_type == sht::DYNAMIC)
        || image.phdrs.iter().any(|p| p.p_type == ir::pt::DYNAMIC)
    {
        Ok(())
    } else {
        Err(Error::Missing("no .dynamic section".into()))
    }
}

fn interpreter(image: &ElfImage<'_>) -> Result<String> {
    let bytes = match image.find_section(".interp") {
        Some(idx) => &image.section_data[idx],
        // Stripped section headers: fall back to PT_INTERP.
        None => image
            .interp_fallback
            .as_deref()
            .ok_or_else(|| Error::Missing("cannot find section .interp".into()))?,
    };
    // A path is a byte string too; shown as given when it is UTF-8.
    Ok(String::from_utf8_lossy(ir::cstr_bytes(bytes, 0).unwrap_or_default()).into_owned())
}

/// Value of the first `tag` dynamic entry resolved against `.dynstr`.
///
/// # Errors
/// The string table cannot be read as the reference reads it, or the entry
/// points past it.
fn dyn_string(image: &ElfImage<'_>, tag: i64) -> Result<Option<String>> {
    // The table is read first: a file whose table cannot be read is refused
    // whether or not it has the entry.
    let tab = image.dynstr_checked()?;
    let Some(entry) = image.dynamic.iter().find(|d| d.tag == tag) else {
        return Ok(None);
    };
    Ok(Some(image.dynstr_lossy(tab, entry.val)?.into_owned()))
}

/// The `DT_SONAME` of a shared object; `None` for other files and for shared
/// objects without dynamic entries.
///
/// # Errors
/// A shared object with a `.dynamic` whose string table cannot be read is an
/// error, as it is for the reference.
fn soname(image: &ElfImage<'_>) -> Result<Option<String>> {
    if image.ehdr.e_type != ir::et::DYN || require_dynamic_section(image).is_err() {
        return Ok(None);
    }
    Ok(dyn_string(image, dt::SONAME)?.filter(|s| !s.is_empty()))
}

/// The `DT_NEEDED` libraries, in order, each name looked up in the string
/// table as the reference looks names up, for display: the name's bytes as
/// given when they are UTF-8, each other byte as U+FFFD.
///
/// # Errors
/// The file has no dynamic entries, or a listed library's name is past the
/// end of a string table that cannot be read or does not end with a NUL.
pub fn needed(image: &ElfImage<'_>) -> Result<Vec<String>> {
    Ok(needed_bytes(image)?
        .into_iter()
        .map(|name| String::from_utf8_lossy(&name).into_owned())
        .collect())
}

/// The `DT_NEEDED` libraries as the file spells them: byte strings, since
/// the ELF format puts no encoding on them and the loader matches them byte
/// for byte. What the names are used for (a lookup, a note, a comparison)
/// takes these; what is shown takes [`needed`].
///
/// # Errors
/// As [`needed`].
pub fn needed_bytes(image: &ElfImage<'_>) -> Result<Vec<Vec<u8>>> {
    require_dynamic(image)?;
    let offsets: Vec<u64> = image
        .dynamic
        .iter()
        .take_while(|d| d.tag != dt::NULL)
        .filter(|d| d.tag == dt::NEEDED)
        .map(|d| d.val)
        .collect();
    if offsets.is_empty() {
        return Ok(Vec::new());
    }
    let tab = image.dynstr_checked()?;
    offsets
        .iter()
        .map(|&off| image.dynstr_bytes(tab, off).map(<[u8]>::to_vec))
        .collect()
}

/// Set or clear `PF_X`, leaving the other flag bits untouched.
fn with_execstack(flags: u32, set: bool) -> u32 {
    if set {
        flags | ir::pf::X
    } else {
        flags & !ir::pf::X
    }
}

fn execstack(image: &ElfImage<'_>) -> char {
    execstack_char(&image.phdrs)
}

fn execstack_char(phdrs: &[ir::Phdr]) -> char {
    match phdrs.iter().find(|p| p.p_type == ir::pt::GNU_STACK) {
        Some(p) if p.flags & ir::pf::X != 0 => 'X',
        Some(_) => '-',
        None => '?',
    }
}

fn os_abi_name(abi: u8) -> String {
    let name = match abi {
        0 => "System V",
        1 => "HP-UX",
        2 => "NetBSD",
        3 => "Linux",
        4 => "GNU Hurd",
        6 => "Solaris",
        7 => "AIX",
        8 => "IRIX",
        9 => "FreeBSD",
        10 => "Tru64",
        12 => "OpenBSD",
        13 => "OpenVMS",
        _ => return format!("0x{abi:02X}"),
    };
    name.to_owned()
}

#[cfg(test)]
mod tests {
    use super::{
        VN_FILE, abi_code, dynstr_set, execstack_char, os_abi_name, verneed_file, verneed_records,
        with_execstack,
    };
    use crate::ir::{self, ElfImage, Phdr, Shdr, pf, pt, sht};
    use std::borrow::Cow;

    /// Each ABI name maps to a distinct code, and that code names it back.
    #[test]
    fn os_abi_table_is_consistent() {
        let table = [
            ("sysv", 0u8, "System V"),
            ("hp-ux", 1, "HP-UX"),
            ("netbsd", 2, "NetBSD"),
            ("linux", 3, "Linux"),
            ("gnu-hurd", 4, "GNU Hurd"),
            ("solaris", 6, "Solaris"),
            ("aix", 7, "AIX"),
            ("irix", 8, "IRIX"),
            ("freebsd", 9, "FreeBSD"),
            ("tru64", 10, "Tru64"),
            ("openbsd", 12, "OpenBSD"),
            ("openvms", 13, "OpenVMS"),
        ];
        for (name, code, display) in table {
            assert_eq!(abi_code(name), Some(code), "code for {name}");
            assert_eq!(os_abi_name(code), display, "name for {code}");
        }
        assert_eq!(abi_code("nonesuch"), None);
        assert_eq!(os_abi_name(99), "0x63");
    }

    fn gnu_stack(flags: u32) -> Phdr {
        Phdr {
            p_type: pt::GNU_STACK,
            flags,
            offset: 0,
            vaddr: 0,
            paddr: 0,
            filesz: 0,
            memsz: 0,
            align: 1,
        }
    }

    #[test]
    fn execstack_char_reflects_pf_x() {
        assert_eq!(execstack_char(&[]), '?');
        assert_eq!(execstack_char(&[gnu_stack(pf::R | pf::W)]), '-');
        assert_eq!(execstack_char(&[gnu_stack(pf::R | pf::W | pf::X)]), 'X');
    }

    #[test]
    fn with_execstack_toggles_only_pf_x() {
        let rw = pf::R | pf::W;
        assert_eq!(with_execstack(rw, true), rw | pf::X);
        assert_eq!(with_execstack(rw, false), rw);
        // Setting is idempotent, and clearing preserves the other bits.
        assert_eq!(with_execstack(rw | pf::X, true), rw | pf::X);
        assert_eq!(with_execstack(rw | pf::X, false), rw);
    }

    /// A minimal image around a `.dynstr` of `strings` (NUL-separated, the
    /// table starting with an empty string): dynamic symbols whose names are
    /// the given `st_name` offsets, the given dynamic entries and, if `ver`
    /// is set, a `.gnu.version_r` holding the two records of [`verneed`].
    fn image_with(
        strings: &[&str],
        st_names: &[u32],
        dynamic: &[ir::DynEntry],
        ver: bool,
    ) -> ElfImage<'static> {
        let mut dynstr = vec![0u8];
        for s in strings {
            dynstr.extend(s.as_bytes());
            dynstr.push(0);
        }
        let mut dynsym = Vec::new();
        for &n in st_names {
            dynsym.extend(n.to_le_bytes());
            dynsym.extend([0u8; 20]);
        }
        let e = ir::Endian::Little;
        let mut shdrs = vec![
            Shdr {
                name: 0,
                sh_type: sht::STRTAB,
                flags: 0,
                addr: 0,
                offset: 0x100,
                size: dynstr.len() as u64,
                link: 0,
                info: 0,
                addralign: 1,
                entsize: 0,
            },
            Shdr {
                name: 0,
                sh_type: sht::DYNSYM,
                flags: 0,
                addr: 0,
                offset: 0x200,
                size: dynsym.len() as u64,
                link: 0,
                info: 0,
                addralign: 8,
                entsize: 24,
            },
        ];
        let mut data = vec![Cow::Owned(dynstr), Cow::Owned(dynsym)];
        if ver {
            let mut v = verneed(e);
            // The first record names offset 1 of the table.
            v[4..8].copy_from_slice(&1u32.to_le_bytes());
            shdrs.push(Shdr {
                name: 0,
                sh_type: sht::GNU_VERNEED,
                flags: 0,
                addr: 0,
                offset: 0x300,
                size: v.len() as u64,
                link: 0,
                info: 2,
                addralign: 4,
                entsize: 0,
            });
            data.push(Cow::Owned(v));
        }
        let ehdr = ir::Ehdr {
            e_type: 3,
            machine: 62,
            version: 1,
            entry: 0,
            phoff: 0,
            shoff: 0,
            flags: 0,
            ehsize: 64,
            phentsize: 56,
            shentsize: 64,
            shstrndx: 0,
            os_abi: 0,
            abi_version: 0,
            ident: [0; 16],
        };
        ElfImage {
            enc: ir::Encoding {
                class: ir::Class::Elf64,
                endian: e,
            },
            ehdr,
            phdrs: Vec::new(),
            shdrs,
            section_data: data,
            dynamic: dynamic.to_vec(),
            dynstr_fallback: None,
            interp_fallback: None,
            dead: Vec::new(),
        }
    }

    fn needed(off: u64) -> ir::DynEntry {
        ir::DynEntry {
            tag: crate::ir::dt::NEEDED,
            val: off,
        }
    }

    fn rpath(off: u64) -> ir::DynEntry {
        ir::DynEntry {
            tag: crate::ir::dt::RUNPATH,
            val: off,
        }
    }

    /// The reference's slot policy, observed on upstream's shared-rpath:
    /// an unshared string is replaced in place and padded with `X` when the
    /// new one fits, or `X`-filled with the new one appended when it does not;
    /// a string anything else names is left alone and the new one appended.
    #[test]
    fn dynstr_slots_follow_the_reference_policy() {
        use crate::ir::dt;
        // "abcdef" at 1 (6 bytes), "other" at 8.
        let strings = ["abcdef", "other"];
        let off = |img: &ElfImage<'_>| img.dynamic[0].val;
        let table = |img: &ElfImage<'_>| img.section_data[0].to_vec();

        let mut img = image_with(&strings, &[], &[rpath(1)], false);
        assert_eq!(dynstr_set(&mut img, 0, Some(1), &[0], b"xy"), 1);
        assert_eq!(table(&img), b"\0xy\0XXX\0other\0");

        let mut img = image_with(&strings, &[], &[rpath(1)], false);
        assert_eq!(dynstr_set(&mut img, 0, Some(1), &[0], b"abcdefgh"), 14);
        assert_eq!(table(&img), b"\0XXXXXX\0other\0abcdefgh\0");

        // Same length: no padding; same string: nothing at all.
        let mut img = image_with(&strings, &[], &[rpath(1)], false);
        assert_eq!(dynstr_set(&mut img, 0, Some(1), &[0], b"abcdef"), 1);
        assert_eq!(table(&img), b"\0abcdef\0other\0");
        let mut img = image_with(&strings, &[], &[rpath(1)], false);
        assert_eq!(dynstr_set(&mut img, 0, Some(1), &[0], b"uvwxyz"), 1);
        assert_eq!(table(&img), b"\0uvwxyz\0other\0");

        // Shared with a symbol, by name or from inside (a suffix pointer).
        for st_name in [1, 3] {
            let mut img = image_with(&strings, &[st_name], &[rpath(1)], false);
            assert_eq!(
                dynstr_set(&mut img, 0, Some(1), &[0], b"xy"),
                14,
                "st_name {st_name}"
            );
            assert_eq!(table(&img), b"\0abcdef\0other\0xy\0");
        }
        // Shared with another dynamic entry, unless that one is replaced too.
        let mut img = image_with(&strings, &[], &[rpath(1), needed(1)], false);
        assert_eq!(dynstr_set(&mut img, 0, Some(1), &[0], b"xy"), 14);
        let mut img = image_with(&strings, &[], &[rpath(1), needed(1)], false);
        assert_eq!(dynstr_set(&mut img, 0, Some(1), &[0, 1], b"xy"), 1);
        assert_eq!(table(&img), b"\0xy\0XXX\0other\0");
        // Shared with a version-need record's file name.
        let mut img = image_with(&strings, &[], &[rpath(1)], true);
        assert_eq!(dynstr_set(&mut img, 0, Some(1), &[0], b"xy"), 14);
        // Nothing to replace: appended.
        let mut img = image_with(&strings, &[], &[], false);
        assert_eq!(dynstr_set(&mut img, 0, None, &[], b"xy"), 14);
        // An offset past the table: appended rather than panicked.
        let mut img = image_with(&strings, &[], &[rpath(500)], false);
        assert_eq!(dynstr_set(&mut img, 0, Some(500), &[0], b"xy"), 14);
        let _ = (dt::NEEDED, off(&img));
    }

    /// Two version-need records, the first naming `libdep.so.0` at offset 1
    /// and the second `libc.so.6` at 13, each followed by one aux entry.
    fn verneed(e: ir::Endian) -> Vec<u8> {
        let mut v = Vec::new();
        for (file, next) in [(1u32, 32u32), (13, 0)] {
            let w16 = |x: u16, v: &mut Vec<u8>| {
                let mut b = [0u8; 2];
                e.write_u16(&mut b, 0, x);
                v.extend(b);
            };
            let w32 = |x: u32, v: &mut Vec<u8>| {
                let mut b = [0u8; 4];
                e.write_u32(&mut b, 0, x);
                v.extend(b);
            };
            w16(1, &mut v); // vn_version
            w16(1, &mut v); // vn_cnt
            w32(file, &mut v);
            w32(16, &mut v); // vn_aux
            w32(next, &mut v);
            w32(0x08a1_2f70, &mut v); // vna_hash
            w16(0, &mut v); // vna_flags
            w16(3, &mut v); // vna_other
            w32(23, &mut v); // vna_name -> LIBDEP_1.0
            w32(0, &mut v); // vna_next
        }
        v
    }

    /// Only the records naming the replaced library are repointed, in either
    /// byte order; a truncated section still yields its first record.
    #[test]
    fn verneed_records_follow_the_renamed_library() {
        // "renamed" sits at offset 34.
        let dynstr = b"\0libdep.so.0\0libc.so.6\0LIBDEP_1.0\0renamed\0";
        for e in [ir::Endian::Little, ir::Endian::Big] {
            let mut v = verneed(e);
            assert_eq!(verneed_records(&v, e), vec![0, 32]);
            let names = |d: &[u8]| -> Vec<&str> {
                verneed_records(d, e)
                    .into_iter()
                    .map(|off| ir::cstr(dynstr, u64::from(verneed_file(d, e, off))).unwrap())
                    .collect()
            };
            assert_eq!(names(&v), vec!["libdep.so.0", "libc.so.6"]);
            let matched: Vec<usize> = verneed_records(&v, e)
                .into_iter()
                .filter(|&off| {
                    ir::cstr(dynstr, u64::from(verneed_file(&v, e, off))) == Some("libdep.so.0")
                })
                .collect();
            assert_eq!(matched, vec![0]);
            for off in matched {
                e.write_u32(&mut v, off + VN_FILE, 34);
            }
            assert_eq!(names(&v), vec!["renamed", "libc.so.6"]);
            // A truncated section: the first record is still found, the walk
            // stops where the bytes end.
            let mut t = verneed(e);
            t.truncate(40);
            assert_eq!(verneed_records(&t, e), vec![0]);
            // A chain that does not advance stops the walk.
            let mut l = verneed(e);
            e.write_u32(&mut l, 12, 4);
            assert_eq!(verneed_records(&l, e), vec![0]);
        }
    }
}
