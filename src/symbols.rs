//! Rename dynamic symbols, rebuilding the structures that index them by name
//! or position: the GNU and `SysV` hash tables, the `.gnu.version` array and the
//! symbol indices held in relocation entries. Mirrors patchelf's
//! `renameDynamicSymbols`/`rebuildGnuHashTable`/`rebuildHashTable`.
//!
//! All edits are in place except `.dynstr`, which grows by the appended names;
//! the layout engine assigns its new offset afterwards.

use std::collections::BTreeMap;

use crate::error::{Error, Result};
use crate::ir::{Class, ElfImage, Endian, sht, usize_at};

fn enc(big: bool) -> Endian {
    if big { Endian::Big } else { Endian::Little }
}

fn rd_u32(big: bool, b: &[u8], o: usize) -> u32 {
    enc(big).read_u32(b, o)
}

fn wr_u32(big: bool, b: &mut [u8], o: usize, v: u32) {
    enc(big).write_u32(b, o, v);
}

fn rd_uptr(big: bool, elf64: bool, b: &[u8], o: usize) -> u64 {
    if elf64 {
        enc(big).read_u64(b, o)
    } else {
        u64::from(enc(big).read_u32(b, o))
    }
}

fn wr_uptr(big: bool, elf64: bool, b: &mut [u8], o: usize, v: u64) {
    if elf64 {
        enc(big).write_u64(b, o, v);
    } else {
        // ELF32 stores a 32-bit word here; `v` is an address or bloom word that
        // fits by construction, so the narrowing is intentional.
        #[allow(clippy::cast_possible_truncation)]
        enc(big).write_u32(b, o, v as u32);
    }
}

fn gnu_hash(name: &[u8]) -> u32 {
    let mut h = 5381u32;
    for &c in name {
        h = h.wrapping_mul(33).wrapping_add(u32::from(c));
    }
    h
}

fn sysv_hash(name: &[u8]) -> u32 {
    let mut h = 0u32;
    for &c in name {
        h = (h << 4).wrapping_add(u32::from(c));
        let g = h & 0xf000_0000;
        if g != 0 {
            h ^= g >> 24;
        }
        h &= !g;
    }
    h
}

/// Items below this length are left to the final insertion sort.
const SORT_THRESHOLD: usize = 16;

/// Permutation that sorts `0..n` by `less` (a strict order on the items) the
/// way the reference's symbol reorder does: an introsort whose equal keys end
/// up in an order set by its partitioning, not by the input. Any grouping by
/// bucket satisfies the loader, but reproducing it makes the hash tables come
/// out byte-identical to the reference's, which is what the differential test
/// compares. Returns `order` with `order[new_position] == old_position`.
///
/// The model was fitted to the reference binary's output (the `.dynsym` order
/// it produces for known inputs; the checked vectors below are from that);
/// no code of the reference or of the C++ standard library it links was
/// read for it, and nothing here is named after theirs.
///
/// Quicksort down to [`SORT_THRESHOLD`] items, pivot = the median of the
/// second, middle and last item moved to the front, depth-limited to
/// `2 * log2(n)` with a heapsort fallback; then an insertion sort (guarded
/// over the first [`SORT_THRESHOLD`] items, unguarded after). The fallback only
/// runs on inputs that defeat that quicksort, which a real hash table's bucket
/// numbers never do; it is a plain heapsort here.
fn reference_order(n: usize, less: impl Fn(usize, usize) -> bool) -> Vec<usize> {
    Orderer {
        idx: (0..n).collect(),
        less,
    }
    .run()
}

struct Orderer<F: Fn(usize, usize) -> bool> {
    idx: Vec<usize>,
    less: F,
}

impl<F: Fn(usize, usize) -> bool> Orderer<F> {
    fn run(mut self) -> Vec<usize> {
        let n = self.idx.len();
        if n > 0 {
            let depth = 2 * usize::try_from(n.ilog2()).unwrap_or(usize::MAX);
            self.quicksort_loop(0, n, depth);
            self.final_insertion_sort(0, n);
        }
        self.idx
    }

    /// Compare the items now at positions `a` and `b`.
    fn before(&self, a: usize, b: usize) -> bool {
        (self.less)(self.idx[a], self.idx[b])
    }

    fn swap(&mut self, a: usize, b: usize) {
        self.idx.swap(a, b);
    }

    fn quicksort_loop(&mut self, first: usize, mut last: usize, mut depth: usize) {
        while last - first > SORT_THRESHOLD {
            if depth == 0 {
                self.heap_sort(first, last);
                return;
            }
            depth -= 1;
            let cut = self.partition_pivot(first, last);
            self.quicksort_loop(cut, last, depth);
            last = cut;
        }
    }

    /// Move the median of `first + 1`, the middle and `last - 1` to `first`
    /// (the pivot), then partition `(first, last)` around it; returns the
    /// first position of the upper part.
    fn partition_pivot(&mut self, first: usize, last: usize) -> usize {
        let mid = first + (last - first) / 2;
        let (a, b, c) = (first + 1, mid, last - 1);
        if self.before(a, b) {
            if self.before(b, c) {
                self.swap(first, b);
            } else if self.before(a, c) {
                self.swap(first, c);
            } else {
                self.swap(first, a);
            }
        } else if self.before(a, c) {
            self.swap(first, a);
        } else if self.before(b, c) {
            self.swap(first, c);
        } else {
            self.swap(first, b);
        }
        let (mut left, mut right) = (first + 1, last);
        loop {
            while self.before(left, first) {
                left += 1;
            }
            right -= 1;
            while self.before(first, right) {
                right -= 1;
            }
            if left >= right {
                return left;
            }
            self.swap(left, right);
            left += 1;
        }
    }

    /// Heapsort of `[first, last)`, in place.
    fn heap_sort(&mut self, first: usize, last: usize) {
        let len = last - first;
        let sift = |this: &mut Self, mut root: usize, end: usize| {
            loop {
                let mut child = 2 * root + 1;
                if child >= end {
                    return;
                }
                if child + 1 < end && this.before(first + child, first + child + 1) {
                    child += 1;
                }
                if this.before(first + root, first + child) {
                    this.swap(first + root, first + child);
                    root = child;
                } else {
                    return;
                }
            }
        };
        for root in (0..len / 2).rev() {
            sift(self, root, len);
        }
        for end in (1..len).rev() {
            self.swap(first, first + end);
            sift(self, 0, end);
        }
    }

    /// Insert the item at `last` into the sorted run ending at `last`, which
    /// has an item below it that compares no greater (so the scan stops).
    fn linear_insert(&mut self, mut last: usize) {
        let val = self.idx[last];
        while last > 0 && (self.less)(val, self.idx[last - 1]) {
            self.idx[last] = self.idx[last - 1];
            last -= 1;
        }
        self.idx[last] = val;
    }

    fn insertion_sort(&mut self, first: usize, last: usize) {
        for i in first + 1..last {
            if self.before(i, first) {
                // Smaller than everything so far: move it to the front.
                self.idx[first..=i].rotate_right(1);
            } else {
                self.linear_insert(i);
            }
        }
    }

    fn final_insertion_sort(&mut self, first: usize, last: usize) {
        if last - first > SORT_THRESHOLD {
            self.insertion_sort(first, first + SORT_THRESHOLD);
            for i in first + SORT_THRESHOLD..last {
                self.linear_insert(i);
            }
        } else {
            self.insertion_sort(first, last);
        }
    }
}

/// Name bytes of dynamic symbol `i`, borrowed from `.dynstr`. The hashes work
/// on bytes, so no UTF-8 check or copy.
fn sym_name<'a>(
    image: &'a ElfImage<'_>,
    dynsym: usize,
    dynstr: usize,
    symsize: usize,
    i: usize,
) -> &'a [u8] {
    let big = image.enc.endian == Endian::Big;
    let st_name = rd_u32(big, &image.section_data[dynsym], i * symsize) as usize;
    let tab = &image.section_data[dynstr];
    let rest = tab.get(st_name..).unwrap_or(&[]);
    let end = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
    &rest[..end]
}

/// Rewrite dynamic symbol names per `remap`. `pub` so the fuzz harness can
/// drive the rename path directly.
///
/// # Errors
/// Fails if the symbol or string tables cannot be rewritten.
pub fn rename_dynamic_symbols(
    image: &mut ElfImage<'_>,
    remap: &BTreeMap<String, String>,
) -> Result<()> {
    let big = image.enc.endian == Endian::Big;
    let elf64 = image.enc.class == Class::Elf64;
    let symsize = if elf64 { 24 } else { 16 };

    let dynsym = image
        .find_section(".dynsym")
        .ok_or_else(|| Error::Missing("cannot find section .dynsym".into()))?;
    let dynstr = image
        .find_section(".dynstr")
        .ok_or_else(|| Error::Missing("cannot find section .dynstr".into()))?;
    let nsyms = image.section_data[dynsym].len() / symsize;

    // Collect renames first to avoid aliasing the two section buffers, then
    // append the new names to .dynstr and repoint st_name.
    let mut renames: Vec<(usize, String)> = Vec::new();
    for i in 0..nsyms {
        let name = sym_name(image, dynsym, dynstr, symsize, i);
        if let Ok(s) = std::str::from_utf8(name)
            && let Some(new) = remap.get(s)
        {
            renames.push((i, new.clone()));
        }
    }
    if renames.is_empty() {
        return Ok(());
    }
    for (i, new) in &renames {
        let off = u32::try_from(image.section_data[dynstr].len())
            .map_err(|_| Error::Parse(".dynstr exceeds 32-bit st_name range".into()))?;
        image.section_data[dynstr]
            .to_mut()
            .extend_from_slice(new.as_bytes());
        image.section_data[dynstr].to_mut().push(0);
        wr_u32(big, image.section_data[dynsym].to_mut(), i * symsize, off);
    }

    // Read every name once and derive both hashes; the two tables would
    // otherwise walk the whole symbol table separately.
    let (gnu_hashes, sysv_hashes) = symbol_hashes(image, dynsym, dynstr, symsize, nsyms);
    let reorder = rebuild_gnu_hash(image, &gnu_hashes, nsyms)?;
    rebuild_sysv_hash(image, &sysv_hashes, nsyms, reorder.as_ref())?;
    Ok(())
}

/// GNU and `SysV` hashes of every dynamic symbol, indexed by symbol position, in
/// the pre-reorder order. Computed in a single pass over `.dynstr`.
fn symbol_hashes(
    image: &ElfImage<'_>,
    dynsym: usize,
    dynstr: usize,
    symsize: usize,
    nsyms: usize,
) -> (Vec<u32>, Vec<u32>) {
    let mut gnu = vec![0u32; nsyms];
    let mut sysv = vec![0u32; nsyms];
    for i in 0..nsyms {
        let name = sym_name(image, dynsym, dynstr, symsize, i);
        gnu[i] = gnu_hash(name);
        sysv[i] = sysv_hash(name);
    }
    (gnu, sysv)
}

/// How `rebuild_gnu_hash` permuted the hashed symbols, so the `SysV` table can find
/// each symbol's pre-reorder hash without re-reading names: `new2old[k]` is the
/// old position (relative to `symndx`) of the symbol now at new position `k`.
struct Reorder {
    symndx: usize,
    new2old: Vec<usize>,
}

/// A hashed symbol's GNU hash, target bucket, and pre-sort position.
#[derive(Clone, Copy)]
struct Entry {
    hash: u32,
    bucket: usize,
    old_pos: usize,
}

/// Reorder the hashed symbols by bucket (a GNU hash invariant), remap every
/// structure that referenced them by index, then refill the bloom filter,
/// buckets and chain.
fn rebuild_gnu_hash(
    image: &mut ElfImage<'_>,
    gnu_hashes: &[u32],
    nsyms: usize,
) -> Result<Option<Reorder>> {
    let symsize = if image.enc.class == Class::Elf64 {
        24
    } else {
        16
    };
    let dynsym = image.find_section(".dynsym").unwrap();
    let Some(gh) = image.find_section(".gnu.hash") else {
        return Ok(None);
    };
    let big = image.enc.endian == Endian::Big;
    let elf64 = image.enc.class == Class::Elf64;
    let word = if elf64 { 8 } else { 4 };
    let wordbits: u32 = if elf64 { 64 } else { 32 };

    let data = &image.section_data[gh];
    if data.len() < 16 {
        return Err(Error::Parse(".gnu.hash too small".into()));
    }
    let num_buckets = rd_u32(big, data, 0) as usize;
    let symndx = rd_u32(big, data, 4) as usize;
    let maskwords = rd_u32(big, data, 8) as usize;
    let shift2 = rd_u32(big, data, 12);
    let bloom_off = 16;
    let buckets_off = bloom_off + maskwords * word;
    let table_off = buckets_off + num_buckets * 4;
    // The header must describe the arrays the section holds; a bucket count
    // of zero or counts running past the section are a corrupt table, which
    // the reference refuses to rebuild with these words.
    if num_buckets == 0 || table_off > data.len() {
        return Err(Error::Parse(".gnu.hash table header out of range".into()));
    }
    // The chain array, one word per hashed symbol, is the table's own count
    // of them. GNU ld emits a table with a symndx but no chain for an
    // executable that exports nothing; its symbols are then all unhashed.
    let chain_words = (data.len() - table_off) / 4;
    let count = nsyms.saturating_sub(symndx).min(chain_words);
    if count == 0 {
        return Ok(None);
    }

    let entries: Vec<Entry> = (0..count)
        .map(|old_pos| {
            let hash = gnu_hashes[symndx + old_pos];
            Entry {
                hash,
                bucket: hash as usize % num_buckets,
                old_pos,
            }
        })
        .collect();
    // A GNU hash table requires the hashed symbols grouped by bucket. The
    // order among equals follows the reference (see `reference_order`).
    let order = reference_order(count, |a, b| entries[a].bucket < entries[b].bucket);
    let entries: Vec<Entry> = order.iter().map(|&old| entries[old]).collect();

    let mut old2new = vec![0usize; count];
    let mut new2old = vec![0usize; count];
    for (new_i, e) in entries.iter().enumerate() {
        old2new[e.old_pos] = new_i;
        new2old[new_i] = e.old_pos;
    }

    reorder_records(
        image.section_data[dynsym].to_mut(),
        symndx * symsize,
        symsize,
        &old2new,
    );
    if let Some(ver) = image.find_section(".gnu.version") {
        reorder_records(image.section_data[ver].to_mut(), symndx * 2, 2, &old2new);
    }
    remap_reloc_symbols(image, symndx, &old2new);

    // Refill bloom filter, buckets and chain in the new order.
    let data = image.section_data[gh].to_mut();
    for b in &mut data[bloom_off..buckets_off] {
        *b = 0;
    }
    for e in &entries {
        let idx = (e.hash / wordbits) as usize % maskwords;
        let o = bloom_off + idx * word;
        let mut v = rd_uptr(big, elf64, data, o);
        v |= 1u64 << (e.hash % wordbits);
        v |= 1u64 << ((e.hash >> shift2) % wordbits);
        wr_uptr(big, elf64, data, o, v);
    }
    for b in &mut data[buckets_off..table_off] {
        *b = 0;
    }
    // First symbol of each bucket; later symbols chain from it.
    for (new_i, e) in entries.iter().enumerate() {
        let o = buckets_off + e.bucket * 4;
        if rd_u32(big, data, o) == 0 {
            let v = u32::try_from(new_i + symndx)
                .map_err(|_| Error::Parse("symbol index exceeds 32 bits".into()))?;
            wr_u32(big, data, o, v);
        }
    }
    // Chain word per symbol: low bit set marks the last entry in a bucket.
    for (new_i, e) in entries.iter().enumerate() {
        let last = new_i + 1 == count || entries[new_i + 1].bucket != e.bucket;
        let v = if last { e.hash | 1 } else { e.hash & !1 };
        wr_u32(big, data, table_off + new_i * 4, v);
    }
    Ok(Some(Reorder { symndx, new2old }))
}

fn rebuild_sysv_hash(
    image: &mut ElfImage<'_>,
    sysv_hashes: &[u32],
    nsyms: usize,
    reorder: Option<&Reorder>,
) -> Result<()> {
    let Some(hash) = image.find_section(".hash") else {
        return Ok(());
    };
    let big = image.enc.endian == Endian::Big;
    let data = &image.section_data[hash];
    if data.len() < 8 {
        return Ok(());
    }
    let num_buckets_u32 = rd_u32(big, data, 0);
    let num_buckets = num_buckets_u32 as usize;
    let nchain = rd_u32(big, data, 4) as usize;
    if num_buckets == 0 || 8 + (num_buckets + nchain) * 4 > data.len() {
        return Ok(());
    }
    let buckets_off = 8;
    let chain_off = buckets_off + num_buckets * 4;
    let first = nsyms - nchain;

    // The GNU reorder permuted symbols in [symndx, nsyms); map each new slot
    // back to its old one to reuse the pre-reorder hash.
    let old_index = |new: usize| match reorder {
        Some(r) if new >= r.symndx => r.symndx + r.new2old[new - r.symndx],
        _ => new,
    };
    let names: Vec<u32> = (first..nsyms)
        .map(|i| sysv_hashes[old_index(i)] % num_buckets_u32)
        .collect();
    let data = image.section_data[hash].to_mut();
    for b in &mut data[buckets_off..buckets_off + (num_buckets + nchain) * 4] {
        *b = 0;
    }
    for (i, &bucket) in names.iter().enumerate() {
        let bo = buckets_off + bucket as usize * 4;
        let prev = rd_u32(big, data, bo);
        wr_u32(big, data, chain_off + i * 4, prev);
        let v =
            u32::try_from(i).map_err(|_| Error::Parse("symbol index exceeds 32 bits".into()))?;
        wr_u32(big, data, bo, v);
    }
    Ok(())
}

/// Move fixed-stride records in `data[base..]` so record at old position p ends
/// up at `old2new[p]`.
fn reorder_records(data: &mut [u8], base: usize, stride: usize, old2new: &[usize]) {
    let region = data[base..base + old2new.len() * stride].to_vec();
    for (old, &new) in old2new.iter().enumerate() {
        let src = &region[old * stride..(old + 1) * stride];
        data[base + new * stride..base + (new + 1) * stride].copy_from_slice(src);
    }
}

/// Rewrite relocation symbol indices after the symbol table was reordered.
fn remap_reloc_symbols(image: &mut ElfImage<'_>, symndx: usize, old2new: &[usize]) {
    let big = image.enc.endian == Endian::Big;
    let elf64 = image.enc.class == Class::Elf64;
    let ptr = if elf64 { 8 } else { 4 };
    let info_off = ptr; // r_info follows r_offset
    let remap = |old: usize| -> usize {
        if old >= symndx {
            old2new[old - symndx] + symndx
        } else {
            old
        }
    };
    for i in 0..image.shdrs.len() {
        let stride = match (image.shdrs[i].sh_type, elf64) {
            (sht::RELA, true) => 24,
            (sht::RELA, false) => 12,
            (sht::REL, true) => 16,
            (sht::REL, false) => 8,
            _ => continue,
        };
        let data = image.section_data[i].to_mut();
        for r in 0..data.len() / stride {
            let o = r * stride + info_off;
            let info = rd_uptr(big, elf64, data, o);
            let (sym_shift, sym_mask) = if elf64 {
                (32, 0xffff_ffffu64)
            } else {
                (8, 0xff)
            };
            let old = usize_at(info >> sym_shift);
            let new = remap(old);
            if new != old {
                wr_uptr(
                    big,
                    elf64,
                    data,
                    o,
                    (info & sym_mask) | ((new as u64) << sym_shift),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{gnu_hash, reference_order};
    use proptest::prelude::*;

    /// Keys and the permutation the reference produces for them, from the
    /// model in `report/exp/p2a_sort_order.py` that reproduces the reference
    /// binary's `.dynsym` order for a 2000-symbol library exactly.
    #[test]
    fn reference_order_matches_the_checked_vectors() {
        // 100 items with keys in 0..7.
        let keys: Vec<u32> = [
            1, 2, 0, 2, 0, 5, 5, 6, 3, 6, 6, 2, 1, 3, 6, 0, 4, 0, 2, 6, 3, 5, 5, 6, 3, 0, 3, 1, 3,
            4, 3, 3, 2, 0, 3, 4, 6, 2, 5, 2, 4, 6, 6, 5, 5, 5, 2, 6, 3, 6, 6, 1, 6, 6, 5, 6, 6, 2,
            3, 1, 0, 5, 2, 6, 3, 1, 5, 6, 3, 4, 1, 1, 5, 4, 6, 5, 5, 0, 2, 1, 5, 0, 1, 3, 1, 6, 6,
            4, 1, 4, 0, 2, 1, 3, 3, 4, 2, 0, 6, 6,
        ]
        .to_vec();
        let want: Vec<usize> = [
            77, 17, 81, 15, 90, 60, 97, 25, 4, 2, 33, 65, 92, 84, 70, 71, 27, 82, 12, 88, 51, 0,
            59, 79, 46, 62, 91, 39, 57, 37, 1, 32, 3, 78, 11, 96, 18, 30, 58, 8, 13, 48, 83, 64,
            20, 94, 24, 26, 28, 93, 68, 34, 31, 73, 69, 40, 87, 89, 16, 95, 35, 29, 80, 5, 6, 76,
            75, 72, 21, 22, 38, 66, 43, 44, 45, 61, 54, 99, 98, 86, 85, 47, 7, 9, 10, 14, 19, 23,
            36, 41, 42, 74, 49, 50, 52, 53, 55, 56, 63, 67,
        ]
        .to_vec();
        assert_eq!(
            reference_order(keys.len(), |a, b| keys[a] < keys[b]),
            want,
            "100 items"
        );

        // 50 items over three keys: the partitioning interleaves them.
        let keys: Vec<u32> = (0u32..50).map(|i| (i * i) % 3).collect();
        let want: Vec<usize> = [
            15, 30, 27, 33, 0, 24, 21, 36, 18, 39, 12, 42, 48, 9, 3, 45, 6, 49, 31, 32, 47, 46, 34,
            35, 37, 44, 38, 25, 40, 41, 43, 14, 1, 2, 4, 5, 7, 8, 10, 11, 13, 29, 16, 17, 19, 20,
            22, 23, 26, 28,
        ]
        .to_vec();
        assert_eq!(
            reference_order(keys.len(), |a, b| keys[a] < keys[b]),
            want,
            "50 items"
        );

        // Just over the threshold: one partitioning pass, then insertion sort.
        let keys: Vec<u32> = (0u32..17).map(|i| (i * 7919 + 13) % 5).collect();
        let want: Vec<usize> = [13, 3, 8, 2, 12, 7, 16, 11, 6, 1, 10, 5, 15, 0, 9, 4, 14].to_vec();
        assert_eq!(
            reference_order(keys.len(), |a, b| keys[a] < keys[b]),
            want,
            "17 items"
        );

        // Up to the threshold it is a plain, stable insertion sort.
        let keys: Vec<u32> = (0u32..16).map(|i| i % 3).collect();
        let mut want: Vec<usize> = (0..16).collect();
        want.sort_by_key(|&i| keys[i]);
        assert_eq!(reference_order(16, |a, b| keys[a] < keys[b]), want);
        assert_eq!(reference_order(0, |_, _| false), Vec::<usize>::new());
        assert_eq!(reference_order(1, |_, _| false), vec![0]);
    }

    proptest! {
        /// Whatever the partitioning does to equal keys, the result is a
        /// permutation of the input grouped by key, for any keys and size.
        #[test]
        fn reference_order_sorts_and_permutes(n in 0usize..400, seed in 0u64..u64::MAX) {
            let mut s = seed | 1;
            let keys: Vec<u32> = (0..n)
                .map(|_| {
                    s = s.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                    ((s >> 33) as u32) % 11
                })
                .collect();
            let order = reference_order(n, |a, b| keys[a] < keys[b]);
            prop_assert_eq!(order.len(), n);
            let mut seen = vec![false; n];
            for &i in &order {
                prop_assert!(!seen[i], "item {i} appears twice");
                seen[i] = true;
            }
            for w in order.windows(2) {
                prop_assert!(keys[w[0]] <= keys[w[1]], "not grouped by key");
            }
        }

        /// The hash the order is built on is the GNU one.
        #[test]
        fn gnu_hash_is_djb2(name in "[a-zA-Z_][a-zA-Z_0-9]{0,20}") {
            let mut h = 5381u32;
            for &c in name.as_bytes() {
                h = h.wrapping_mul(33).wrapping_add(u32::from(c));
            }
            prop_assert_eq!(gnu_hash(name.as_bytes()), h);
        }
    }
}
