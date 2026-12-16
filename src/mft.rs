//! Fast scan of an NTFS volume by reading its Master File Table directly.
//! Read-only. Opening the volume needs administrator rights.

use super::*;
use std::io::{Read, Seek, SeekFrom};

const ROOT: u32 = 5;
/// Records below this number are NTFS's own metadata files.
const FIRST_USER_RECORD: u32 = 24;

#[derive(Default)]
struct Node {
    name: Box<str>,
    parent: u32,
    size: u64,
    disk: u64,
    /// Modification time as FILETIME.
    modified: u64,
    used: bool,
    dir: bool,
    link: bool,
}

pub struct Index {
    drive: String,
    nodes: Vec<Node>,
    /// Children of node n are child_ids[first[n]..first[n + 1]].
    first: Vec<u32>,
    child_ids: Vec<u32>,
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}
fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}
fn u64_at(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

/// Undoes the update sequence NTFS applies to the last two bytes of each sector.
fn fixup(record: &mut [u8]) -> bool {
    if record.get(..4) != Some(b"FILE") {
        return false;
    }
    let (Some(offset), Some(count)) = (u16_at(record, 4), u16_at(record, 6)) else { return false };
    let (offset, count) = (offset as usize, count as usize);
    if count < 2 || offset + count * 2 > record.len() || (count - 1) * 512 > record.len() {
        return false;
    }
    for i in 1..count {
        let end = i * 512 - 2;
        if record[end..end + 2] != record[offset..offset + 2] {
            return false;
        }
        record[end] = record[offset + i * 2];
        record[end + 1] = record[offset + i * 2 + 1];
    }
    true
}

/// Calls `f` with (type, attribute bytes) for every attribute of a record.
fn attributes(record: &[u8], mut f: impl FnMut(u32, &[u8])) {
    let mut at = u16_at(record, 0x14).unwrap_or(u16::MAX) as usize;
    while let (Some(kind), Some(len)) = (u32_at(record, at), u32_at(record, at + 4)) {
        let len = len as usize;
        if kind == u32::MAX || len < 0x18 {
            break;
        }
        let Some(attr) = record.get(at..at + len) else { break };
        f(kind, attr);
        at += len;
    }
}

fn resident(attr: &[u8]) -> Option<&[u8]> {
    if *attr.get(8)? != 0 {
        return None;
    }
    let len = u32_at(attr, 0x10)? as usize;
    let offset = u16_at(attr, 0x14)? as usize;
    attr.get(offset..offset + len)
}

/// Decodes a run list into (first cluster, cluster count). Sparse runs have no cluster.
fn runs(attr: &[u8]) -> Vec<(Option<u64>, u64)> {
    let mut out = Vec::new();
    let mut at = u16_at(attr, 0x20).unwrap_or(u16::MAX) as usize;
    let mut lcn: i64 = 0;
    while let Some(&head) = attr.get(at) {
        if head == 0 {
            break;
        }
        let (len_bytes, off_bytes) = ((head & 0xF) as usize, (head >> 4) as usize);
        at += 1;
        if len_bytes == 0 || len_bytes > 8 || off_bytes > 8 || at + len_bytes + off_bytes > attr.len() {
            break;
        }
        let mut len = 0u64;
        for (i, b) in attr[at..at + len_bytes].iter().enumerate() {
            len |= (*b as u64) << (8 * i);
        }
        at += len_bytes;
        if off_bytes == 0 {
            out.push((None, len));
            continue;
        }
        let mut delta = 0i64;
        for (i, b) in attr[at..at + off_bytes].iter().enumerate() {
            delta |= (*b as i64) << (8 * i);
        }
        let unused = 64 - 8 * off_bytes as u32;
        delta = (delta << unused) >> unused;
        at += off_bytes;
        lcn += delta;
        out.push((Some(lcn as u64), len));
    }
    out
}

fn parse_record(record: &[u8], number: u32, nodes: &mut [Node]) {
    let Some(flags) = u16_at(record, 0x16) else { return };
    if flags & 1 == 0 {
        return;
    }
    // Attributes that did not fit live in extension records of a base record.
    let base = (u64_at(record, 0x20).unwrap_or(0) & 0xFFFF_FFFF_FFFF) as u32;
    let owner = if base == 0 { number } else { base };
    let Some(node) = nodes.get_mut(owner as usize) else { return };
    if base == 0 {
        node.used = true;
        node.dir = flags & 2 != 0;
    }
    attributes(record, |kind, attr| match kind {
        0x10 => {
            if let Some(time) = resident(attr).and_then(|c| u64_at(c, 8)) {
                node.modified = time;
            }
        }
        0x30 => {
            let Some(c) = resident(attr) else { return };
            let (Some(parent), Some(&len), Some(&namespace)) = (u64_at(c, 0), c.get(0x40), c.get(0x41)) else { return };
            // Namespace 2 is the short 8.3 alias of a name we get anyway.
            if namespace == 2 || !node.name.is_empty() {
                return;
            }
            let Some(raw) = c.get(0x42..0x42 + len as usize * 2) else { return };
            let units: Vec<u16> = raw.chunks_exact(2).map(|p| u16::from_le_bytes([p[0], p[1]])).collect();
            node.name = String::from_utf16_lossy(&units).into_boxed_str();
            node.parent = (parent & 0xFFFF_FFFF_FFFF) as u32;
        }
        0x80 if attr.get(9) == Some(&0) => {
            if let Some(c) = resident(attr) {
                node.size = c.len() as u64;
            } else if u64_at(attr, 0x10) == Some(0) {
                let flags = u16_at(attr, 0x0C).unwrap_or(0);
                node.size = u64_at(attr, 0x30).unwrap_or(0);
                let allocated = if flags & 0x8001 != 0 { u64_at(attr, 0x40) } else { u64_at(attr, 0x28) };
                node.disk = allocated.unwrap_or(0).min(node.size);
            }
            if resident(attr).is_some() {
                node.disk = node.size;
            }
        }
        0xC0 => {
            // Name surrogates are symlinks and junctions.
            if resident(attr).and_then(|c| u32_at(c, 0)).is_some_and(|tag| tag & 0x2000_0000 != 0) {
                node.link = true;
            }
        }
        _ => {}
    });
}

/// Reads `len` bytes starting at `offset` of a stream that is spread over `runs`.
fn read_stream(
    volume: &mut (impl Read + Seek),
    runs: &[(Option<u64>, u64)],
    cluster: u64,
    mut offset: u64,
    len: u64,
) -> Result<Vec<u8>, String> {
    if len > 64 << 20 {
        return Err(crate::i18n::t("Unerwartet großes MFT-Attribut.").into());
    }
    let mut out = Vec::new();
    let mut start = 0u64;
    for &(lcn, clusters) in runs {
        let end = start + clusters * cluster;
        if offset < end && (out.len() as u64) < len {
            let Some(lcn) = lcn else { return Err(crate::i18n::t("Unerwartete Lücke in der MFT.").into()) };
            let take = (end - offset).min(len - out.len() as u64);
            // Volumes only allow sector-aligned reads, so read whole clusters.
            let inside = offset - start;
            let from = inside / cluster * cluster;
            let to = (inside + take).div_ceil(cluster) * cluster;
            let mut buffer = vec![0u8; (to - from) as usize];
            volume
                .seek(SeekFrom::Start(lcn * cluster + from))
                .and_then(|_| volume.read_exact(&mut buffer))
                .map_err(|e| crate::i18n::tf("Laufwerk kann nicht gelesen werden: {}", &[&e]))?;
            out.extend_from_slice(&buffer[(inside - from) as usize..(inside - from + take) as usize]);
            offset += take;
        }
        start = end;
    }
    if out.len() as u64 != len {
        return Err(crate::i18n::t("Die MFT ist unvollständig beschrieben.").into());
    }
    Ok(out)
}

/// Where the MFT lies on the volume, and its size in bytes. In a fragmented MFT
/// the run list does not fit into record 0: an attribute list then names the
/// records holding the rest, and each of those lies in an earlier part.
fn mft_layout(
    volume: &mut (impl Read + Seek),
    first: &[u8],
    cluster: u64,
    record_size: u64,
) -> Result<(Vec<(Option<u64>, u64)>, u64), String> {
    let mut all = Vec::new();
    let mut size = 0u64;
    let mut list: Option<Vec<u8>> = None;
    attributes(first, |kind, attr| match kind {
        0x20 => list = Some(attr.to_vec()),
        0x80 if attr.get(8) == Some(&1) && attr.get(9) == Some(&0) && u64_at(attr, 0x10) == Some(0) => {
            all = runs(attr);
            size = u64_at(attr, 0x30).unwrap_or(0);
        }
        _ => {}
    });
    if all.is_empty() {
        return Err(crate::i18n::t("Der Anfang der MFT wurde nicht gefunden.").into());
    }
    if let Some(attr) = list {
        let content = match resident(&attr) {
            Some(c) => c.to_vec(),
            None => read_stream(volume, &runs(&attr), cluster, 0, u64_at(&attr, 0x30).unwrap_or(0))?,
        };
        let mut parts = Vec::new();
        let mut at = 0usize;
        while let (Some(kind), Some(len)) = (u32_at(&content, at), u16_at(&content, at + 4)) {
            if len < 0x18 {
                break;
            }
            if kind == 0x80 && content.get(at + 6) == Some(&0) {
                if let (Some(vcn), Some(reference)) = (u64_at(&content, at + 8), u64_at(&content, at + 0x10)) {
                    if vcn > 0 {
                        parts.push((vcn, reference & 0xFFFF_FFFF_FFFF));
                    }
                }
            }
            at += len as usize;
        }
        parts.sort_unstable();
        for (vcn, number) in parts {
            let mut record = read_stream(volume, &all, cluster, number * record_size, record_size)?;
            if !fixup(&mut record) {
                return Err(crate::i18n::tf("MFT-Eintrag {} ist nicht lesbar.", &[&number]));
            }
            let mut more = Vec::new();
            attributes(&record, |kind, a| {
                if kind == 0x80 && a.get(8) == Some(&1) && a.get(9) == Some(&0) && u64_at(a, 0x10) == Some(vcn) {
                    more = runs(a);
                }
            });
            if more.is_empty() || all.iter().map(|r| r.1).sum::<u64>() != vcn {
                return Err(crate::i18n::tf("Ein Teil der MFT fehlt (Eintrag {}).", &[&number]));
            }
            all.extend(more);
        }
    }
    if all.iter().map(|r| r.1 * cluster).sum::<u64>() < size {
        return Err(crate::i18n::t("Die MFT ist unvollständig beschrieben.").into());
    }
    Ok((all, size))
}

fn read_volume(volume: &mut (impl Read + Seek), drive: String, progress: &impl Fn(u8)) -> Result<Index, String> {
    let io = |e: std::io::Error| crate::i18n::tf("Laufwerk kann nicht gelesen werden: {}", &[&e]);
    let mut boot = vec![0u8; 4096];
    volume.seek(SeekFrom::Start(0)).map_err(io)?;
    volume.read_exact(&mut boot).map_err(io)?;
    if boot.get(3..11) != Some(b"NTFS    ") {
        return Err(crate::i18n::t("Der Turbo-Scan geht nur bei NTFS-Laufwerken.").into());
    }
    let sector = u16_at(&boot, 0x0B).unwrap_or(0) as u64;
    let per_cluster = match boot[0x0D] {
        n @ 0..=0x80 => n as u64,
        n => 1u64 << (256 - n as u32).min(31),
    };
    let cluster = sector * per_cluster;
    let record_size = match boot[0x40] as i8 {
        n if n > 0 => n as u64 * cluster,
        n => 1u64 << (-(n as i32)).min(31),
    };
    if cluster == 0 || !(512..=65536).contains(&record_size) {
        return Err(crate::i18n::t("Unbekanntes NTFS-Format.").into());
    }
    let mft_start = u64_at(&boot, 0x30).unwrap_or(0) * cluster;

    // Record 0 describes the MFT itself, including where its parts are.
    let mut first = vec![0u8; record_size.max(4096) as usize];
    volume.seek(SeekFrom::Start(mft_start)).map_err(io)?;
    volume.read_exact(&mut first).map_err(io)?;
    first.truncate(record_size as usize);
    if !fixup(&mut first) {
        return Err(crate::i18n::t("Die MFT ist nicht lesbar.").into());
    }
    let (mft_runs, mft_size) = mft_layout(volume, &first, cluster, record_size)?;
    let count = mft_size / record_size;
    if count == 0 || count > u32::MAX as u64 {
        return Err(crate::i18n::t("Die MFT hat eine unerwartete Größe.").into());
    }

    let mut nodes: Vec<Node> = Vec::new();
    nodes.resize_with(count as usize, Node::default);
    let mut buffer = Vec::new();
    let mut number = 0u64;
    // Records may straddle two runs, so incomplete bytes are carried over.
    let mut carry: Vec<u8> = Vec::new();
    for (lcn, clusters) in mft_runs {
        let Some(lcn) = lcn else { return Err(crate::i18n::t("Unerwartete Lücke in der MFT.").into()) };
        let mut offset = 0u64;
        let length = clusters * cluster;
        while offset < length && number < count {
            let chunk = (length - offset).min((4 << 20) / cluster * cluster);
            buffer.resize(chunk as usize, 0);
            volume.seek(SeekFrom::Start(lcn * cluster + offset)).map_err(io)?;
            volume.read_exact(&mut buffer).map_err(io)?;
            offset += chunk;
            carry.extend_from_slice(&buffer);
            let whole = carry.len() / record_size as usize * record_size as usize;
            for record in carry[..whole].chunks_exact_mut(record_size as usize) {
                if number >= count {
                    break;
                }
                if fixup(record) {
                    parse_record(record, number as u32, &mut nodes);
                }
                number += 1;
            }
            carry.drain(..whole);
            progress((number * 100 / count) as u8);
        }
    }
    Ok(Index::build(drive, nodes))
}

fn to_system_time(filetime: u64) -> Option<SystemTime> {
    let since_1970 = filetime.checked_sub(116_444_736_000_000_000)?;
    Some(SystemTime::UNIX_EPOCH + Duration::from_nanos(since_1970.checked_mul(100)?))
}

impl Index {
    fn build(drive: String, nodes: Vec<Node>) -> Self {
        let listed = |id: usize, n: &Node| {
            n.used
                && !n.link
                && !n.name.is_empty()
                && id as u32 >= FIRST_USER_RECORD
                && (n.parent as usize) < nodes.len()
        };
        let mut first = vec![0u32; nodes.len() + 1];
        for (id, n) in nodes.iter().enumerate() {
            if listed(id, n) {
                first[n.parent as usize + 1] += 1;
            }
        }
        for i in 1..first.len() {
            first[i] += first[i - 1];
        }
        let mut next = first.clone();
        let mut child_ids = vec![0u32; *first.last().unwrap_or(&0) as usize];
        for (id, n) in nodes.iter().enumerate() {
            if listed(id, n) {
                child_ids[next[n.parent as usize] as usize] = id as u32;
                next[n.parent as usize] += 1;
            }
        }
        Index { drive, nodes, first, child_ids }
    }

    pub fn scan(drive: &str, progress: &impl Fn(u8)) -> Result<Index, String> {
        let mut volume = fs::File::open(format!(r"\\.\{drive}"))
            .map_err(|e| crate::i18n::tf("Laufwerk {} kann nicht geöffnet werden: {}", &[&drive, &e]))?;
        read_volume(&mut volume, drive.to_string(), progress)
    }

    fn children(&self, id: u32) -> &[u32] {
        match (self.first.get(id as usize), self.first.get(id as usize + 1)) {
            (Some(&a), Some(&b)) => &self.child_ids[a as usize..b as usize],
            _ => &[],
        }
    }

    fn find(&self, path: &Path) -> Option<u32> {
        let text = path.to_str()?;
        let rest = text.get(..2).filter(|d| d.eq_ignore_ascii_case(&self.drive)).map(|_| &text[2..])?;
        let mut id = ROOT;
        for part in rest.split(['\\', '/']).filter(|p| !p.is_empty()) {
            let children = self.children(id);
            id = *children
                .iter()
                .find(|&&c| &*self.nodes[c as usize].name == part)
                .or_else(|| {
                    let lower = part.to_lowercase();
                    children.iter().find(|&&c| self.nodes[c as usize].name.to_lowercase() == lower)
                })?;
        }
        Some(id)
    }

    /// Same result as `dir_size`, computed from memory. None if the folder is unknown.
    pub(super) fn size_of(&self, path: &Path, on_disk: bool) -> Option<Size> {
        let start = self.find(path)?;
        if !self.nodes.get(start as usize)?.dir {
            return None;
        }
        let mut size = Size::default();
        let mut largest: Vec<(u64, u32)> = Vec::new();
        let mut stack = vec![start];
        let mut visited = 0usize;
        while let Some(id) = stack.pop() {
            visited += 1;
            if visited > self.nodes.len() {
                return None; // inconsistent parent links
            }
            for &child in self.children(id) {
                let node = &self.nodes[child as usize];
                if node.dir {
                    stack.push(child);
                } else {
                    let bytes = if on_disk { node.disk } else { node.size };
                    size.bytes += bytes;
                    size.files += 1;
                    size.newest = size.newest.max(to_system_time(node.modified));
                    largest.push((bytes, child));
                    if largest.len() >= TOP_FILES * 8 {
                        largest.sort_unstable_by(|a, b| b.cmp(a));
                        largest.truncate(TOP_FILES);
                    }
                }
            }
        }
        largest.sort_unstable_by(|a, b| b.cmp(a));
        largest.truncate(TOP_FILES);
        for (bytes, id) in largest {
            let mut parts = Vec::new();
            let mut at = id;
            while at != start && parts.len() < 512 {
                parts.push(&*self.nodes[at as usize].name);
                at = self.nodes[at as usize].parent;
            }
            let mut full = path.to_path_buf();
            full.extend(parts.iter().rev());
            size.top.push(FileInfo {
                bytes,
                path: full,
                modified: to_system_time(self.nodes[id as usize].modified),
            });
        }
        Some(size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_run_lists() {
        let mut attr = vec![0u8; 0x40];
        attr[0x20] = 0x40;
        // 0x18 clusters at 0x5634, then 4 clusters 0x10 before that.
        attr.extend([0x21, 0x18, 0x34, 0x56, 0x11, 0x04, 0xF0, 0x00]);
        assert_eq!(runs(&attr), [(Some(0x5634), 0x18), (Some(0x5624), 4)]);
    }

    #[test]
    fn sums_a_tree() {
        let node = |name: &str, parent, size, dir| Node {
            name: name.into(),
            parent,
            size,
            disk: size / 2,
            used: true,
            dir,
            ..Default::default()
        };
        let mut nodes: Vec<Node> = Vec::new();
        nodes.resize_with(30, Node::default);
        nodes[5] = node(".", 5, 0, true);
        nodes[24] = node("Daten", 5, 0, true);
        nodes[25] = node("a.bin", 24, 1000, false);
        nodes[26] = node("tief", 24, 0, true);
        nodes[27] = node("b.bin", 26, 5000, false);
        nodes[28] = node("link", 24, 999, false);
        nodes[28].link = true;
        let index = Index::build("L:".into(), nodes);
        let size = index.size_of(Path::new(r"L:\daten"), false).unwrap();
        assert_eq!((size.bytes, size.files), (6000, 2));
        assert_eq!(size.top[0].path, Path::new(r"L:\daten\tief\b.bin"));
        assert_eq!(index.size_of(Path::new(r"L:\Daten"), true).unwrap().bytes, 3000);
        assert!(index.size_of(Path::new(r"C:\Daten"), false).is_none());
        assert!(index.size_of(Path::new(r"L:\fehlt"), false).is_none());
    }

    fn put(b: &mut [u8], at: usize, bytes: &[u8]) {
        b[at..at + bytes.len()].copy_from_slice(bytes);
    }

    fn resident_attr(kind: u32, content: &[u8]) -> Vec<u8> {
        let mut a = vec![0u8; (0x18 + content.len() + 7) / 8 * 8];
        let len = a.len() as u32;
        put(&mut a, 0, &kind.to_le_bytes());
        put(&mut a, 4, &len.to_le_bytes());
        put(&mut a, 0x10, &(content.len() as u32).to_le_bytes());
        put(&mut a, 0x14, &0x18u16.to_le_bytes());
        put(&mut a, 0x18, content);
        a
    }

    fn name_attr(name: &str, parent: u64) -> Vec<u8> {
        let units: Vec<u16> = name.encode_utf16().collect();
        let mut c = vec![0u8; 0x42 + units.len() * 2];
        put(&mut c, 0, &(parent | 1 << 48).to_le_bytes());
        c[0x40] = units.len() as u8;
        c[0x41] = 1;
        for (i, u) in units.iter().enumerate() {
            put(&mut c, 0x42 + i * 2, &u.to_le_bytes());
        }
        resident_attr(0x30, &c)
    }

    fn data_attr(size: u64, run: &[u8]) -> Vec<u8> {
        let mut a = vec![0u8; 0x48];
        put(&mut a, 0, &0x80u32.to_le_bytes());
        put(&mut a, 4, &0x48u32.to_le_bytes());
        a[8] = 1;
        put(&mut a, 0x20, &0x40u16.to_le_bytes());
        put(&mut a, 0x28, &size.to_le_bytes());
        put(&mut a, 0x30, &size.to_le_bytes());
        put(&mut a, 0x40, run);
        a
    }

    fn record(flags: u16, base: u64, attrs: &[Vec<u8>]) -> Vec<u8> {
        let mut r = vec![0u8; 1024];
        put(&mut r, 0, b"FILE");
        put(&mut r, 4, &0x30u16.to_le_bytes());
        put(&mut r, 6, &3u16.to_le_bytes());
        put(&mut r, 0x14, &0x38u16.to_le_bytes());
        put(&mut r, 0x16, &flags.to_le_bytes());
        put(&mut r, 0x20, &base.to_le_bytes());
        let mut at = 0x38;
        for a in attrs {
            put(&mut r, at, a);
            at += a.len();
        }
        put(&mut r, at, &u32::MAX.to_le_bytes());
        // Apply the update sequence the way NTFS stores records on disk.
        for i in 1..3 {
            let end = i * 512 - 2;
            let original = [r[end], r[end + 1]];
            put(&mut r, 0x30 + i * 2, &original);
            put(&mut r, end, &[7, 7]);
        }
        put(&mut r, 0x30, &[7, 7]);
        r
    }

    #[test]
    fn reads_a_synthetic_volume() {
        let cluster = 4096usize;
        let mut image = vec![0u8; cluster * 16];
        put(&mut image, 3, b"NTFS    ");
        put(&mut image, 0x0B, &512u16.to_le_bytes());
        image[0x0D] = 8;
        put(&mut image, 0x30, &2u64.to_le_bytes());
        image[0x40] = 0xF6; // 1024-byte records

        let mut mft = vec![0u8; 32 * 1024];
        let mut set = |n: usize, r: Vec<u8>| put(&mut mft, n * 1024, &r);
        // The MFT itself: 8 clusters in two runs (at cluster 2 and at cluster 10).
        set(0, record(1, 0, &[data_attr(32 * 1024, &[0x11, 4, 2, 0x11, 4, 8, 0])]));
        set(5, record(3, 0, &[name_attr(".", 5)]));
        set(24, record(3, 0, &[name_attr("Spiele", 5)]));
        set(25, record(1, 0, &[name_attr("groß.rpf", 24), data_attr(3_000_000, &[0])]));
        set(26, record(1, 0, &[name_attr("klein.txt", 24), resident_attr(0x80, &[1; 40])]));
        set(27, record(0, 0, &[name_attr("weg.bin", 24), data_attr(999, &[0])]));
        set(28, record(1, 0, &[name_attr("junction", 24), resident_attr(0xC0, &0xA000_0003u32.to_le_bytes())]));
        set(29, record(1, 0, &[name_attr("verteilt.bin", 24)]));
        set(30, record(1, 29, &[data_attr(500, &[0])]));
        put(&mut image, 2 * cluster, &mft[..4 * cluster]);
        put(&mut image, 10 * cluster, &mft[4 * cluster..]);

        let index = read_volume(&mut std::io::Cursor::new(image), "X:".into(), &|_| {}).unwrap();
        let size = index.size_of(Path::new(r"X:\Spiele"), false).unwrap();
        // Deleted record and junction are left out, the extension record's size is included.
        assert_eq!((size.bytes, size.files), (3_000_540, 3));
        assert_eq!(size.top[0].path, Path::new(r"X:\Spiele\groß.rpf"));
    }

    fn list_entry(vcn: u64, record: u64) -> Vec<u8> {
        let mut e = vec![0u8; 0x20];
        put(&mut e, 0, &0x80u32.to_le_bytes());
        put(&mut e, 4, &0x20u16.to_le_bytes());
        put(&mut e, 8, &vcn.to_le_bytes());
        put(&mut e, 0x10, &(record | 1 << 48).to_le_bytes());
        e
    }

    /// An MFT in three parts: record 0 knows the first, record 6 the second,
    /// and record 17 (which lies in the second part) the third.
    fn fragmented(resident_list: bool) {
        let cluster = 4096usize;
        let mut image = vec![0u8; cluster * 40];
        put(&mut image, 3, b"NTFS    ");
        put(&mut image, 0x0B, &512u16.to_le_bytes());
        image[0x0D] = 8;
        put(&mut image, 0x30, &2u64.to_le_bytes());
        image[0x40] = 0xF6;

        let list: Vec<u8> = [list_entry(0, 0), list_entry(4, 6), list_entry(8, 17)].concat();
        let list_attr = if resident_list {
            resident_attr(0x20, &list)
        } else {
            put(&mut image, 35 * cluster, &list);
            let mut a = data_attr(list.len() as u64, &[0x11, 1, 35, 0]);
            put(&mut a, 0, &0x20u32.to_le_bytes());
            a
        };
        let part = |vcn: u64, run: &[u8]| {
            let mut a = data_attr(0, run);
            put(&mut a, 0x10, &vcn.to_le_bytes());
            a
        };

        let mut mft = vec![0u8; 48 * 1024];
        let mut set = |n: usize, r: Vec<u8>| put(&mut mft, n * 1024, &r);
        set(0, record(1, 0, &[list_attr, data_attr(48 * 1024, &[0x11, 4, 2, 0])]));
        set(6, record(1, 1 << 48, &[part(4, &[0x11, 4, 20, 0])]));
        set(17, record(1, 1 << 48, &[part(8, &[0x11, 4, 10, 0])]));
        set(5, record(3, 0, &[name_attr(".", 5)]));
        set(24, record(3, 0, &[name_attr("Spiele", 5)]));
        set(40, record(1, 0, &[name_attr("hinten.bin", 24), data_attr(12345, &[0])]));
        put(&mut image, 2 * cluster, &mft[..4 * cluster]);
        put(&mut image, 20 * cluster, &mft[4 * cluster..8 * cluster]);
        put(&mut image, 10 * cluster, &mft[8 * cluster..]);

        let index = read_volume(&mut std::io::Cursor::new(image), "X:".into(), &|_| {}).unwrap();
        let size = index.size_of(Path::new(r"X:\Spiele"), false).unwrap();
        assert_eq!((size.bytes, size.files), (12345, 1));
    }

    #[test]
    fn reads_a_fragmented_mft() {
        fragmented(true);
    }

    #[test]
    fn reads_a_fragmented_mft_with_external_list() {
        fragmented(false);
    }

    /// Reads the real L: drive (needs admin) and compares with a normal scan.
    #[test]
    #[ignore]
    fn matches_normal_scan() {
        let started = std::time::Instant::now();
        let index = Index::scan("L:", &|_| {}).unwrap();
        println!("MFT read: {:?}, {} records", started.elapsed(), index.nodes.len());
        for folder in env::var("OG_COMPARE").unwrap().split(';') {
            let t = std::time::Instant::now();
            let fast = index.size_of(Path::new(folder), false).unwrap();
            let fast_time = t.elapsed();
            let t = std::time::Instant::now();
            let slow = dir_size(Path::new(folder), &AtomicBool::new(false));
            println!(
                "{folder}\n  mft:    {} bytes, {} files, {:?}\n  normal: {} bytes, {} files, {:?}, {} errors",
                fast.bytes, fast.files, fast_time, slow.bytes, slow.files, t.elapsed(), slow.errors
            );
        }
    }
}
