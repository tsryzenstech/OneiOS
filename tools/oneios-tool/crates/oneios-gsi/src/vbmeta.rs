//! The top-level `vbmeta` for a changed `system`.
//!
//! The S24 Ultra's fstab mounts `/system` with `avb=vbmeta_system`. Unless the top-level vbmeta says otherwise, init
//! puts the stock hash tree over the partition, and an image that no longer matches it cannot be mounted. With
//! fastbootd `phone gsi flash --vbmeta IMG --disable-verity` sets the two flags; this writes the same file for download
//! mode. It does not make a phone accept the file: that is the bootloader's decision.

use anyhow::{ensure, Context, Result};
use std::fs;
use std::path::Path;

const MAGIC: &[u8] = b"AVB0";
const HEADER: usize = 256;
/// The low byte of the header's big-endian `flags`.
const FLAGS_LOW: usize = 123;
/// AVB_VBMETA_IMAGE_FLAGS_HASHTREE_DISABLED and _VERIFICATION_DISABLED, as fastboot sets them.
const DISABLED: u8 = 1 | 2;

/// Copy the stock vbmeta image `base` to `out` with verification off. Nothing else changes.
pub fn disable_verification(base: &Path, out: &Path) -> Result<()> {
    let mut image = fs::read(base).with_context(|| format!("read {}", base.display()))?;
    ensure!(
        image.len() >= HEADER && image.starts_with(MAGIC),
        "{} is not a vbmeta image (unpack .lz4 first)",
        base.display()
    );
    image[FLAGS_LOW] |= DISABLED;
    fs::write(out, image).with_context(|| format!("write {}", out.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sets_the_two_flags_and_nothing_else() {
        let dir = std::env::temp_dir().join(format!("oneios-vbmeta-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (base, out) = (dir.join("vbmeta.img"), dir.join("out.img"));
        let mut stock: Vec<u8> = (0..4096u32).map(|i| (i % 251) as u8).collect();
        stock[..4].copy_from_slice(MAGIC);
        stock[120..124].fill(0);
        fs::write(&base, &stock).unwrap();
        disable_verification(&base, &out).unwrap();
        stock[120..124].copy_from_slice(&3u32.to_be_bytes());
        assert!(fs::read(&out).unwrap() == stock);

        fs::write(&base, b"\x04\x22\x4d\x18 compressed").unwrap();
        assert!(disable_verification(&base, &out).unwrap_err().to_string().contains("not a vbmeta image"));
        fs::remove_dir_all(&dir).unwrap();
    }
}
