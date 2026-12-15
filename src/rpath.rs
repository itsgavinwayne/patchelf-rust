//! The rpath/runpath operations: read, set, add, remove and shrink. `DT_RUNPATH`
//! is preferred over the obsolete `DT_RPATH` unless --force-rpath is given.

use std::path::Path;

use crate::error::{Error, Result};
use crate::ir::{self, ElfImage, dt};
use crate::ops::{
    Modifiers, dynstr_section, dynstr_set, needed_bytes, require_dynamic, require_dynamic_section,
    require_terminated,
};

/// `DT_RUNPATH` takes precedence over the obsolete `DT_RPATH`. A `.dynamic`
/// without entries reads as an empty rpath, as the reference prints it.
/// For display: the bytes as given when they are UTF-8, each other byte as
/// U+FFFD ([`read_bytes`] has the bytes).
///
/// # Errors
/// Returns an error if the file has no `.dynamic` at all, or the rpath
/// entry points past the end of a string table that does not end with a NUL.
pub fn read(image: &ElfImage<'_>) -> Result<String> {
    Ok(String::from_utf8_lossy(&read_bytes(image)?).into_owned())
}

/// The run path as the file spells it: a byte string, since the ELF format
/// puts no encoding on it. Edits keep these bytes.
///
/// # Errors
/// As [`read`].
pub fn read_bytes(image: &ElfImage<'_>) -> Result<Vec<u8>> {
    require_dynamic_section(image)?;
    let Some(tab) = image.dynstr() else {
        return Ok(Vec::new());
    };
    if tab.last() != Some(&0) {
        return Err(Error::Parse("string table is not NUL-terminated".into()));
    }
    // The reference looks the needed libraries up along with the rpath, and
    // refuses a file whose names it cannot read (a .dynamic without entries
    // has none to read).
    if image.has_dynamic() {
        needed_bytes(image)?;
    }
    let get = |off: u64| image.dynstr_bytes(tab, off).map(<[u8]>::to_vec);
    let mut rpath = Vec::new();
    for d in &image.dynamic {
        match d.tag {
            dt::RUNPATH => return get(d.val),
            dt::RPATH => rpath = get(d.val)?,
            dt::NULL => break,
            _ => {}
        }
    }
    Ok(rpath)
}

/// Drop `DT_RPATH/DT_RUNPATH`. The trailing `DT_NULL` is retained, so the encoded
/// array only shrinks and the edit stays in place.
pub fn remove(image: &mut ElfImage<'_>) {
    image
        .dynamic
        .retain(|d| d.tag != dt::RPATH && d.tag != dt::RUNPATH);
}

/// Append `path` to the current rpath (colon-joined), then set it.
pub(crate) fn add(image: &mut ElfImage<'_>, path: &str, force: bool) -> Result<()> {
    let mut combined = read_bytes(image)?;
    if !combined.is_empty() {
        combined.push(b':');
    }
    combined.extend_from_slice(path.as_bytes());
    set(image, &combined, force)
}

/// Drop rpath directories that contain none of the needed libraries (matching
/// the binary's machine type), and any rejected by --allowed-rpath-prefixes.
/// Non-absolute entries such as $ORIGIN are always kept.
pub(crate) fn shrink(image: &mut ElfImage<'_>, mods: &Modifiers) -> Result<()> {
    let cur = read_bytes(image)?;
    if cur.is_empty() {
        return Ok(());
    }
    let needed = needed_bytes(image)?;
    let machine = image.ehdr.machine;
    // A directory is useful if it supplies a needed lib of the right machine
    // not yet found in an earlier directory.
    let mut found = vec![false; needed.len()];
    let keep = |dir: &[u8]| {
        let mut useful = false;
        for (j, lib) in needed.iter().enumerate() {
            let path = Path::new(os(dir)).join(os(lib));
            if !found[j] && elf_machine(&path) == Some(machine) {
                found[j] = true;
                useful = true;
            }
        }
        useful
    };
    let new = filter_dirs(&cur, &mods.allowed_rpath_prefixes, keep);
    set(image, &new, mods.force_rpath)
}

/// A byte string as an OS path piece, whatever its encoding.
fn os(bytes: &[u8]) -> &std::ffi::OsStr {
    std::os::unix::ffi::OsStrExt::from_bytes(bytes)
}

/// Split a byte string at `sep`, keeping empty pieces (as `str::split` does).
fn split(bytes: &[u8], sep: u8) -> impl Iterator<Item = &[u8]> {
    bytes.split(move |&b| b == sep)
}

/// Filter a colon-separated rpath: drop empty components, keep non-absolute
/// entries (e.g. $ORIGIN) verbatim, and keep an absolute entry only when it
/// passes the `allowed` prefixes (if any) and `keep` accepts it. Order is
/// preserved. Pure, so the splitting/prefix logic is property-tested below.
fn filter_dirs(cur: &[u8], allowed: &[String], mut keep: impl FnMut(&[u8]) -> bool) -> Vec<u8> {
    let mut out: Vec<&[u8]> = Vec::new();
    for dir in split(cur, b':').filter(|s| !s.is_empty()) {
        let allowed_ok =
            allowed.is_empty() || allowed.iter().any(|p| dir.starts_with(p.as_bytes()));
        if !dir.starts_with(b"/") || (allowed_ok && keep(dir)) {
            out.push(dir);
        }
    }
    out.join(&b':')
}

/// Read an ELF file's `e_machine`, or None if it isn't a readable ELF. Reads only
/// the leading header bytes so probing large shared libraries stays cheap.
fn elf_machine(path: &Path) -> Option<u16> {
    use std::io::Read;
    let mut head = [0u8; 20];
    std::fs::File::open(path).ok()?.read_exact(&mut head).ok()?;
    if &head[..4] != b"\x7fELF" {
        return None;
    }
    let m = [head[18], head[19]];
    Some(if head[5] == 1 {
        u16::from_le_bytes(m) // EI_DATA: 1 = little-endian
    } else {
        u16::from_be_bytes(m)
    })
}

/// Set `DT_RUNPATH` (or `DT_RPATH` when `force`). Reuses the existing string slot
/// when the new value fits, otherwise appends to .dynstr; adds the dynamic
/// entry when absent. Growth is resolved later by the layout engine.
pub(crate) fn set(image: &mut ElfImage<'_>, new: &[u8], force: bool) -> Result<()> {
    require_terminated(image)?;
    require_dynamic(image)?;
    // The reference checks the needed libraries' names before it rewrites
    // the dynamic section.
    needed_bytes(image)?;
    let dynstr_idx = dynstr_section(image)?;

    let existing: Vec<usize> = image
        .dynamic
        .iter()
        .take_while(|d| d.tag != dt::NULL)
        .enumerate()
        .filter(|(_, d)| d.tag == dt::RPATH || d.tag == dt::RUNPATH)
        .map(|(i, _)| i)
        .collect();

    // Match patchelf's tag policy: prefer DT_RUNPATH, unless --force-rpath.
    let has_runpath = existing
        .iter()
        .any(|&i| image.dynamic[i].tag == dt::RUNPATH);
    let convert_to = if force { dt::RPATH } else { dt::RUNPATH };
    let needs_convert = if force { has_runpath } else { !has_runpath };
    if needs_convert {
        for &i in &existing {
            image.dynamic[i].tag = convert_to;
        }
    }

    let old = existing.first().map(|&i| image.dynamic[i].val);
    let off = dynstr_set(image, dynstr_idx, old, &existing, new);
    if existing.is_empty() {
        image.dynamic.insert(
            0,
            ir::DynEntry {
                tag: convert_to,
                val: off,
            },
        );
    } else {
        for &i in &existing {
            image.dynamic[i].val = off;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::filter_dirs;
    use proptest::prelude::*;

    /// A colon-joined rpath of mixed empty / absolute / relative components,
    /// with one component in bytes that are not UTF-8.
    fn rpath() -> impl Strategy<Value = Vec<u8>> {
        let component = prop_oneof![
            Just(Vec::new()),
            Just(b"/opt/[a-z]{1,5}(/[a-z]{1,5})*".to_vec()),
            Just(b"lib\xff\xfe".to_vec()),
            Just(b"$ORIGIN".to_vec()),
        ];
        prop::collection::vec(component, 0..8).prop_map(|v| v.join(&b':'))
    }

    proptest! {
        /// With everything accepted, filtering only drops empty components,
        /// and the other bytes come through as they are.
        #[test]
        fn keeps_all_nonempty_when_accepted(cur in rpath()) {
            let got = filter_dirs(&cur, &[], |_| true);
            let want: Vec<&[u8]> = cur.split(|&b| b == b':').filter(|s| !s.is_empty()).collect();
            prop_assert_eq!(got, want.join(&b':'));
        }

        /// Rejecting every absolute dir leaves only the relative ones.
        #[test]
        fn drops_absolute_when_rejected(cur in rpath()) {
            let got = filter_dirs(&cur, &[], |_| false);
            prop_assert!(got.split(|&b| b == b':').all(|d| d.is_empty() || !d.starts_with(b"/")));
        }
    }
}
