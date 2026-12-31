//! Random-access reads of raw and Android sparse images, and a streaming sparse writer.
//!
//! The S24 Ultra's stock `super.img` is a sparse file of a 14 GB partition. Reading and writing it directly means a
//! build needs neither `simg2img`/`img2simg` nor 14 GB of scratch space for the unsparsed copy.

use anyhow::{bail, ensure, Context, Result};
use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::Path;

pub const BLOCK: usize = 4096;
const MAGIC: u32 = 0xed26_ff3a;
const FILE_HEADER: usize = 28;
const CHUNK_HEADER: usize = 12;
const RAW: u16 = 0xcac1;
const FILL: u16 = 0xcac2;
const DONT_CARE: u16 = 0xcac3;
const CRC32: u16 = 0xcac4;
/// The writer splits raw runs here, so no chunk comes near the format's 32-bit size field.
const MAX_RAW: usize = 16 << 20;

fn u16_at(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

fn u32_at(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

/// An image that can be read at any offset, from several threads.
pub trait BlockSource: Send + Sync {
    fn len(&self) -> u64;
    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<()>;
    /// Whether the whole range holds nothing anybody wrote (a sparse image's "don't care").
    fn is_unwritten(&self, _off: u64, _len: u64) -> bool {
        false
    }
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

struct RawImage {
    file: File,
    len: u64,
}

fn read_file_at(file: &File, off: u64, buf: &mut [u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        file.read_exact_at(buf, off)
    }
    #[cfg(not(unix))]
    {
        use std::io::Read;
        let mut file = file.try_clone()?;
        file.seek(SeekFrom::Start(off))?;
        file.read_exact(buf)
    }
}

impl BlockSource for RawImage {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<()> {
        ensure!(off + buf.len() as u64 <= self.len, "read past the end of the image ({off} + {})", buf.len());
        read_file_at(&self.file, off, buf).with_context(|| format!("read {} bytes at {off}", buf.len()))
    }
}

#[derive(Clone, Copy)]
enum Body {
    Raw(u64),
    Fill([u8; 4]),
    DontCare,
}

struct Chunk {
    start: u64,
    end: u64,
    body: Body,
}

struct SparseImage {
    file: File,
    len: u64,
    chunks: Vec<Chunk>,
}

impl SparseImage {
    fn new(file: File) -> Result<Self> {
        let file_len = file.metadata()?.len();
        let mut head = [0u8; FILE_HEADER];
        read_file_at(&file, 0, &mut head)?;
        ensure!(u16_at(&head, 4) == 1, "sparse image major version {} is not supported", u16_at(&head, 4));
        let (file_hdr, chunk_hdr) = (u16_at(&head, 8) as u64, u16_at(&head, 10) as u64);
        ensure!(
            file_hdr >= FILE_HEADER as u64 && chunk_hdr >= CHUNK_HEADER as u64,
            "sparse image headers are too short"
        );
        let block = u32_at(&head, 12) as u64;
        ensure!(block != 0 && block.is_multiple_of(4), "sparse image block size {block} is invalid");
        let len = u32_at(&head, 16) as u64 * block;
        let mut chunks = Vec::new();
        let (mut at, mut pos) = (file_hdr, 0u64);
        for i in 0..u32_at(&head, 20) {
            let mut h = [0u8; CHUNK_HEADER];
            read_file_at(&file, at, &mut h).with_context(|| format!("sparse chunk {i}"))?;
            let size = u32_at(&h, 4) as u64 * block;
            let total = u32_at(&h, 8) as u64;
            let data = at + chunk_hdr;
            let body = match u16_at(&h, 0) {
                RAW => {
                    ensure!(total == chunk_hdr + size, "sparse chunk {i}: raw size does not match");
                    ensure!(data + size <= file_len, "sparse chunk {i} is cut off (incomplete file?)");
                    Some(Body::Raw(data))
                }
                FILL => {
                    let mut v = [0u8; 4];
                    read_file_at(&file, data, &mut v)?;
                    Some(Body::Fill(v))
                }
                DONT_CARE => Some(Body::DontCare),
                CRC32 => None,
                other => bail!("sparse chunk {i} has the unknown type {other:#x}"),
            };
            if let Some(body) = body {
                chunks.push(Chunk { start: pos, end: pos + size, body });
                pos += size;
            }
            ensure!(total >= chunk_hdr, "sparse chunk {i} has an invalid size");
            at += total;
        }
        ensure!(pos == len, "sparse image describes {pos} bytes, its header says {len}");
        Ok(Self { file, len, chunks })
    }

    fn first(&self, off: u64) -> usize {
        self.chunks.partition_point(|c| c.end <= off)
    }
}

impl BlockSource for SparseImage {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_at(&self, off: u64, buf: &mut [u8]) -> Result<()> {
        ensure!(off + buf.len() as u64 <= self.len, "read past the end of the image ({off} + {})", buf.len());
        let mut done = 0usize;
        let mut i = self.first(off);
        while done < buf.len() {
            let c = &self.chunks[i];
            let at = off + done as u64;
            let n = ((c.end - at) as usize).min(buf.len() - done);
            let out = &mut buf[done..done + n];
            match c.body {
                Body::Raw(data) => read_file_at(&self.file, data + (at - c.start), out)?,
                Body::Fill(v) => {
                    out.iter_mut().enumerate().for_each(|(k, b)| *b = v[(at as usize - c.start as usize + k) % 4])
                }
                Body::DontCare => out.fill(0),
            }
            done += n;
            i += 1;
        }
        Ok(())
    }

    fn is_unwritten(&self, off: u64, len: u64) -> bool {
        self.chunks[self.first(off)..]
            .iter()
            .take_while(|c| c.start < off + len)
            .all(|c| matches!(c.body, Body::DontCare))
    }
}

/// Open a raw or an Android sparse image.
pub fn open(path: &Path) -> Result<Box<dyn BlockSource>> {
    let file = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let len = file.metadata()?.len();
    let mut magic = [0u8; 4];
    if len >= FILE_HEADER as u64 {
        read_file_at(&file, 0, &mut magic)?;
    }
    if u32::from_le_bytes(magic) == MAGIC {
        return Ok(Box::new(SparseImage::new(file).with_context(|| format!("read {}", path.display()))?));
    }
    Ok(Box::new(RawImage { file, len }))
}

/// Writes an Android sparse image block by block, in order.
pub struct SparseWriter {
    out: BufWriter<File>,
    raw: Vec<u8>,
    run: Option<(Body, u32)>,
    blocks: u32,
    chunks: u32,
}

impl SparseWriter {
    pub fn create(path: &Path) -> Result<Self> {
        let mut out = BufWriter::with_capacity(
            1 << 20,
            File::create(path).with_context(|| format!("create {}", path.display()))?,
        );
        out.write_all(&[0u8; FILE_HEADER])?;
        Ok(Self { out, raw: Vec::new(), run: None, blocks: 0, chunks: 0 })
    }

    fn chunk(&mut self, kind: u16, blocks: u32, body: &[u8]) -> Result<()> {
        self.out.write_all(&kind.to_le_bytes())?;
        self.out.write_all(&[0, 0])?;
        self.out.write_all(&blocks.to_le_bytes())?;
        self.out.write_all(&((CHUNK_HEADER + body.len()) as u32).to_le_bytes())?;
        self.out.write_all(body)?;
        self.chunks += 1;
        Ok(())
    }

    fn flush_raw(&mut self) -> Result<()> {
        if !self.raw.is_empty() {
            let raw = std::mem::take(&mut self.raw);
            self.chunk(RAW, (raw.len() / BLOCK) as u32, &raw)?;
        }
        Ok(())
    }

    fn flush_run(&mut self) -> Result<()> {
        match self.run.take() {
            Some((Body::Fill(v), n)) => self.chunk(FILL, n, &v),
            Some((_, n)) => self.chunk(DONT_CARE, n, &[]),
            None => Ok(()),
        }
    }

    fn repeat(&mut self, body: Body, n: u32) -> Result<()> {
        self.flush_raw()?;
        let same = match (&self.run, body) {
            (Some((Body::Fill(a), _)), Body::Fill(b)) => *a == b,
            (Some((Body::DontCare, _)), Body::DontCare) => true,
            _ => false,
        };
        if !same {
            self.flush_run()?;
            self.run = Some((body, 0));
        }
        if let Some((_, count)) = &mut self.run {
            *count += n;
        }
        self.blocks += n;
        Ok(())
    }

    /// `n` blocks whose content does not matter: the flasher leaves them alone.
    pub fn dont_care(&mut self, n: u32) -> Result<()> {
        if n == 0 {
            return Ok(());
        }
        self.repeat(Body::DontCare, n)
    }

    /// Whole blocks of data; blocks of one repeated word become fill chunks.
    pub fn data(&mut self, bytes: &[u8]) -> Result<()> {
        ensure!(bytes.len().is_multiple_of(BLOCK), "sparse data must be whole blocks");
        for block in bytes.chunks_exact(BLOCK) {
            let word = [block[0], block[1], block[2], block[3]];
            if block.chunks_exact(4).all(|w| w == word) {
                self.repeat(Body::Fill(word), 1)?;
                continue;
            }
            self.flush_run()?;
            self.raw.extend_from_slice(block);
            self.blocks += 1;
            if self.raw.len() >= MAX_RAW {
                self.flush_raw()?;
            }
        }
        Ok(())
    }

    pub fn finish(mut self) -> Result<()> {
        self.flush_raw()?;
        self.flush_run()?;
        let mut head = Vec::with_capacity(FILE_HEADER);
        head.extend_from_slice(&MAGIC.to_le_bytes());
        head.extend_from_slice(&1u16.to_le_bytes());
        head.extend_from_slice(&0u16.to_le_bytes());
        head.extend_from_slice(&(FILE_HEADER as u16).to_le_bytes());
        head.extend_from_slice(&(CHUNK_HEADER as u16).to_le_bytes());
        head.extend_from_slice(&(BLOCK as u32).to_le_bytes());
        head.extend_from_slice(&self.blocks.to_le_bytes());
        head.extend_from_slice(&self.chunks.to_le_bytes());
        head.extend_from_slice(&0u32.to_le_bytes());
        self.out.seek(SeekFrom::Start(0))?;
        self.out.write_all(&head)?;
        self.out.flush()?;
        Ok(())
    }
}

/// Copy `src` into a sparse image: unwritten ranges stay "don't care".
pub fn write_sparse(src: &dyn BlockSource, path: &Path) -> Result<()> {
    ensure!(src.len().is_multiple_of(BLOCK as u64), "image length {} is not a multiple of {BLOCK}", src.len());
    let mut w = SparseWriter::create(path)?;
    copy_range(src, 0, src.len(), &mut w)?;
    w.finish()
}

/// Append `len` bytes of `src` at `off` to the writer.
pub fn copy_range(src: &dyn BlockSource, off: u64, len: u64, w: &mut SparseWriter) -> Result<()> {
    let mut buf = vec![0u8; 1 << 20];
    let (mut at, end) = (off, off + len);
    while at < end {
        let n = ((end - at) as usize).min(buf.len());
        if src.is_unwritten(at, n as u64) {
            w.dont_care((n / BLOCK) as u32)?;
        } else {
            src.read_at(at, &mut buf[..n])?;
            w.data(&buf[..n])?;
        }
        at += n as u64;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_round_trip_keeps_data_fills_and_holes() {
        let path = std::env::temp_dir().join(format!("oneios-sparse-{}", std::process::id()));
        let noisy: Vec<u8> = (0..3 * BLOCK).map(|i| (i * 7 + i / 251) as u8).collect();
        let mut w = SparseWriter::create(&path).unwrap();
        w.data(&noisy).unwrap();
        w.data(&vec![0u8; 5 * BLOCK]).unwrap();
        w.dont_care(1000).unwrap();
        w.dont_care(24).unwrap();
        w.data(&noisy[..BLOCK]).unwrap();
        w.finish().unwrap();
        assert!(std::fs::metadata(&path).unwrap().len() < 5 * BLOCK as u64);

        let img = open(&path).unwrap();
        assert_eq!(img.len(), (3 + 5 + 1024 + 1) * BLOCK as u64);
        let mut whole = vec![1u8; img.len() as usize];
        img.read_at(0, &mut whole).unwrap();
        assert_eq!(&whole[..3 * BLOCK], &noisy[..]);
        assert!(whole[3 * BLOCK..1032 * BLOCK].iter().all(|b| *b == 0));
        assert_eq!(&whole[1032 * BLOCK..], &noisy[..BLOCK]);
        // A read across a chunk border at an odd offset.
        let mut part = [0u8; 100];
        img.read_at(1032 * BLOCK as u64 - 50, &mut part).unwrap();
        assert_eq!(&part[50..], &noisy[..50]);
        assert!(img.is_unwritten(8 * BLOCK as u64, 1024 * BLOCK as u64));
        assert!(!img.is_unwritten(7 * BLOCK as u64, 2 * BLOCK as u64));
        assert!(img.read_at(img.len() - 1, &mut part).is_err());
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn refuses_a_sparse_image_that_was_cut_off() {
        let path = std::env::temp_dir().join(format!("oneios-sparse-cut-{}", std::process::id()));
        let noisy: Vec<u8> = (0..4 * BLOCK).map(|i| (i * 7 + i / 251) as u8).collect();
        let mut w = SparseWriter::create(&path).unwrap();
        w.data(&noisy).unwrap();
        w.finish().unwrap();
        let full = std::fs::read(&path).unwrap();
        std::fs::write(&path, &full[..full.len() - BLOCK]).unwrap();
        assert!(format!("{:#}", open(&path).err().unwrap()).contains("cut off"));
        std::fs::remove_file(&path).unwrap();
    }
}
