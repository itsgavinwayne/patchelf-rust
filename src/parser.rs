//! Decode raw ELF bytes into [`ir::ElfImage`]. One of two places aware of
//! class/endianness; uses `object` raw structs so the Elf32/Elf64 field-reorder
//! and width differences stay in one audited spot.

use crate::codec;
use crate::error::{Error, Result};
use crate::ir::{Class, DynEntry, Ehdr, ElfImage, Encoding, Phdr, Shdr, dt, et, pt, sht, usize_at};

fn slice<'a>(data: &'a [u8], off: u64, len: u64, what: &str) -> Result<&'a [u8]> {
    let off = usize_at(off);
    // An offset or length past the address space is past the file as well.
    let end = off.checked_add(usize_at(len));
    data.get(off..end.unwrap_or(usize::MAX))
        .ok_or_else(|| Error::Parse(format!("{what} extends past file end")))
}

/// The section-name string table, as the reference reads it: `shstrndx` must
/// name a section (an escape was resolved already), its bytes must be in the
/// file, it must hold a string (a non-zero size) and end with a NUL, and every
/// section's `sh_name` must fall inside it. Checked whatever the operation,
/// as parsing needs the names to find anything.
fn check_section_names(data: &[u8], shdrs: &[Shdr], shstrndx: u32) -> Result<()> {
    if shdrs.is_empty() {
        return Ok(());
    }
    let names = usize_at(u64::from(shstrndx));
    let table = shdrs
        .get(names)
        .ok_or_else(|| Error::Parse("string table index out of bounds".into()))?;
    let size = usize_at(table.size);
    if size == 0 {
        return Err(Error::Parse("string table size is zero".into()));
    }
    let off = usize_at(table.offset);
    let end = off
        .checked_add(size)
        .ok_or_else(|| Error::Parse("data region extends past file end".into()))?;
    let bytes = data
        .get(off..end)
        .ok_or_else(|| Error::Parse("data region extends past file end".into()))?;
    if bytes.last() != Some(&0) {
        return Err(Error::Parse("string table is not zero terminated".into()));
    }
    if let Some((i, s)) = shdrs
        .iter()
        .enumerate()
        .find(|(_, s)| usize_at(u64::from(s.name)) >= size)
    {
        return Err(Error::Parse(format!(
            "section name offset out of bounds (section {i}: {})",
            s.name
        )));
    }
    Ok(())
}

/// Validate that a `count`-entry table of `size`-byte records fits at `off`,
/// returning its bytes. Bounding the span before allocating caps `count` to
/// the file size, so an attacker's huge header count cannot drive a giant
/// `Vec::with_capacity`.
fn table<'a>(data: &'a [u8], off: u64, count: u64, size: u64, what: &str) -> Result<&'a [u8]> {
    let len = count
        .checked_mul(size)
        .ok_or_else(|| Error::Parse(format!("{what}: count overflow")))?;
    // The reference's wording for a header table that does not fit.
    slice(data, off, len, what).map_err(|e| match e {
        Error::Parse(_) => Error::Parse(format!("{what} out of bounds")),
        other => other,
    })
}

/// Whether `data`'s header says it is an executable or a shared object (the
/// types patching is defined on), read from the header alone, before any
/// table: the reference refuses other types before it looks further.
///
/// # Errors
/// As [`codec::read_ehdr`]: the file has no ELF header.
pub fn is_executable_type(data: &[u8]) -> Result<bool> {
    let (ehdr, ..) = codec::read_ehdr(data)?;
    Ok(ehdr.e_type == et::EXEC || ehdr.e_type == et::DYN)
}

/// # Errors
/// Returns an error if `data` is not a well-formed ELF object.
pub fn parse(data: &[u8]) -> Result<ElfImage<'_>> {
    let (mut ehdr, enc, raw_phnum, raw_shnum) = codec::read_ehdr(data)?;
    let (phnum, shnum) = resolve_counts(data, enc, &mut ehdr, raw_phnum, raw_shnum)?;

    codec::check_phentsize(&ehdr, enc, phnum)?;
    let phsize = codec::phdr_size(enc.class) as u64;
    let phbytes = table(data, ehdr.phoff, phnum, phsize, "program header table")?;
    let mut phdrs = Vec::with_capacity(usize_at(phnum));
    for chunk in phbytes.chunks_exact(usize_at(phsize)) {
        phdrs.push(codec::read_phdr(enc, chunk)?);
    }

    codec::check_shentsize(&ehdr, enc)?;
    let shsize = codec::shdr_size(enc.class) as u64;
    let shbytes = table(data, ehdr.shoff, shnum, shsize, "section header table")?;
    let mut shdrs = Vec::with_capacity(usize_at(shnum));
    for chunk in shbytes.chunks_exact(usize_at(shsize)) {
        shdrs.push(codec::read_shdr(enc, chunk)?);
    }

    let names = usize_at(u64::from(ehdr.shstrndx));
    let mut section_data = Vec::with_capacity(shdrs.len());
    for (i, s) in shdrs.iter().enumerate() {
        if s.sh_type == sht::NOBITS || s.size == 0 {
            section_data.push(std::borrow::Cow::Borrowed(&[][..]));
            continue;
        }
        // The reference words an overlong section "data offset", the
        // section-name table "data region".
        let what = if i == names {
            "data region"
        } else {
            "data offset"
        };
        let bytes = slice(data, s.offset, s.size, what).map_err(|e| match e {
            Error::Parse(m) if i != names => Error::Parse(format!("section {i}: {m}")),
            other => other,
        })?;
        section_data.push(std::borrow::Cow::Borrowed(bytes));
    }
    check_section_names(data, &shdrs, ehdr.shstrndx)?;

    let dynamic = read_dynamic(data, enc, &shdrs, &phdrs)?;
    let dynstr_fallback = recover_dynstr(data, &phdrs, &shdrs, &dynamic);
    let interp_fallback = recover_interp(data, &phdrs);

    Ok(ElfImage {
        enc,
        ehdr,
        phdrs,
        shdrs,
        section_data,
        dynamic,
        dynstr_fallback,
        interp_fallback,
        dead: Vec::new(),
    })
}

/// Decode a dynamic array of `filesz` bytes starting at `off`, stopping at the
/// terminating `DT_NULL`.
fn read_dyn_array(data: &[u8], enc: Encoding, off: u64, filesz: u64) -> Result<Vec<DynEntry>> {
    let dsize = codec::dyn_size(enc.class) as u64;
    let bytes = slice(data, off, filesz - filesz % dsize, "dynamic")?;
    let mut out = Vec::new();
    for chunk in bytes.chunks_exact(usize_at(dsize)) {
        let entry = codec::read_dyn(enc, chunk)?;
        let done = entry.tag == 0; // DT_NULL terminates the array
        out.push(entry);
        if done {
            break;
        }
    }
    Ok(out)
}

/// When there is no `.dynstr` section (stripped section headers) but the
/// dynamic array is present, recover the string-table bytes by mapping
/// `DT_STRTAB`'s virtual address through the `PT_LOAD` segments.
fn recover_dynstr(
    data: &[u8],
    phdrs: &[Phdr],
    shdrs: &[Shdr],
    dynamic: &[DynEntry],
) -> Option<Vec<u8>> {
    let has_section = shdrs.iter().any(|s| s.sh_type == sht::DYNAMIC);
    if has_section || dynamic.is_empty() {
        return None;
    }
    let strtab = dynamic.iter().find(|d| d.tag == dt::STRTAB)?.val;
    let strsz = dynamic.iter().find(|d| d.tag == dt::STRSZ)?.val;
    let off = vaddr_to_off(phdrs, strtab)?;
    slice(data, off, strsz, "dynstr").ok().map(<[u8]>::to_vec)
}

/// Recover the interpreter path from `PT_INTERP`. `interpreter()` prefers the
/// `.interp` section when present and falls back to this for stripped binaries.
fn recover_interp(data: &[u8], phdrs: &[Phdr]) -> Option<Vec<u8>> {
    let p = phdrs.iter().find(|p| p.p_type == pt::INTERP)?;
    slice(data, p.offset, p.filesz, "interp")
        .ok()
        .map(<[u8]>::to_vec)
}

fn vaddr_to_off(phdrs: &[Phdr], vaddr: u64) -> Option<u64> {
    phdrs
        .iter()
        .filter(|p| p.p_type == pt::LOAD)
        .find(|p| vaddr >= p.vaddr && vaddr < p.vaddr.saturating_add(p.filesz))
        .map(|p| p.offset.saturating_add(vaddr - p.vaddr))
}

/// Resolve the `PN_XNUM` / `SHN_XINDEX` escapes. When the 16-bit header fields
/// can't hold the real counts, section 0's header carries them: `sh_info` for
/// program headers, `sh_size` for sections, `sh_link` for the name string table.
fn resolve_counts(
    data: &[u8],
    enc: Encoding,
    ehdr: &mut Ehdr,
    raw_phnum: u16,
    raw_shnum: u16,
) -> Result<(u64, u64)> {
    let needs_escape = raw_phnum == codec::PN_XNUM
        || raw_shnum == 0
        || ehdr.shstrndx == u32::from(codec::SHN_XINDEX);
    let sec0 = if ehdr.shoff != 0 && needs_escape {
        let shsize = codec::shdr_size(enc.class) as u64;
        Some(codec::read_shdr(
            enc,
            slice(data, ehdr.shoff, shsize, "section header table")?,
        )?)
    } else {
        None
    };

    // A count that only looks like the escape (section 0 does not carry a
    // real one) is read literally, and runs out of the file like the
    // reference reads it.
    let phnum = match &sec0 {
        Some(s) if raw_phnum == codec::PN_XNUM && s.info != 0 => u64::from(s.info),
        _ => u64::from(raw_phnum),
    };
    // e_shnum == 0 with a section table present means the count is in sh_size.
    let shnum = match (raw_shnum, &sec0) {
        (0, Some(s)) => s.size,
        _ => u64::from(raw_shnum),
    };
    // The escape's target is taken as it is: an index that names no section
    // is refused with the plain ones, by the section-name check. One that
    // points at the null section is no escape at all but a plain 0xffff,
    // which the reference reads as an index out of range.
    if ehdr.shstrndx == u32::from(codec::SHN_XINDEX)
        && let Some(s) = &sec0
    {
        ehdr.shstrndx = if s.link == 0 { u32::MAX } else { s.link };
    }
    Ok((phnum, shnum))
}

fn read_dynamic(
    data: &[u8],
    enc: Encoding,
    shdrs: &[Shdr],
    phdrs: &[Phdr],
) -> Result<Vec<DynEntry>> {
    // `strip --only-keep-debug` keeps the section header but turns it into
    // SHT_NOBITS: there are no entries to read, and the file still parses.
    if let Some(dyn_sh) = shdrs.iter().find(|s| s.sh_type == sht::DYNAMIC) {
        // The reference wants the array at a pointer-sized offset, whatever
        // `sh_addralign` says, and refuses the file otherwise.
        let ptr = if enc.class == Class::Elf64 { 8 } else { 4 };
        if dyn_sh.offset % ptr != 0 {
            return Err(Error::Parse(
                "section content is not naturally aligned".into(),
            ));
        }
        // A size that is not a whole number of entries: the whole entries
        // are read and the odd tail left alone, as the reference does.
        return read_dyn_array(data, enc, dyn_sh.offset, dyn_sh.size);
    }
    // Stripped section headers: fall back to the PT_DYNAMIC segment (which a
    // debug file carries with no bytes).
    if let Some(p) = phdrs
        .iter()
        .find(|p| p.p_type == pt::DYNAMIC && p.filesz != 0)
    {
        return read_dyn_array(data, enc, p.offset, p.filesz);
    }
    Ok(Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression: a `PT_LOAD` with vaddr near `u64::MAX` overflowed the
    /// `vaddr + filesz` range check while recovering .dynstr from segments.
    #[test]
    fn vaddr_to_off_handles_address_overflow() {
        let huge = u64::MAX - 0xff;
        let load = Phdr {
            p_type: pt::LOAD,
            flags: 0,
            offset: 0x1000,
            vaddr: huge,
            paddr: 0,
            filesz: 0x1000,
            memsz: 0x1000,
            align: 1,
        };
        // The requested vaddr falls inside the segment, forcing the upper-bound
        // check that used to overflow. It must return, not panic.
        assert_eq!(vaddr_to_off(&[load], huge), Some(0x1000));
    }
}
