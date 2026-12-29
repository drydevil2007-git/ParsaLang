//! Milestone 25: the kernel dynamic linker half of the Linux
//! profile — ELF object parsing (PT_DYNAMIC, dynamic symbols),
//! DT_NEEDED library search in ramfs, cross-object symbol
//! resolution and relocation application. elf.rs owns mapping,
//! TLS block layout, the constructor/IFUNC trampoline, the
//! initial stack and syscall translation; this module is the
//! pure "ld.so brain" it calls. See elf.rs module docs for the
//! design and its honest limits vs a real ld-linux/musl.

use crate::*;
use crate::elf::{rd16, rd32, rd64, read_as, write_as};

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Clone)]
pub(crate) struct Segment {
    pub(crate) offset: u64,
    pub(crate) vaddr: u64,
    pub(crate) filesz: u64,
    pub(crate) memsz: u64,
    pub(crate) flags: u32, // PF_R=4 PF_W=2 PF_X=1
}

#[derive(Clone)]
pub(crate) struct TlsSeg {
    pub(crate) offset: u64,
    pub(crate) filesz: u64,
    pub(crate) memsz: u64,
    pub(crate) align: u64,
}

/// The PT_DYNAMIC facts the linker needs. Addresses are link-time
/// vaddrs (add the object bias for the runtime address).
#[derive(Default)]
pub(crate) struct DynInfo {
    pub(crate) needed: Vec<String>,
    pub(crate) runpath: Vec<String>, // DT_RUNPATH + DT_RPATH, colon-split
    pub(crate) soname: Option<String>,
    pub(crate) symtab: u64,
    pub(crate) strtab: u64,
    pub(crate) strsz: u64,
    pub(crate) hash: u64,
    pub(crate) gnu_hash: u64,
    pub(crate) rela: u64,
    pub(crate) relasz: u64,
    pub(crate) jmprel: u64,
    pub(crate) pltrelsz: u64,
    pub(crate) pltrel: u64,
    pub(crate) relr: u64,
    pub(crate) relrsz: u64,
    pub(crate) init: u64,
    pub(crate) init_array: u64,
    pub(crate) init_arraysz: u64,
    pub(crate) preinit_array: u64,
    pub(crate) preinit_arraysz: u64,
    pub(crate) pltgot: u64,
    /// vaddr of the DT_DEBUG entry's value slot, if present.
    pub(crate) debug_slot: u64,
    pub(crate) textrel: bool,
}

/// One loaded ELF object: the main program or a shared library.
pub(crate) struct ElfObject {
    pub(crate) path: String, // ramfs path it was loaded from
    pub(crate) bytes: Vec<u8>,
    pub(crate) e_type: u16,
    pub(crate) entry: u64, // link-time vaddr
    pub(crate) phoff: usize,
    pub(crate) phnum: usize,
    pub(crate) loads: Vec<Segment>,
    pub(crate) relro: Option<(u64, u64)>, // (vaddr, memsz) PT_GNU_RELRO
    pub(crate) tls: Option<TlsSeg>,
    pub(crate) interp: Option<String>,
    pub(crate) dyn_info: Option<DynInfo>,
    pub(crate) sym_count: usize,
    pub(crate) bias: u64,
    pub(crate) tls_module: u64, // 0 = no TLS block; else DTPMOD id (1-based)
    pub(crate) tls_offset: u64, // offset of its TLS block from TP
}

impl ElfObject {
    /// Link-time vaddr -> file offset, via the PT_LOAD that covers
    /// it (for reading dynamic tables/symbols out of the file).
    pub(crate) fn file_off(&self, vaddr: u64) -> Option<usize> {
        for seg in &self.loads {
            if vaddr >= seg.vaddr && vaddr < seg.vaddr + seg.filesz {
                return Some((seg.offset + (vaddr - seg.vaddr)) as usize);
            }
        }
        None
    }

    pub(crate) fn dyn_str(&self, off: u64) -> Option<String> {
        let d = self.dyn_info.as_ref()?;
        if off >= d.strsz {
            return None;
        }
        let base = self.file_off(d.strtab)? + off as usize;
        let limit = core::cmp::min(base + (d.strsz - off) as usize, self.bytes.len());
        let mut end = base;
        while end < limit && self.bytes[end] != 0 {
            end += 1;
        }
        String::from_utf8(self.bytes[base..end].to_vec()).ok()
    }

    pub(crate) fn symbol(&self, idx: usize) -> Option<Sym> {
        let d = self.dyn_info.as_ref()?;
        if idx >= self.sym_count || d.symtab == 0 {
            return None;
        }
        let base = self.file_off(d.symtab)? + idx * 24;
        let name_off = rd32(&self.bytes, base)? as u64;
        Some(Sym {
            name: if name_off == 0 {
                String::new()
            } else {
                self.dyn_str(name_off)?
            },
            info: *self.bytes.get(base + 4)?,
            other: *self.bytes.get(base + 5)?,
            shndx: rd16(&self.bytes, base + 6)?,
            value: rd64(&self.bytes, base + 8)?,
            size: rd64(&self.bytes, base + 16)?,
        })
    }

    /// (lowest, highest) link-time vaddr covered by PT_LOADs.
    pub(crate) fn span(&self) -> (u64, u64) {
        let mut lo = u64::MAX;
        let mut hi = 0u64;
        for seg in &self.loads {
            lo = lo.min(seg.vaddr);
            hi = hi.max(seg.vaddr + seg.memsz);
        }
        (lo, hi)
    }
}

pub(crate) struct Sym {
    pub(crate) name: String,
    pub(crate) info: u8,  // bind << 4 | type
    pub(crate) other: u8, // visibility in low 2 bits
    pub(crate) shndx: u16,
    pub(crate) value: u64,
    pub(crate) size: u64,
}

impl Sym {
    fn bind(&self) -> u8 {
        self.info >> 4
    }
    fn sym_type(&self) -> u8 {
        self.info & 0xf
    }
    fn defined(&self) -> bool {
        self.shndx != 0 && self.shndx != 0xfff2 // not UNDEF / COMMON
    }
}

/// Parse one ELF object (header, program headers, PT_DYNAMIC).
/// Does not map anything; bias/TLS fields are filled in by spawn.
pub(crate) fn parse_object(bytes: Vec<u8>, path: &str) -> Result<ElfObject, String> {
    if bytes.len() < 64 || &bytes[0..4] != b"\x7fELF" {
        return Err(format!("{}: not an ELF file", path));
    }
    if bytes[4] != 2 {
        return Err(format!("{}: not a 64-bit (ELFCLASS64) binary", path));
    }
    if bytes[5] != 1 {
        return Err(format!("{}: not a little-endian binary", path));
    }
    let e_type = rd16(&bytes, 16).unwrap_or(0);
    let e_machine = rd16(&bytes, 18).unwrap_or(0);
    if e_machine != 183 {
        return Err(format!(
            "{}: ELF machine {} is not aarch64 (needs emulation, not yet)",
            path, e_machine
        ));
    }
    if e_type != 2 && e_type != 3 {
        return Err(format!("{}: ELF type {} is not executable", path, e_type));
    }
    let entry = rd64(&bytes, 24).unwrap_or(0);
    let phoff = rd64(&bytes, 32).unwrap_or(0) as usize;
    let phentsize = rd16(&bytes, 54).unwrap_or(0) as usize;
    let phnum = rd16(&bytes, 56).unwrap_or(0) as usize;
    if phentsize != 56 || phnum == 0 || phnum > 64 {
        return Err(format!("{}: bad ELF program header table", path));
    }
    if phoff
        .checked_add(phentsize * phnum)
        .map_or(true, |end| end > bytes.len())
    {
        return Err(format!("{}: truncated ELF program headers", path));
    }

    let mut loads: Vec<Segment> = Vec::new();
    let mut dynamic: Option<(u64, u64, u64)> = None; // (offset, filesz, vaddr)
    let mut interp: Option<String> = None;
    let mut tls: Option<TlsSeg> = None;
    let mut relro: Option<(u64, u64)> = None;
    for i in 0..phnum {
        let off = phoff + i * phentsize;
        let p_type = rd32(&bytes, off).unwrap_or(0);
        let seg = Segment {
            flags: rd32(&bytes, off + 4).unwrap_or(0),
            offset: rd64(&bytes, off + 8).unwrap_or(0),
            vaddr: rd64(&bytes, off + 16).unwrap_or(0),
            filesz: rd64(&bytes, off + 32).unwrap_or(0),
            memsz: rd64(&bytes, off + 40).unwrap_or(0),
        };
        let align = rd64(&bytes, off + 48).unwrap_or(0);
        match p_type {
            1 => loads.push(seg), // PT_LOAD
            2 => dynamic = Some((seg.offset, seg.filesz, seg.vaddr)), // PT_DYNAMIC
            3 => {
                // PT_INTERP: the interpreter path. Recorded, not
                // executed — the kernel is the dynamic linker.
                let (o, n) = (seg.offset as usize, seg.filesz as usize);
                let raw = bytes
                    .get(o..o + n)
                    .ok_or(format!("{}: truncated PT_INTERP", path))?;
                let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
                interp = Some(String::from_utf8_lossy(&raw[..end]).into_owned());
            }
            7 => {
                // PT_TLS
                if seg.memsz > 0 {
                    tls = Some(TlsSeg {
                        offset: seg.offset,
                        filesz: seg.filesz,
                        memsz: seg.memsz,
                        align,
                    });
                }
            }
            0x6474_e552 => relro = Some((seg.vaddr, seg.memsz)), // PT_GNU_RELRO
            _ => {} // PT_PHDR/NOTE/GNU_STACK/...: no action
        }
    }
    if loads.is_empty() {
        return Err(format!("{}: ELF has no PT_LOAD segments", path));
    }
    for seg in &loads {
        if seg.filesz > seg.memsz {
            return Err(format!("{}: PT_LOAD filesz > memsz", path));
        }
        if seg
            .offset
            .checked_add(seg.filesz)
            .map_or(true, |end| end as usize > bytes.len())
        {
            return Err(format!("{}: truncated ELF segment data", path));
        }
        if seg.flags & 2 != 0 && seg.flags & 1 != 0 {
            return Err(format!(
                "{}: writable+executable PT_LOAD segment (W^X policy)",
                path
            ));
        }
    }

    let mut obj = ElfObject {
        path: path.to_string(),
        bytes,
        e_type,
        entry,
        phoff,
        phnum,
        loads,
        relro,
        tls,
        interp,
        dyn_info: None,
        sym_count: 0,
        bias: 0,
        tls_module: 0,
        tls_offset: 0,
    };

    if let Some((dyn_off, dyn_sz, dyn_vaddr)) = dynamic {
        let mut d = DynInfo::default();
        // Raw (tag, value) pairs first: DT_NEEDED strings can only
        // be read once DT_STRTAB is known, and tag order is free.
        let mut tags: Vec<(i64, u64)> = Vec::new();
        let mut off = dyn_off as usize;
        let dyn_end = (dyn_off + dyn_sz) as usize;
        while off + 16 <= dyn_end && off + 16 <= obj.bytes.len() {
            let tag = rd64(&obj.bytes, off).unwrap_or(0) as i64;
            let val = rd64(&obj.bytes, off + 8).unwrap_or(0);
            if tag == 0 {
                break; // DT_NULL
            }
            if tag == 21 {
                // DT_DEBUG: value slot is at this entry + 8.
                d.debug_slot = dyn_vaddr + (off - dyn_off as usize) as u64 + 8;
            }
            tags.push((tag, val));
            off += 16;
        }
        for &(tag, val) in &tags {
            match tag {
                4 => d.hash = val,          // DT_HASH
                5 => d.strtab = val,        // DT_STRTAB
                6 => d.symtab = val,        // DT_SYMTAB
                10 => d.strsz = val,        // DT_STRSZ
                7 => d.rela = val,          // DT_RELA
                8 => d.relasz = val,        // DT_RELASZ
                9 => {
                    if val != 24 {
                        return Err(format!("{}: unsupported DT_RELAENT {}", path, val));
                    }
                }
                23 => d.jmprel = val,       // DT_JMPREL
                2 => d.pltrelsz = val,      // DT_PLTRELSZ
                20 => d.pltrel = val,       // DT_PLTREL
                3 => d.pltgot = val,        // DT_PLTGOT
                35 => d.relr = val,         // DT_RELR
                36 => d.relrsz = val,       // DT_RELRSZ
                12 => d.init = val,         // DT_INIT
                25 => d.init_array = val,   // DT_INIT_ARRAY
                27 => d.init_arraysz = val, // DT_INIT_ARRAYSZ
                32 => d.preinit_array = val, // DT_PREINIT_ARRAY
                33 => d.preinit_arraysz = val,
                0x6fff_fef5 => d.gnu_hash = val, // DT_GNU_HASH
                22 => d.textrel = true,          // DT_TEXTREL
                _ => {}
            }
        }
        if d.textrel {
            return Err(format!(
                "{}: DT_TEXTREL (relocations in text) rejected by W^X policy",
                path
            ));
        }
        obj.dyn_info = Some(d);
        // Second pass for the string-valued tags.
        let mut needed: Vec<String> = Vec::new();
        let mut runpath: Vec<String> = Vec::new();
        let mut soname: Option<String> = None;
        for &(tag, val) in &tags {
            match tag {
                1 => needed.push(
                    obj.dyn_str(val)
                        .ok_or(format!("{}: bad DT_NEEDED string", path))?,
                ),
                14 => soname = obj.dyn_str(val), // DT_SONAME
                15 | 29 => {
                    // DT_RPATH / DT_RUNPATH (RUNPATH wins in real
                    // ld.so when both exist; we search both, in
                    // file order — a documented simplification).
                    if let Some(s) = obj.dyn_str(val) {
                        for dir in s.split(':') {
                            if !dir.is_empty() {
                                runpath.push(dir.to_string());
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(d) = obj.dyn_info.as_mut() {
            d.needed = needed;
            d.runpath = runpath;
            d.soname = soname;
        }
        obj.sym_count = count_symbols(&obj);
    }
    Ok(obj)
}

/// Dynamic symbol count from DT_HASH (nchain) or DT_GNU_HASH
/// (highest bucket + chain walk). The tables themselves are not
/// used for lookup — resolution is a linear scan, fine at our
/// scale — but the count bounds every symbol index.
fn count_symbols(obj: &ElfObject) -> usize {
    let d = match obj.dyn_info.as_ref() {
        Some(d) => d,
        None => return 0,
    };
    if d.hash != 0 {
        if let Some(off) = obj.file_off(d.hash) {
            if let Some(nchain) = rd32(&obj.bytes, off + 4) {
                return nchain as usize;
            }
        }
    }
    if d.gnu_hash != 0 {
        if let Some(off) = obj.file_off(d.gnu_hash) {
            let nbuckets = rd32(&obj.bytes, off).unwrap_or(0) as usize;
            let symoffset = rd32(&obj.bytes, off + 4).unwrap_or(0) as usize;
            let bloom_size = rd32(&obj.bytes, off + 8).unwrap_or(0) as usize;
            let buckets = off + 16 + bloom_size * 8;
            let mut max_sym = 0usize;
            for i in 0..nbuckets {
                if let Some(v) = rd32(&obj.bytes, buckets + i * 4) {
                    max_sym = max_sym.max(v as usize);
                }
            }
            if max_sym < symoffset {
                return symoffset;
            }
            // Walk the chain for max_sym until the stop bit.
            let chain = buckets + nbuckets * 4;
            let mut idx = max_sym;
            loop {
                match rd32(&obj.bytes, chain + (idx - symoffset) * 4) {
                    Some(h) => {
                        idx += 1;
                        if h & 1 != 0 {
                            return idx;
                        }
                    }
                    None => return idx,
                }
                if idx > max_sym + 1_000_000 {
                    return idx; // corrupt table: bound the walk
                }
            }
        }
    }
    // Fallback: symtab usually sits right before strtab.
    if d.symtab != 0 && d.strtab > d.symtab {
        return ((d.strtab - d.symtab) / 24) as usize;
    }
    0
}

pub(crate) fn dir_of(path: &str) -> String {
    match path.rfind('/') {
        Some(0) => "/".to_string(),
        Some(i) => path[..i].to_string(),
        None => "/".to_string(),
    }
}

pub(crate) fn base_of(path: &str) -> &str {
    match path.rfind('/') {
        Some(i) => &path[i + 1..],
        None => path,
    }
}

/// Find a DT_NEEDED library in ramfs. Search order: the needing
/// object's DT_RUNPATH/DT_RPATH ($ORIGIN expanded), the main
/// program's directory, /lib, /usr/lib, and the multiarch dirs.
/// A needed name containing '/' is tried as a path first.
pub(crate) fn find_library(
    needed: &str,
    needing: &ElfObject,
    app_dir: &str,
) -> Result<(String, Vec<u8>), String> {
    let mut candidates: Vec<String> = Vec::new();
    let mut push = |p: String| {
        let p = crate::ramfs::normalize(&p);
        if !candidates.contains(&p) {
            candidates.push(p);
        }
    };
    if needed.contains('/') {
        if needed.starts_with('/') {
            push(needed.to_string());
        } else {
            push(format!("{}/{}", app_dir, needed));
            push(format!("/{}", needed));
        }
    } else {
        if let Some(d) = needing.dyn_info.as_ref() {
            for dir in &d.runpath {
                let expanded = dir
                    .replace("${ORIGIN}", &dir_of(&needing.path))
                    .replace("$ORIGIN", &dir_of(&needing.path))
                    .replace("${LIB}", "lib")
                    .replace("$LIB", "lib")
                    .replace("${PLATFORM}", "aarch64")
                    .replace("$PLATFORM", "aarch64");
                push(format!("{}/{}", expanded, needed));
            }
        }
        for dir in [
            app_dir,
            "/lib",
            "/usr/lib",
            "/lib/aarch64-linux-gnu",
            "/usr/lib/aarch64-linux-gnu",
        ] {
            push(format!("{}/{}", dir, needed));
        }
    }
    for cand in &candidates {
        if let Some(bytes) = crate::ramfs::ramfs().read(cand) {
            return Ok((cand.clone(), bytes.to_vec()));
        }
    }
    Err(format!(
        "shared library {} not found (searched {})",
        needed,
        candidates.join(", ")
    ))
}

/// movz/movk sequence loading a 64-bit immediate into `rd`.
pub(crate) fn load_imm64(words: &mut Vec<u32>, rd: u32, imm: u64) {
    words.push(0xd280_0000 | (((imm & 0xffff) as u32) << 5) | rd); // movz
    for hw in 1..4u32 {
        let chunk = ((imm >> (hw * 16)) & 0xffff) as u32;
        if chunk != 0 {
            words.push(0xf280_0000 | (hw << 21) | (chunk << 5) | rd); // movk
        }
    }
}

/// Read a relocated .init_array/.preinit_array out of the mapped
/// image (entries are absolute addresses after RELATIVE relocs).
pub(crate) fn collect_init_array(
    objects: &[ElfObject],
    oi: usize,
    array_vaddr: u64,
    array_sz: u64,
    l1: usize,
    inits: &mut Vec<u64>,
) -> Result<(), String> {
    if array_vaddr == 0 || array_sz == 0 {
        return Ok(());
    }
    if array_sz % 8 != 0 || array_sz > 64 * 1024 {
        return Err(format!("{}: bad init array size {}", objects[oi].path, array_sz));
    }
    let mut i = 0u64;
    while i < array_sz {
        let mut buf = [0u8; 8];
        if !read_as(l1, objects[oi].bias + array_vaddr + i, &mut buf) {
            return Err(format!("{}: init array not mapped", objects[oi].path));
        }
        let addr = u64::from_le_bytes(buf);
        if addr != 0 && addr != u64::MAX {
            inits.push(addr);
        }
        i += 8;
    }
    Ok(())
}

enum Resolution {
    /// (defining object index, symbol)
    Defined(usize, Sym),
    /// Synthetic __tls_get_addr in the loader stub page.
    TlsGetAddr,
    /// Undefined weak symbol: resolves to 0.
    WeakUndef,
}

/// Resolve dynamic symbol `sym_idx` of object `from` across the
/// loaded set. Global scope is load order (main first); a protected
/// definition in the referencing object wins over interposition.
fn resolve(objects: &[ElfObject], from: usize, sym_idx: usize) -> Result<Resolution, String> {
    let sym = objects[from]
        .symbol(sym_idx)
        .ok_or(format!("{}: bad symbol index {}", objects[from].path, sym_idx))?;
    if sym_idx == 0 {
        return Ok(Resolution::WeakUndef);
    }
    if sym.bind() == 0 {
        // STB_LOCAL: defined in the referencing object itself.
        if sym.defined() {
            return Ok(Resolution::Defined(from, sym));
        }
        return Err(format!(
            "{}: undefined local symbol {}",
            objects[from].path, sym.name
        ));
    }
    // Protected visibility: references bind locally.
    if sym.defined() && sym.other & 0b11 == 3 {
        return Ok(Resolution::Defined(from, sym));
    }
    for (oi, obj) in objects.iter().enumerate() {
        for si in 0..obj.sym_count {
            if let Some(cand) = obj.symbol(si) {
                if cand.name == sym.name
                    && cand.defined()
                    && cand.bind() != 0
                    && cand.other & 0b11 != 2 // not STV_HIDDEN
                    && cand.other & 0b11 != 1 // not STV_INTERNAL
                {
                    return Ok(Resolution::Defined(oi, cand));
                }
            }
        }
    }
    if sym.name == "__tls_get_addr" {
        return Ok(Resolution::TlsGetAddr);
    }
    if sym.bind() == 2 {
        return Ok(Resolution::WeakUndef); // STB_WEAK
    }
    Err(format!(
        "undefined symbol {} (referenced by {})",
        sym.name, objects[from].path
    ))
}

/// Apply one object's relocations: DT_RELA + DT_JMPREL (eager
/// JUMP_SLOT binding) and packed DT_RELR. IFUNC slots are collected
/// for the trampoline, which calls the resolvers at EL0.
pub(crate) fn apply_relocations(
    objects: &[ElfObject],
    oi: usize,
    l1: usize,
    stub_va: u64,
    ifunc_slots: &mut Vec<(u64, u64)>,
) -> Result<(), String> {
    let obj = &objects[oi];
    let d = match obj.dyn_info.as_ref() {
        Some(d) => d,
        None => return Ok(()),
    };
    let mut tables: Vec<(u64, u64)> = Vec::new(); // (vaddr, size)
    if d.relasz > 0 {
        tables.push((d.rela, d.relasz));
    }
    if d.pltrelsz > 0 {
        if d.pltrel != 7 {
            return Err(format!("{}: DT_PLTREL is not DT_RELA", obj.path));
        }
        tables.push((d.jmprel, d.pltrelsz));
    }
    for (table_vaddr, table_sz) in tables {
        let base = obj
            .file_off(table_vaddr)
            .ok_or(format!("{}: relocation table not in file", obj.path))?;
        let mut i = 0u64;
        while i + 24 <= table_sz {
            let e = base + i as usize;
            let r_offset = rd64(&obj.bytes, e).ok_or("truncated RELA")?;
            let r_info = rd64(&obj.bytes, e + 8).ok_or("truncated RELA")?;
            let r_addend = rd64(&obj.bytes, e + 16).ok_or("truncated RELA")? as i64;
            let sym_idx = (r_info >> 32) as usize;
            let r_type = (r_info & 0xffff_ffff) as u32;
            let target = obj.bias + r_offset;
            let write64 = |l1: usize, va: u64, v: u64| -> Result<(), String> {
                if write_as(l1, va, &v.to_le_bytes()) {
                    Ok(())
                } else {
                    Err(format!("{}: relocation target {:#x} not mapped", obj.path, va))
                }
            };
            match r_type {
                1027 => {
                    // R_AARCH64_RELATIVE: B + A
                    write64(l1, target, (obj.bias as i64 + r_addend) as u64)?;
                }
                1032 => {
                    // R_AARCH64_IRELATIVE: resolver at B + A, called
                    // by the trampoline before constructors.
                    write64(l1, target, 0)?;
                    ifunc_slots.push((target, (obj.bias as i64 + r_addend) as u64));
                }
                257 | 1025 | 1026 => {
                    // ABS64 / GLOB_DAT / JUMP_SLOT: S + A
                    match resolve(objects, oi, sym_idx)? {
                        Resolution::Defined(di, sym) => {
                            if sym.sym_type() == 10 {
                                // STT_GNU_IFUNC: slot gets the
                                // resolver's return value.
                                write64(l1, target, 0)?;
                                ifunc_slots
                                    .push((target, objects[di].bias + sym.value));
                            } else {
                                write64(
                                    l1,
                                    target,
                                    (objects[di].bias + sym.value)
                                        .wrapping_add(r_addend as u64),
                                )?;
                            }
                        }
                        Resolution::TlsGetAddr => write64(l1, target, stub_va)?,
                        Resolution::WeakUndef => write64(l1, target, 0)?,
                    }
                }
                1024 => {
                    // R_AARCH64_COPY: copy the definition's bytes
                    // into this object's BSS slot.
                    match resolve(objects, oi, sym_idx)? {
                        Resolution::Defined(di, sym) => {
                            let req = obj.symbol(sym_idx).ok_or("bad COPY symbol")?;
                            let n = core::cmp::min(req.size, sym.size) as usize;
                            if n > 1024 * 1024 {
                                return Err(format!("{}: COPY relocation too large", obj.path));
                            }
                            let mut buf = alloc::vec![0u8; n];
                            if !read_as(l1, objects[di].bias + sym.value, &mut buf)
                                || !write_as(l1, target, &buf)
                            {
                                return Err(format!(
                                    "{}: COPY relocation target not mapped",
                                    obj.path
                                ));
                            }
                        }
                        _ => write64(l1, target, 0)?,
                    }
                }
                1030 => {
                    // R_AARCH64_TLS_TPREL64: TP offset of the symbol.
                    match resolve(objects, oi, sym_idx)? {
                        Resolution::Defined(di, sym) => {
                            let off = objects[di].tls_offset as i64
                                + sym.value as i64
                                + r_addend;
                            write64(l1, target, off as u64)?;
                        }
                        _ => write64(l1, target, 0)?,
                    }
                }
                1029 => {
                    // R_AARCH64_TLS_DTPMOD64: defining module id.
                    match resolve(objects, oi, sym_idx)? {
                        Resolution::Defined(di, _) => {
                            write64(l1, target, objects[di].tls_module)?;
                        }
                        _ => write64(l1, target, 0)?,
                    }
                }
                1028 => {
                    // R_AARCH64_TLS_DTPREL64: offset within the
                    // defining module's TLS block.
                    match resolve(objects, oi, sym_idx)? {
                        Resolution::Defined(_, sym) => {
                            write64(l1, target, (sym.value as i64 + r_addend) as u64)?;
                        }
                        _ => write64(l1, target, 0)?,
                    }
                }
                1031 => {
                    // R_AARCH64_TLSDESC: {resolver, TP offset}. All
                    // modules are static here, so the offset is
                    // known at load time and the resolver just
                    // returns it.
                    let off = match resolve(objects, oi, sym_idx)? {
                        Resolution::Defined(di, sym) => {
                            objects[di].tls_offset as i64 + sym.value as i64 + r_addend
                        }
                        _ => 0,
                    };
                    write64(l1, target, stub_va + 0x20)?;
                    write64(l1, target + 8, off as u64)?;
                }
                other => {
                    let name = obj
                        .symbol(sym_idx)
                        .map(|s| s.name)
                        .unwrap_or_default();
                    return Err(format!(
                        "{}: unsupported relocation type {} (symbol {})",
                        obj.path, other, name
                    ));
                }
            }
            i += 24;
        }
    }
    if d.relrsz > 0 {
        // RELR: address words set the cursor, odd words are bitmaps
        // of the following 63 slots. Each slot gets += bias.
        let base = obj
            .file_off(d.relr)
            .ok_or(format!("{}: DT_RELR not in file", obj.path))?;
        let mut cursor = 0u64;
        let mut i = 0u64;
        while i + 8 <= d.relrsz {
            let word = rd64(&obj.bytes, base + i as usize).ok_or("truncated RELR")?;
            if word & 1 == 0 {
                cursor = word;
                relr_apply(l1, obj.bias, cursor)?;
                cursor += 8;
            } else {
                let mut bits = word >> 1;
                let mut slot = cursor;
                while bits != 0 {
                    if bits & 1 != 0 {
                        relr_apply(l1, obj.bias, slot)?;
                    }
                    bits >>= 1;
                    slot += 8;
                }
                cursor += 63 * 8;
            }
            i += 8;
        }
    }
    Ok(())
}

fn relr_apply(l1: usize, bias: u64, vaddr: u64) -> Result<(), String> {
    let va = bias + vaddr;
    let page = user_translate(l1 as u64, va).ok_or("RELR target not mapped")?;
    let pa = page.pa + (va as usize & (PAGE_SIZE - 1));
    unsafe {
        let cur = read_volatile(pa as *const u64);
        write_volatile(pa as *mut u64, cur + bias);
    }
    Ok(())
}

