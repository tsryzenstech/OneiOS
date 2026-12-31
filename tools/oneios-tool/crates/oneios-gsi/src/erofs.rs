//! Read-only EROFS reader: extracts a tree and keeps what an unprivileged extraction loses.
//!
//! Samsung ships `system` as EROFS. `fsck.erofs --extract` run without root drops owners, modes, SELinux labels and
//! file capabilities, and an Android system without them does not boot (init refuses rc files root does not own).
//! This reader returns them with every path, so the builder can write the same ones into the new image.
//!
//! Covers what One UI 9's images use (checked on the phone's `odm`, `system_dlkm` and `system_ext`): 4 KiB blocks,
//! plain, inline and LZ4 layouts with full or compact indexes. Anything else is refused by name, never guessed.

use anyhow::{bail, ensure, Context, Result};
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use crate::sparse::BlockSource;

const SUPER_OFFSET: u64 = 1024;
const MAGIC: u32 = 0xe0f5_e1e2;
const BLOCK: usize = 4096;
/// LZ4 blocks padded at the front: the only incompatible feature this reader knows.
const INCOMPAT_ZERO_PADDING: u32 = 1;

const S_IFMT: u16 = 0o170000;
const S_IFDIR: u16 = 0o040000;
const S_IFREG: u16 = 0o100000;
const S_IFLNK: u16 = 0o120000;

const LAYOUT_PLAIN: u16 = 0;
const LAYOUT_LZ4_FULL: u16 = 1;
const LAYOUT_INLINE: u16 = 2;
const LAYOUT_LZ4_COMPACT: u16 = 3;

const CLUSTER_PLAIN: u8 = 0;
const CLUSTER_HEAD: u8 = 1;
const CLUSTER_NONHEAD: u8 = 2;

fn u16_at(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

fn u32_at(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn u64_at(b: &[u8], off: usize) -> u64 {
    u64::from(u32_at(b, off)) | u64::from(u32_at(b, off + 4)) << 32
}

/// One path of the image with everything Android needs of it. `path` has no leading slash; the root is "".
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Entry {
    pub path: String,
    /// The full `st_mode`, type bits included.
    pub mode: u16,
    pub uid: u32,
    pub gid: u32,
    pub size: u64,
    pub xattrs: Vec<(String, Vec<u8>)>,
    nid: u64,
}

impl Entry {
    pub fn is_dir(&self) -> bool {
        self.mode & S_IFMT == S_IFDIR
    }

    pub fn is_symlink(&self) -> bool {
        self.mode & S_IFMT == S_IFLNK
    }

    pub fn is_file(&self) -> bool {
        self.mode & S_IFMT == S_IFREG
    }
}

struct Inode {
    layout: u16,
    mode: u16,
    uid: u32,
    gid: u32,
    size: u64,
    raw_blkaddr: u32,
    /// Where the inode's own data (inline tail or cluster index) starts.
    body: u64,
    xattr_at: u64,
    xattr_len: usize,
}

/// A run of the file that one physical block holds.
struct Extent {
    start: u64,
    end: u64,
    block: u64,
    plain: bool,
}

pub struct Erofs<'a> {
    src: &'a dyn BlockSource,
    meta: u64,
    xattrs: u64,
    root: u64,
}

impl<'a> Erofs<'a> {
    pub fn open(src: &'a dyn BlockSource) -> Result<Self> {
        let mut sb = [0u8; 128];
        src.read_at(SUPER_OFFSET, &mut sb).context("read the EROFS superblock")?;
        ensure!(u32_at(&sb, 0) == MAGIC, "not an EROFS image");
        ensure!(sb[12] == 12, "EROFS block size 2^{} is not supported (4 KiB only)", sb[12]);
        let incompat = u32_at(&sb, 80);
        ensure!(
            incompat & !INCOMPAT_ZERO_PADDING == 0,
            "EROFS features {incompat:#x} are not supported (only LZ4 with 4 KiB clusters is)"
        );
        let blocks = u64::from(u32_at(&sb, 36));
        ensure!(blocks * BLOCK as u64 <= src.len(), "EROFS image is cut off ({} of {blocks} blocks)", src.len() / 4096);
        Ok(Self {
            src,
            meta: u64::from(u32_at(&sb, 40)) * BLOCK as u64,
            xattrs: u64::from(u32_at(&sb, 44)) * BLOCK as u64,
            root: u64::from(u16_at(&sb, 14)),
        })
    }

    fn inode(&self, nid: u64) -> Result<Inode> {
        let at = self.meta + nid * 32;
        let mut b = [0u8; 64];
        self.src.read_at(at, &mut b[..32])?;
        let format = u16_at(&b, 0);
        ensure!(format & !0xf == 0, "inode {nid}: unknown format {format:#x}");
        let extended = format & 1 == 1;
        let (size, uid, gid, head) = if extended {
            self.src.read_at(at + 32, &mut b[32..])?;
            (u64_at(&b, 8), u32_at(&b, 24), u32_at(&b, 28), 64u64)
        } else {
            (u64::from(u32_at(&b, 8)), u32::from(u16_at(&b, 24)), u32::from(u16_at(&b, 26)), 32u64)
        };
        let icount = usize::from(u16_at(&b, 2));
        let xattr_len = if icount == 0 { 0 } else { 12 + (icount - 1) * 4 };
        Ok(Inode {
            layout: (format >> 1) & 7,
            mode: u16_at(&b, 4),
            uid,
            gid,
            size,
            raw_blkaddr: u32_at(&b, 16),
            body: at + head + xattr_len as u64,
            xattr_at: at + head,
            xattr_len,
        })
    }

    fn xattr(&self, b: &[u8]) -> Result<((String, Vec<u8>), usize)> {
        ensure!(b.len() >= 4, "xattr entry is cut off");
        let (name_len, index, value_len) = (usize::from(b[0]), b[1], usize::from(u16_at(b, 2)));
        let prefix = match index {
            1 => "user.",
            2 => "system.posix_acl_access",
            3 => "system.posix_acl_default",
            4 => "trusted.",
            6 => "security.",
            other => bail!("xattr name index {other} is not supported"),
        };
        let end = 4 + name_len + value_len;
        ensure!(b.len() >= end, "xattr entry is cut off");
        let name = std::str::from_utf8(&b[4..4 + name_len]).context("xattr name")?;
        Ok(((format!("{prefix}{name}"), b[4 + name_len..end].to_vec()), end.next_multiple_of(4)))
    }

    fn inode_xattrs(&self, inode: &Inode) -> Result<Vec<(String, Vec<u8>)>> {
        if inode.xattr_len == 0 {
            return Ok(Vec::new());
        }
        let mut b = vec![0u8; inode.xattr_len];
        self.src.read_at(inode.xattr_at, &mut b)?;
        let mut out = Vec::new();
        let shared = usize::from(b[4]);
        ensure!(12 + shared * 4 <= b.len(), "shared xattr list is cut off");
        for i in 0..shared {
            let at = self.xattrs + u64::from(u32_at(&b, 12 + i * 4)) * 4;
            let mut head = [0u8; 4];
            self.src.read_at(at, &mut head)?;
            let mut entry = vec![0u8; 4 + usize::from(head[0]) + usize::from(u16_at(&head, 2))];
            self.src.read_at(at, &mut entry)?;
            out.push(self.xattr(&entry)?.0);
        }
        let mut at = 12 + shared * 4;
        // Padding after the last entry reads as an empty one.
        while at + 4 <= b.len() && b[at + 1] != 0 {
            let (entry, used) = self.xattr(&b[at..])?;
            out.push(entry);
            at += used;
        }
        Ok(out)
    }

    /// Cluster heads, in order, turned into the runs of the file each physical block holds.
    fn extents(&self, inode: &Inode) -> Result<Vec<Extent>> {
        let count = inode.size.div_ceil(BLOCK as u64) as usize;
        let header_at = inode.body.next_multiple_of(8);
        let mut header = [0u8; 8];
        self.src.read_at(header_at, &mut header)?;
        let advise = u16_at(&header, 4);
        ensure!(header[6] == 0, "compression algorithm {:#x} is not supported (LZ4 only)", header[6]);
        ensure!(header[7] == 0, "cluster size bits {:#x} are not supported", header[7]);
        ensure!(advise & !1 == 0, "cluster options {advise:#x} are not supported");
        let mut heads = if inode.layout == LAYOUT_LZ4_FULL {
            self.full_heads(header_at + 16, count)?
        } else {
            self.compact_heads(header_at + 8, count, advise & 1 == 1)?
        };
        // The last index may mark the end of the file itself.
        heads.retain(|h| h.0 < inode.size);
        ensure!(heads.first().is_some_and(|h| h.0 == 0), "compressed file does not start with a cluster head");
        Ok(heads
            .iter()
            .enumerate()
            .map(|(i, &(start, plain, block))| Extent {
                start,
                end: heads.get(i + 1).map_or(inode.size, |next| next.0),
                block,
                plain,
            })
            .collect())
    }

    fn full_heads(&self, at: u64, count: usize) -> Result<Vec<(u64, bool, u64)>> {
        let mut b = vec![0u8; count * 8];
        self.src.read_at(at, &mut b)?;
        let mut heads = Vec::new();
        for (i, c) in b.chunks_exact(8).enumerate() {
            let kind = (u16_at(c, 0) & 3) as u8;
            match kind {
                CLUSTER_PLAIN | CLUSTER_HEAD => heads.push((
                    (i * BLOCK) as u64 + u64::from(u16_at(c, 2)),
                    kind == CLUSTER_PLAIN,
                    u64::from(u32_at(c, 4)),
                )),
                CLUSTER_NONHEAD => {}
                _ => bail!("cluster {i} uses a second compression head"),
            }
        }
        Ok(heads)
    }

    /// Compact indexes come in packs: 2 clusters in 8 bytes, or 16 in 32, each ending with a base block number.
    fn compact_heads(&self, base: u64, count: usize, two_byte: bool) -> Result<Vec<(u64, bool, u64)>> {
        let first = (((32 - base % 32) / 4) & 7) as usize;
        let first = first.min(count);
        let packed = if two_byte { (count - first) / 16 * 16 } else { 0 };
        let mut heads = Vec::new();
        let mut at = base;
        let mut lcn = 0usize;
        while lcn < count {
            let pack16 = lcn >= first && lcn < first + packed;
            let (clusters, bytes, bits) = if pack16 { (16usize, 32usize, 14usize) } else { (2, 8, 16) };
            let mut b = [0u8; 36];
            self.src.read_at(at, &mut b[..bytes])?;
            let base_block = u64::from(u32_at(&b, bytes - 4));
            let mut heads_seen = 0u64;
            for i in 0..clusters.min(count - lcn) {
                let pos = bits * i;
                let v = u32_at(&b, pos / 8) >> (pos % 8);
                let (low, kind) = (v & 0xfff, ((v >> 12) & 3) as u8);
                match kind {
                    CLUSTER_PLAIN | CLUSTER_HEAD => {
                        heads_seen += 1;
                        heads.push((
                            ((lcn + i) * BLOCK) as u64 + u64::from(low),
                            kind == CLUSTER_PLAIN,
                            base_block + heads_seen,
                        ));
                    }
                    CLUSTER_NONHEAD => {}
                    _ => bail!("cluster {} uses a second compression head", lcn + i),
                }
            }
            at += bytes as u64;
            lcn += clusters;
        }
        Ok(heads)
    }

    /// Hand the file's content to `out`, in order.
    fn read(&self, inode: &Inode, out: &mut dyn FnMut(&[u8]) -> Result<()>) -> Result<()> {
        let block = BLOCK as u64;
        match inode.layout {
            LAYOUT_PLAIN | LAYOUT_INLINE => {
                let tail = if inode.layout == LAYOUT_INLINE { inode.size % block } else { 0 };
                let (mut at, mut left) = (u64::from(inode.raw_blkaddr) * block, inode.size - tail);
                let mut buf = vec![0u8; (left as usize).min(1 << 20)];
                while left > 0 {
                    let n = (left as usize).min(buf.len());
                    self.src.read_at(at, &mut buf[..n])?;
                    out(&buf[..n])?;
                    at += n as u64;
                    left -= n as u64;
                }
                if tail > 0 {
                    let mut buf = vec![0u8; tail as usize];
                    self.src.read_at(inode.body, &mut buf)?;
                    out(&buf)?;
                }
                Ok(())
            }
            LAYOUT_LZ4_FULL | LAYOUT_LZ4_COMPACT => {
                let extents = self.extents(inode)?;
                // The blocks of a file are consecutive: read a window of them at once.
                let mut window = Vec::new();
                let mut window_at = 0u64;
                let mut plain = Vec::new();
                for (i, e) in extents.iter().enumerate() {
                    let held = window_at..window_at + (window.len() / BLOCK) as u64;
                    if !held.contains(&e.block) {
                        let run = extents[i..].iter().take(256).zip(0u64..).take_while(|(x, k)| x.block == e.block + k);
                        window.resize(run.count() * BLOCK, 0);
                        self.src.read_at(e.block * block, &mut window)?;
                        window_at = e.block;
                    }
                    let off = ((e.block - window_at) as usize) * BLOCK;
                    let input = &window[off..off + BLOCK];
                    ensure!(e.end > e.start, "cluster at {} is empty", e.start);
                    let want = (e.end - e.start) as usize;
                    if e.plain {
                        ensure!(want <= BLOCK, "stored cluster at {} is longer than its block", e.start);
                        out(&input[..want])?;
                    } else {
                        let skip = input.iter().position(|b| *b != 0).context("empty compressed block")?;
                        lz4_block(&input[skip..], want, &mut plain)
                            .with_context(|| format!("decompress the cluster at {}", e.start))?;
                        out(&plain)?;
                    }
                }
                Ok(())
            }
            other => bail!("data layout {other} is not supported"),
        }
    }

    fn read_all(&self, inode: &Inode) -> Result<Vec<u8>> {
        let mut data = Vec::with_capacity(inode.size as usize);
        self.read(inode, &mut |b| {
            data.extend_from_slice(b);
            Ok(())
        })?;
        Ok(data)
    }

    fn dir(&self, inode: &Inode) -> Result<Vec<(String, u64)>> {
        let data = self.read_all(inode)?;
        let mut out = Vec::new();
        for block in data.chunks(BLOCK) {
            ensure!(block.len() >= 12, "directory block is cut off");
            let count = usize::from(u16_at(block, 8)) / 12;
            ensure!(count > 0 && count * 12 <= block.len(), "directory block is damaged");
            for i in 0..count {
                let start = usize::from(u16_at(block, i * 12 + 8));
                let end = if i + 1 < count { usize::from(u16_at(block, (i + 1) * 12 + 8)) } else { block.len() };
                let name = block.get(start..end).context("directory entry is damaged")?;
                let name = name.split(|b| *b == 0).next().unwrap_or_default();
                let name = std::str::from_utf8(name).context("file name is not UTF-8")?;
                ensure!(!name.is_empty() && !name.contains('/'), "directory entry has the invalid name {name:?}");
                if name != "." && name != ".." {
                    out.push((name.to_owned(), u64_at(block, i * 12)));
                }
            }
        }
        Ok(out)
    }

    /// Every path, parents before children. `skip` drops a path and everything under it.
    pub fn list(&self, skip: &dyn Fn(&str) -> bool) -> Result<Vec<Entry>> {
        let mut out = Vec::new();
        let mut todo = vec![(String::new(), self.root)];
        while let Some((path, nid)) = todo.pop() {
            let inode = self.inode(nid).with_context(|| format!("/{path}"))?;
            let entry = Entry {
                xattrs: self.inode_xattrs(&inode).with_context(|| format!("/{path}"))?,
                mode: inode.mode,
                uid: inode.uid,
                gid: inode.gid,
                size: inode.size,
                path,
                nid,
            };
            if entry.is_dir() {
                ensure!(entry.path.split('/').count() < 64, "directories are nested too deep (a loop?)");
                for (name, child) in self.dir(&inode).with_context(|| format!("/{}", entry.path))? {
                    let path = if entry.path.is_empty() { name } else { format!("{}/{name}", entry.path) };
                    if !skip(&path) {
                        todo.push((path, child));
                    }
                }
            }
            out.push(entry);
        }
        Ok(out)
    }

    /// Write `entries` under `dest`. Owners, modes and labels are the caller's to apply to the finished image.
    pub fn extract(&self, entries: &[Entry], dest: &Path) -> Result<()> {
        refuse_case_collisions(entries, dest)?;
        let mut first: HashMap<u64, &str> = HashMap::new();
        let mut files = Vec::new();
        let mut links = Vec::new();
        for e in entries {
            let to = dest.join(&e.path);
            if e.is_dir() {
                fs::create_dir_all(&to).with_context(|| format!("mkdir {}", to.display()))?;
            } else if e.is_symlink() {
                let target = String::from_utf8(self.read_all(&self.inode(e.nid)?)?).context("symlink target")?;
                #[cfg(unix)]
                std::os::unix::fs::symlink(&target, &to).with_context(|| format!("symlink {}", to.display()))?;
                #[cfg(not(unix))]
                bail!("{} -> {target}: symlinks need a Unix host", to.display());
            } else if e.is_file() {
                match first.get(&e.nid) {
                    Some(original) => links.push((*original, to)),
                    None => {
                        first.insert(e.nid, &e.path);
                        files.push(e);
                    }
                }
            } else {
                bail!("/{}: special files are not expected in a system image", e.path);
            }
        }
        let next = AtomicUsize::new(0);
        let failed = Mutex::new(None);
        let workers = std::thread::available_parallelism().map_or(4, |n| n.get()).min(8);
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| {
                    while let Some(e) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                        if let Err(err) = self.extract_file(e, &dest.join(&e.path)) {
                            *failed.lock().unwrap() = Some(err.context(format!("extract /{}", e.path)));
                            next.store(files.len(), Ordering::Relaxed);
                        }
                    }
                });
            }
        });
        if let Some(err) = failed.into_inner().unwrap() {
            return Err(err);
        }
        for (original, to) in links {
            fs::hard_link(dest.join(original), &to).with_context(|| format!("link {}", to.display()))?;
        }
        Ok(())
    }

    fn extract_file(&self, e: &Entry, to: &Path) -> Result<()> {
        let mut out = std::io::BufWriter::with_capacity(1 << 20, fs::File::create(to)?);
        let mut written = 0u64;
        self.read(&self.inode(e.nid)?, &mut |b| {
            written += b.len() as u64;
            Ok(out.write_all(b)?)
        })?;
        ensure!(written == e.size, "wrote {written} of {} bytes", e.size);
        Ok(out.flush()?)
    }
}

/// A Mac's default volume cannot hold two names that differ only in case: one file would replace the other silently.
fn refuse_case_collisions(entries: &[Entry], dest: &Path) -> Result<()> {
    let (lower, upper) = (dest.join(".oneios-case"), dest.join(".ONEIOS-CASE"));
    fs::write(&lower, b"")?;
    let folds = upper.exists();
    fs::remove_file(&lower)?;
    if !folds {
        return Ok(());
    }
    let mut seen: HashMap<String, &str> = HashMap::new();
    for e in entries {
        if let Some(other) = seen.insert(e.path.to_lowercase(), &e.path) {
            bail!(
                "/{other} and /{} differ only in case and {} cannot hold both: use a case-sensitive volume",
                e.path,
                dest.display()
            );
        }
    }
    Ok(())
}

/// Decode `want` bytes of an LZ4 block. The last cluster of a file may be cut short, so more output than `want` is
/// not an error, less is.
fn lz4_block(input: &[u8], want: usize, out: &mut Vec<u8>) -> Result<()> {
    fn length(input: &[u8], at: &mut usize, nibble: usize) -> Result<usize> {
        let mut n = nibble;
        if nibble == 15 {
            loop {
                let b = *input.get(*at).context("length is cut off")?;
                *at += 1;
                n += usize::from(b);
                if b != 255 {
                    break;
                }
            }
        }
        Ok(n)
    }
    out.clear();
    out.reserve(want);
    let mut at = 0usize;
    while out.len() < want {
        let token = usize::from(*input.get(at).context("block ended early")?);
        at += 1;
        let literals = length(input, &mut at, token >> 4)?;
        let bytes = input.get(at..at + literals).context("literals are cut off")?;
        out.extend_from_slice(&bytes[..literals.min(want - out.len())]);
        at += literals;
        if out.len() >= want {
            break;
        }
        let offset = usize::from(u16_at(input.get(at..at + 2).context("block ended early")?, 0));
        at += 2;
        let n = (length(input, &mut at, token & 15)? + 4).min(want - out.len());
        ensure!(offset != 0 && offset <= out.len(), "match offset {offset} is out of range");
        let from = out.len() - offset;
        for i in 0..n {
            out.push(out[from + i]);
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::sparse;
    use std::path::PathBuf;

    const LABEL: &[u8] = b"u:object_r:system_file:s0\0";

    /// Assembles a small image by hand: inodes from block 1 on, shared xattrs in block 4, data from block 5 on.
    struct Builder(Vec<u8>);

    impl Builder {
        fn put(&mut self, at: usize, bytes: &[u8]) {
            self.0[at..at + bytes.len()].copy_from_slice(bytes);
        }

        #[allow(clippy::too_many_arguments)]
        fn inode(&mut self, nid: usize, layout: u16, mode: u16, uid: u16, gid: u16, size: u32, raw: u32, xattr: &[u8]) {
            let at = BLOCK + nid * 32;
            let icount = if xattr.is_empty() { 0 } else { (xattr.len() - 12) / 4 + 1 };
            self.put(at, &(layout << 1).to_le_bytes());
            self.put(at + 2, &(icount as u16).to_le_bytes());
            self.put(at + 4, &mode.to_le_bytes());
            self.put(at + 6, &1u16.to_le_bytes());
            self.put(at + 8, &size.to_le_bytes());
            self.put(at + 16, &raw.to_le_bytes());
            self.put(at + 24, &uid.to_le_bytes());
            self.put(at + 26, &gid.to_le_bytes());
            self.put(at + 32, xattr);
        }
    }

    fn dir(entries: &[(&str, u64)]) -> Vec<u8> {
        let mut out = vec![0u8; entries.len() * 12];
        for (i, (name, nid)) in entries.iter().enumerate() {
            let at = out.len() as u16;
            out[i * 12..i * 12 + 8].copy_from_slice(&nid.to_le_bytes());
            out[i * 12 + 8..i * 12 + 10].copy_from_slice(&at.to_le_bytes());
            out.extend_from_slice(name.as_bytes());
        }
        out
    }

    /// A body with one shared entry (the label) and, optionally, one of its own.
    fn xattrs(own: Option<(&str, &[u8])>) -> Vec<u8> {
        let mut out = vec![0u8; 12];
        out[4] = 1;
        out.extend_from_slice(&0u32.to_le_bytes());
        if let Some((name, value)) = own {
            out.extend_from_slice(&[name.len() as u8, 6]);
            out.extend_from_slice(&(value.len() as u16).to_le_bytes());
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(value);
            out.resize(out.len().next_multiple_of(4), 0);
        }
        out
    }

    /// A test image of `(path, mode, gid, content)`, uncompressed, every path with the shared label. Parents must come
    /// before their children and the root ("") first; a directory's content is made here.
    pub(crate) fn pack(files: &[(&str, u16, u16, &[u8])]) -> Vec<u8> {
        let first_data = 1 + files.len();
        let mut data = Vec::new();
        let mut inodes = Vec::new();
        for (i, (path, mode, gid, content)) in files.iter().enumerate() {
            let listing;
            let content = if mode & S_IFMT == S_IFDIR {
                let nid = |j: usize| (j * BLOCK / 32) as u64;
                let children = files.iter().enumerate().skip(1).filter_map(|(j, (p, ..))| {
                    let (parent, name) = p.rsplit_once('/').unwrap_or(("", p));
                    (parent == *path).then_some((name, nid(j)))
                });
                let all: Vec<_> = [(".", nid(i)), ("..", 0)].into_iter().chain(children).collect();
                listing = dir(&all);
                assert!(listing.len() <= BLOCK, "too many files in one test directory");
                &listing[..]
            } else {
                content
            };
            inodes.push((*mode, *gid, content.len() as u32, (first_data + data.len() / BLOCK) as u32));
            data.extend_from_slice(content);
            data.resize(data.len().next_multiple_of(BLOCK), 0);
        }
        let blocks = first_data + data.len() / BLOCK + 1;
        let mut b = Builder(vec![0u8; blocks * BLOCK]);
        for (i, (mode, gid, size, raw)) in inodes.into_iter().enumerate() {
            b.inode(i * BLOCK / 32, LAYOUT_PLAIN, mode, 0, gid, size, raw, &xattrs(None));
        }
        b.put(first_data * BLOCK, &data);
        let label = (blocks - 1) * BLOCK;
        b.put(label, &[7, 6]);
        b.put(label + 2, &(LABEL.len() as u16).to_le_bytes());
        b.put(label + 4, b"selinux");
        b.put(label + 11, LABEL);
        let sb = SUPER_OFFSET as usize;
        b.put(sb, &MAGIC.to_le_bytes());
        b.put(sb + 12, &[12]);
        b.put(sb + 36, &(blocks as u32).to_le_bytes());
        b.put(sb + 40, &1u32.to_le_bytes());
        b.put(sb + 44, &(blocks as u32 - 1).to_le_bytes());
        b.put(sb + 80, &INCOMPAT_ZERO_PADDING.to_le_bytes());
        b.0
    }

    pub(crate) fn image() -> Vec<u8> {
        let mut b = Builder(vec![0u8; 12 * BLOCK]);
        let sb = SUPER_OFFSET as usize;
        b.put(sb, &MAGIC.to_le_bytes());
        b.put(sb + 12, &[12]);
        b.put(sb + 14, &0u16.to_le_bytes());
        b.put(sb + 36, &12u32.to_le_bytes());
        b.put(sb + 40, &1u32.to_le_bytes());
        b.put(sb + 44, &4u32.to_le_bytes());
        b.put(sb + 80, &INCOMPAT_ZERO_PADDING.to_le_bytes());
        // The shared label.
        b.put(4 * BLOCK, &[7, 6]);
        b.put(4 * BLOCK + 2, &(LABEL.len() as u16).to_le_bytes());
        b.put(4 * BLOCK + 4, b"selinux");
        b.put(4 * BLOCK + 11, LABEL);

        let root = dir(&[(".", 0), ("..", 0), ("big", 24), ("link", 16), ("su", 8)]);
        b.inode(0, LAYOUT_INLINE, S_IFDIR | 0o755, 0, 0, root.len() as u32, 0, &xattrs(None));
        b.put(BLOCK + 32 + 16, &root);
        let own = xattrs(Some(("capability", &[1, 2, 3, 4, 5])));
        b.inode(8, LAYOUT_INLINE, S_IFREG | 0o750, 0, 2000, 5, 0, &own);
        b.put(BLOCK + 8 * 32 + 32 + own.len(), b"hello");
        b.inode(16, LAYOUT_INLINE, S_IFLNK | 0o777, 0, 0, 7, 0, &xattrs(None));
        b.put(BLOCK + 16 * 32 + 32 + 16, b"/system");
        // 12000 bytes of 'a' in one LZ4 block, then 100 stored bytes; full indexes.
        b.inode(24, LAYOUT_LZ4_FULL, S_IFREG | 0o644, 0, 0, 12_100, 0, &xattrs(None));
        let index = (24 * 32 + BLOCK + 32 + 16_usize).next_multiple_of(8) + 16;
        for (i, (kind, off, block)) in [(1u16, 0u16, 5u32), (2, 0, 0), (0, 12_000 - 8192, 6)].iter().enumerate() {
            b.put(index + i * 8, &kind.to_le_bytes());
            b.put(index + i * 8 + 2, &off.to_le_bytes());
            b.put(index + i * 8 + 4, &block.to_le_bytes());
        }
        // Token 1f: one literal, then a match of 4 + 15 + the length bytes, at offset 1.
        let mut lz4 = vec![0x1f, b'a', 1, 0];
        lz4.extend(std::iter::repeat_n(255u8, 47));
        lz4.push(0);
        b.put(6 * BLOCK - lz4.len(), &lz4);
        b.put(6 * BLOCK, &[b'z'; 100]);
        b.0
    }

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("oneios-erofs-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn reads_owners_labels_capabilities_and_compressed_data() {
        let dir = temp("read");
        fs::write(dir.join("img"), image()).unwrap();
        let src = sparse::open(&dir.join("img")).unwrap();
        let fs_ = Erofs::open(src.as_ref()).unwrap();
        let entries = fs_.list(&|_| false).unwrap();
        let get = |p: &str| entries.iter().find(|e| e.path == p).unwrap();
        assert_eq!(entries.len(), 4);
        assert_eq!((get("su").mode, get("su").uid, get("su").gid), (S_IFREG | 0o750, 0, 2000));
        assert_eq!(get("").xattrs, vec![("security.selinux".to_owned(), LABEL.to_vec())]);
        assert_eq!(get("su").xattrs[1], ("security.capability".to_owned(), vec![1, 2, 3, 4, 5]));

        let out = dir.join("out");
        fs::create_dir(&out).unwrap();
        fs_.extract(&entries, &out).unwrap();
        assert_eq!(fs::read(out.join("su")).unwrap(), b"hello");
        assert_eq!(fs::read_link(out.join("link")).unwrap(), PathBuf::from("/system"));
        let big = fs::read(out.join("big")).unwrap();
        assert_eq!(big.len(), 12_100);
        assert!(big[..12_000].iter().all(|c| *c == b'a') && big[12_000..].iter().all(|c| *c == b'z'));

        assert!(fs_.list(&|p| p == "su").unwrap().iter().all(|e| e.path != "su"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn refuses_unknown_features_and_short_images() {
        let dir = temp("refuse");
        let mut bytes = image();
        bytes[SUPER_OFFSET as usize + 80] = 3;
        fs::write(dir.join("img"), &bytes).unwrap();
        let src = sparse::open(&dir.join("img")).unwrap();
        assert!(format!("{:#}", Erofs::open(src.as_ref()).err().unwrap()).contains("features 0x3"));
        fs::write(dir.join("short"), &image()[..8 * BLOCK]).unwrap();
        let src = sparse::open(&dir.join("short")).unwrap();
        assert!(format!("{:#}", Erofs::open(src.as_ref()).err().unwrap()).contains("cut off"));
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Against a real partition: `ONEIOS_EROFS_IMAGE` names the image and `ONEIOS_EROFS_LIST` what the phone says of it
    /// (`find /odm -xdev -printf '%P\t%m\t%U\t%G\t%Z\n'`; toybox follows symlinks in
    /// the label column, so take those from `ls -Z`). `ONEIOS_EROFS_OUT` keeps the extracted files.
    #[test]
    fn matches_a_real_partition_when_one_is_given() {
        let (Some(image), Some(list)) = (std::env::var_os("ONEIOS_EROFS_IMAGE"), std::env::var_os("ONEIOS_EROFS_LIST"))
        else {
            return;
        };
        let src = sparse::open(Path::new(&image)).unwrap();
        let fs_ = Erofs::open(src.as_ref()).unwrap();
        let entries = fs_.list(&|_| false).unwrap();
        let mut ours: Vec<String> = entries
            .iter()
            .map(|e| {
                let label = e.xattrs.iter().find(|x| x.0 == "security.selinux").map_or(&b"?"[..], |x| &x.1);
                let label = String::from_utf8_lossy(label).trim_end_matches('\0').to_owned();
                format!("{}\t{:o}\t{}\t{}\t{label}", e.path, e.mode & 0o7777, e.uid, e.gid)
            })
            .collect();
        let mut theirs: Vec<String> = fs::read_to_string(list).unwrap().lines().map(str::to_owned).collect();
        ours.sort();
        theirs.sort();
        let wrong: Vec<_> = ours.iter().zip(&theirs).filter(|(a, b)| a != b).take(3).collect();
        assert!(wrong.is_empty() && ours.len() == theirs.len(), "{} against {}: {wrong:?}", ours.len(), theirs.len());
        let out = std::env::var_os("ONEIOS_EROFS_OUT").map_or_else(|| temp("real"), PathBuf::from);
        fs::create_dir_all(&out).unwrap();
        fs_.extract(&entries, &out).unwrap();
    }
}
