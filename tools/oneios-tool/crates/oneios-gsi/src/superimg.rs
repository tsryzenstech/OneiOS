//! Dynamic partitions (`super`): read the liblp metadata, read one logical partition out of a `super` image and write
//! a new image into the place it already has.
//!
//! The S24 Ultra has no A/B slots and whether its recovery offers fastbootd is not known, so the fallback is a whole
//! `super.img` for download mode. The new system image is smaller than the stock one, so the partition table is copied
//! unchanged: every other partition keeps its exact bytes, and going back is the stock file again.

use anyhow::{bail, ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::path::Path;

use crate::sparse::{self, BlockSource, SparseWriter, BLOCK};

const GEOMETRY_MAGIC: u32 = 0x616c_4467;
const HEADER_MAGIC: u32 = 0x414c_5030;
const GEOMETRY_OFFSET: u64 = 4096;
const METADATA_OFFSET: u64 = 12288;
const SECTOR: u64 = 512;
const TARGET_LINEAR: u32 = 0;

fn u32_at(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn u64_at(b: &[u8], off: usize) -> u64 {
    u64::from(u32_at(b, off)) | u64::from(u32_at(b, off + 4)) << 32
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Partition {
    pub name: String,
    pub group: String,
    /// Byte ranges of `super`, in the partition's order: (offset, length).
    pub extents: Vec<(u64, u64)>,
}

impl Partition {
    pub fn size(&self) -> u64 {
        self.extents.iter().map(|e| e.1).sum()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SuperLayout {
    /// Size of the `super` block device the metadata was made for.
    pub device_size: u64,
    pub partitions: Vec<Partition>,
    /// Size limit of each group (0 = none).
    pub groups: Vec<(String, u64)>,
}

impl SuperLayout {
    pub fn partition(&self, name: &str) -> Result<&Partition> {
        self.partitions.iter().find(|p| p.name == name).with_context(|| {
            let names: Vec<_> = self.partitions.iter().map(|p| p.name.as_str()).collect();
            format!("no partition {name:?} in super (it has {})", names.join(", "))
        })
    }
}

fn name36(b: &[u8]) -> String {
    let end = b.iter().position(|c| *c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).into_owned()
}

/// One of the header's four table descriptors: its entries, each at least `min` bytes long.
fn table<'a>(header: &[u8], tables: &'a [u8], index: usize, min: usize) -> Result<Vec<&'a [u8]>> {
    let at = 80 + index * 12;
    let (off, count, size) =
        (u32_at(header, at) as usize, u32_at(header, at + 4) as usize, u32_at(header, at + 8) as usize);
    ensure!(size >= min, "super metadata table {index} has entries of {size} bytes");
    let end = count.checked_mul(size).and_then(|n| n.checked_add(off)).context("super metadata table overflows")?;
    ensure!(end <= tables.len(), "super metadata table {index} is out of bounds");
    Ok(tables[off..end].chunks_exact(size).collect())
}

/// Read and check the first metadata slot.
pub fn read_layout(src: &dyn BlockSource) -> Result<SuperLayout> {
    let mut geometry = [0u8; 52];
    src.read_at(GEOMETRY_OFFSET, &mut geometry).context("read the super geometry")?;
    ensure!(u32_at(&geometry, 0) == GEOMETRY_MAGIC, "not a super image (no liblp geometry)");
    let max = u32_at(&geometry, 40) as usize;
    ensure!((256..=16 << 20).contains(&max), "super metadata size {max} is invalid");

    let mut raw = vec![0u8; max];
    src.read_at(METADATA_OFFSET, &mut raw).context("read the super metadata")?;
    ensure!(u32_at(&raw, 0) == HEADER_MAGIC, "super metadata has no header");
    let major = u16::from_le_bytes([raw[4], raw[5]]);
    ensure!(major == 10, "super metadata version {major} is not supported");
    let header_size = u32_at(&raw, 8) as usize;
    let tables_size = u32_at(&raw, 44) as usize;
    ensure!(
        header_size >= 128 && header_size.checked_add(tables_size).is_some_and(|n| n <= max),
        "super metadata header is damaged"
    );
    let mut header = raw[..header_size].to_vec();
    header[12..44].fill(0);
    ensure!(Sha256::digest(&header).as_slice() == &raw[12..44], "super metadata header checksum does not match");
    let tables = &raw[header_size..header_size + tables_size];
    ensure!(Sha256::digest(tables).as_slice() == &raw[48..80], "super metadata tables checksum does not match");

    let extents = table(&header, tables, 1, 24)?;
    let groups: Vec<(String, u64)> =
        table(&header, tables, 2, 48)?.iter().map(|g| (name36(&g[..36]), u64_at(g, 40))).collect();
    let device = *table(&header, tables, 3, 24)?.first().context("super metadata names no block device")?;
    let mut partitions = Vec::new();
    for p in table(&header, tables, 0, 52)? {
        let name = name36(&p[..36]);
        let (first, count) = (u32_at(p, 40) as usize, u32_at(p, 44) as usize);
        let own = extents.get(first..first.saturating_add(count)).with_context(|| format!("{name}: extents"))?;
        let mut ranges = Vec::new();
        for e in own {
            ensure!(u32_at(e, 8) == TARGET_LINEAR, "{name}: only linear extents are supported");
            ensure!(u32_at(e, 20) == 0, "{name}: extents on a second device are not supported");
            ranges.push((u64_at(e, 12) * SECTOR, u64_at(e, 0) * SECTOR));
        }
        let group = groups.get(u32_at(p, 48) as usize).map(|g| g.0.clone()).unwrap_or_default();
        partitions.push(Partition { name, group, extents: ranges });
    }
    Ok(SuperLayout { device_size: u64_at(device, 16), partitions, groups })
}

/// A logical partition as an image of its own.
pub struct LogicalPartition<'a> {
    src: &'a dyn BlockSource,
    extents: Vec<(u64, u64)>,
    len: u64,
}

impl<'a> LogicalPartition<'a> {
    pub fn open(src: &'a dyn BlockSource, name: &str) -> Result<Self> {
        let layout = read_layout(src)?;
        let p = layout.partition(name)?;
        for (off, len) in &p.extents {
            ensure!(off + len <= src.len(), "{name} lies past the end of the image (incomplete file?)");
        }
        Ok(Self { src, extents: p.extents.clone(), len: p.size() })
    }

    /// The parts of `super` behind a range of the partition.
    fn parts(&self, off: u64, len: u64) -> Vec<(u64, u64)> {
        let mut out = Vec::new();
        let (mut at, end, mut start) = (off, off + len, 0u64);
        for (phys, size) in &self.extents {
            if at < end && at < start + size {
                let n = (start + size - at).min(end - at);
                out.push((phys + (at - start), n));
                at += n;
            }
            start += size;
        }
        out
    }
}

impl BlockSource for LogicalPartition<'_> {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<()> {
        ensure!(off + buf.len() as u64 <= self.len, "read past the end of the partition");
        let mut done = 0usize;
        for (at, n) in self.parts(off, buf.len() as u64) {
            self.src.read_at(at, &mut buf[done..done + n as usize])?;
            done += n as usize;
        }
        Ok(())
    }

    fn is_unwritten(&self, off: u64, len: u64) -> bool {
        self.parts(off, len).iter().all(|(at, n)| self.src.is_unwritten(*at, *n))
    }
}

/// Write `out` (sparse): `base` with the content of `name` replaced by `image`, everything else unchanged.
pub fn replace_partition(base: &Path, name: &str, image: &Path, out: &Path) -> Result<SuperLayout> {
    let src = sparse::open(base)?;
    let new = sparse::open(image)?;
    let layout = read_layout(src.as_ref())?;
    ensure!(
        layout.device_size == src.len(),
        "{} is {} bytes, its partition table is for a device of {}",
        base.display(),
        src.len(),
        layout.device_size
    );
    let p = layout.partition(name)?;
    let block = BLOCK as u64;
    if new.len() > p.size() {
        bail!(
            "{} is {} bytes, {name} has only {}: build a smaller image (--size-mib)",
            image.display(),
            new.len(),
            p.size()
        );
    }
    ensure!(new.len().is_multiple_of(block), "{} is not a whole number of blocks", image.display());
    // (offset in super, length, offset in the partition), in the order of super.
    let mut order = Vec::new();
    let mut start = 0u64;
    for (off, len) in &p.extents {
        ensure!(off.is_multiple_of(block) && len.is_multiple_of(block), "{name}: extents are not block aligned");
        order.push((*off, *len, start));
        start += len;
    }
    order.sort_unstable();
    for q in layout.partitions.iter().filter(|q| q.name != name) {
        for (off, len) in &q.extents {
            let shared = order.iter().any(|(o, l, _)| off < &(o + l) && *o < off + len);
            ensure!(!shared, "{name} and {} share blocks of super", q.name);
        }
    }

    let mut w = SparseWriter::create(out)?;
    let mut at = 0u64;
    for (off, len, logical) in order {
        sparse::copy_range(src.as_ref(), at, off - at, &mut w)?;
        let fresh = new.len().saturating_sub(logical).min(len);
        sparse::copy_range(new.as_ref(), logical, fresh, &mut w)?;
        // What the new image does not reach must not keep pieces of the old one: zeros, a few bytes when sparse.
        let zeros = vec![0u8; 1 << 20];
        let mut left = len - fresh;
        while left > 0 {
            let n = left.min(zeros.len() as u64);
            w.data(&zeros[..n as usize])?;
            left -= n;
        }
        at = off + len;
    }
    sparse::copy_range(src.as_ref(), at, src.len() - at, &mut w)?;
    w.finish()?;
    Ok(layout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const SIZE: usize = 2 << 20;

    fn put(b: &mut [u8], at: usize, bytes: &[u8]) {
        b[at..at + bytes.len()].copy_from_slice(bytes);
    }

    /// `system` in two extents (40 and 24 blocks) with `vendor` between them.
    fn super_image() -> Vec<u8> {
        let mut img: Vec<u8> = (0..SIZE).map(|i| (i / BLOCK) as u8 ^ 0x5a).collect();
        put(&mut img, GEOMETRY_OFFSET as usize, &[0u8; 52]);
        put(&mut img, GEOMETRY_OFFSET as usize, &GEOMETRY_MAGIC.to_le_bytes());
        put(&mut img, GEOMETRY_OFFSET as usize + 40, &4096u32.to_le_bytes());

        let mut tables = Vec::new();
        let mut offsets = Vec::new();
        let entry = |size: usize, name: &str, rest: &[u8]| {
            let mut e = vec![0u8; size];
            e[..name.len()].copy_from_slice(name.as_bytes());
            e[36..36 + rest.len()].copy_from_slice(rest);
            e
        };
        let words = |w: [u32; 4]| w.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>();
        offsets.push((tables.len(), 2, 52));
        tables.extend(entry(52, "system", &words([1, 0, 2, 0])));
        tables.extend(entry(52, "vendor", &words([1, 2, 1, 0])));
        offsets.push((tables.len(), 3, 24));
        for (blocks, at) in [(40u64, 64u64), (24, 256), (100, 128)] {
            tables.extend((blocks * 8).to_le_bytes());
            tables.extend(TARGET_LINEAR.to_le_bytes());
            tables.extend((at * 8).to_le_bytes());
            tables.extend(0u32.to_le_bytes());
        }
        offsets.push((tables.len(), 1, 48));
        let mut group = vec![0u8; 48];
        group[..4].copy_from_slice(b"main");
        group[40..].copy_from_slice(&(1u64 << 20).to_le_bytes());
        tables.extend(group);
        offsets.push((tables.len(), 1, 64));
        let mut device = vec![0u8; 64];
        device[16..24].copy_from_slice(&(SIZE as u64).to_le_bytes());
        tables.extend(device);

        let mut header = vec![0u8; 256];
        put(&mut header, 0, &HEADER_MAGIC.to_le_bytes());
        put(&mut header, 4, &[10, 0, 2, 0]);
        put(&mut header, 8, &256u32.to_le_bytes());
        put(&mut header, 44, &(tables.len() as u32).to_le_bytes());
        put(&mut header, 48, &Sha256::digest(&tables));
        for (i, (off, count, size)) in offsets.iter().enumerate() {
            put(&mut header, 80 + i * 12, &(*off as u32).to_le_bytes());
            put(&mut header, 84 + i * 12, &(*count as u32).to_le_bytes());
            put(&mut header, 88 + i * 12, &(*size as u32).to_le_bytes());
        }
        let sum = Sha256::digest(&header);
        put(&mut header, 12, &sum);
        put(&mut img, METADATA_OFFSET as usize, &header);
        put(&mut img, METADATA_OFFSET as usize + 256, &tables);
        img
    }

    fn temp(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("oneios-super-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn read(path: &Path) -> Vec<u8> {
        let src = sparse::open(path).unwrap();
        let mut b = vec![0u8; src.len() as usize];
        src.read_at(0, &mut b).unwrap();
        b
    }

    #[test]
    fn replaces_one_partition_and_nothing_else() {
        let dir = temp("replace");
        let base = super_image();
        fs::write(dir.join("super.img"), &base).unwrap();
        let new: Vec<u8> = (0..50 * BLOCK).map(|i| (i % 241) as u8).collect();
        fs::write(dir.join("new.img"), &new).unwrap();
        let layout =
            replace_partition(&dir.join("super.img"), "system", &dir.join("new.img"), &dir.join("out.img")).unwrap();
        assert_eq!(layout.partition("system").unwrap().size(), 64 * BLOCK as u64);
        assert_eq!(layout.groups, vec![("main".to_owned(), 1 << 20)]);

        let out = read(&dir.join("out.img"));
        let mut want = base.clone();
        want[64 * BLOCK..104 * BLOCK].copy_from_slice(&new[..40 * BLOCK]);
        want[256 * BLOCK..266 * BLOCK].copy_from_slice(&new[40 * BLOCK..]);
        want[266 * BLOCK..280 * BLOCK].fill(0);
        assert!(out == want, "only system's blocks may change");

        let src = sparse::open(&dir.join("out.img")).unwrap();
        let part = LogicalPartition::open(src.as_ref(), "system").unwrap();
        let mut back = vec![0u8; 50 * BLOCK];
        part.read_at(0, &mut back).unwrap();
        assert!(back == new);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn refuses_a_damaged_table_and_an_image_that_does_not_fit() {
        let dir = temp("refuse");
        let base = super_image();
        fs::write(dir.join("super.img"), &base).unwrap();
        fs::write(dir.join("big.img"), vec![1u8; 65 * BLOCK]).unwrap();
        let run = |image: &str| {
            let err = replace_partition(&dir.join("super.img"), "system", &dir.join(image), &dir.join("out.img"));
            format!("{:#}", err.err().unwrap())
        };
        assert!(run("big.img").contains("smaller image"), "{}", run("big.img"));
        let mut broken = base.clone();
        broken[METADATA_OFFSET as usize + 256 + 3] ^= 1;
        fs::write(dir.join("super.img"), &broken).unwrap();
        assert!(run("big.img").contains("checksum"));
        fs::write(dir.join("super.img"), vec![0u8; SIZE]).unwrap();
        assert!(run("big.img").contains("not a super image"));
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Against the first MiB of a real `super` (`dd if=/dev/block/by-name/super bs=4096 count=256`).
    #[test]
    fn reads_a_real_partition_table_when_one_is_given() {
        let Some(path) = std::env::var_os("ONEIOS_SUPER_HEAD") else { return };
        let layout = read_layout(sparse::open(Path::new(&path)).unwrap().as_ref()).unwrap();
        println!("device {} groups {:?}", layout.device_size, layout.groups);
        for p in &layout.partitions {
            println!("{} ({}): {} bytes, {:?}", p.name, p.group, p.size(), p.extents);
        }
        assert!(layout.partition("system").unwrap().size() > 0);
    }
}
