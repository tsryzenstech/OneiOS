//! `oneios-tool build gsi`: pure-Rust Project Treble GSI builder (iOS 27.3 `24C69` + iKernel).
//!
//! Replaces the shell-based `scripts/treble/build-gsi.sh` builder with a single Rust build
//! interface supporting:
//! - `oneios-tool build gsi transform <ROOTFS_DIR>`
//! - `oneios-tool build gsi image --base <BASE.img> --out <OUT.img>`
//! - `oneios-tool build gsi image --device s24u --base <system.img|super.img> --adb-key <KEY.pub> --out <OUT.img>`
//! - `oneios-tool build gsi super --base <super.img> --image <system.img> --out <OUT.img>`
//! - `oneios-tool build gsi vbmeta --base <vbmeta.img> --out <OUT.img>`
//! - `oneios-tool build gsi assets --out <DIR>`

use clap::{Parser, Subcommand, ValueEnum};
use oneios_common::job;
use oneios_gsi::assets::{render_s24u_init, render_s24u_rc, render_treble_init, render_treble_rc, resolve_seclabel};
use oneios_gsi::s24u::{self, S24uOptions};
use oneios_gsi::{
    build_gsi_image, transform_rootfs, GsiEngine, ImageBuildOptions, SeclabelMode, TransformOptions, DEFAULT_IOS_BUILD,
};
use oneios_gsi::{superimg, vbmeta};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(name = "oneios-tool build gsi", about = "Build or transform an iOS 27.3 iKernel Project Treble GSI")]
pub struct Args {
    #[command(subcommand)]
    pub command: Command,
}

/// A phone whose image is built from its own system instead of a generic Treble base.
#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum Device {
    /// Galaxy S24 Ultra (SM-S928) with One UI 9: docs/port-handoff/s24u-standalone-rom.md
    S24u,
}

#[derive(Subcommand)]
pub enum Command {
    /// Transform an extracted Android system rootfs directory into an OneiOS iKernel Treble GSI
    Transform {
        /// Extracted Android system rootfs directory (System-As-Root or direct /system)
        rootfs: PathBuf,
        /// Target runtime engine (default: ikernel; Gunyah virtualization is excluded)
        #[arg(long, value_enum, default_value = "ikernel")]
        engine: GsiEngine,
        /// Target iOS build tag (default: 24C69 = iOS 27.3)
        #[arg(long, default_value = DEFAULT_IOS_BUILD)]
        ios_build: String,
        /// SELinux label mode for the oneios_treble init service
        #[arg(long, value_enum, default_value = "auto")]
        seclabel: SeclabelMode,
    },
    /// Build a standalone flashable sparse (or --raw) OneiOS iKernel GSI image from a base Treble GSI
    Image {
        /// Base TrebleDroid/AOSP/LineageOS GSI image (sparse or raw ext4, or EROFS). With --device: the phone's own
        /// system.img or super.img
        #[arg(long, value_name = "IMG")]
        base: PathBuf,
        /// Output OneiOS GSI image path
        #[arg(long, value_name = "IMG")]
        out: PathBuf,
        /// Skip Android sparse conversion (img2simg) and output raw ext4
        #[arg(long)]
        raw: bool,
        /// Explicit ext4 partition size in MiB (default: auto-sized with headroom)
        #[arg(long)]
        size_mib: Option<u64>,
        /// Optional Apple-free runtime stage directory to pre-bundle into /system/etc/oneios/runtime (refuses Apple files)
        #[arg(long, value_name = "DIR")]
        stage_runtime: Option<PathBuf>,
        /// Target runtime engine (default: ikernel; Gunyah virtualization is excluded)
        #[arg(long, value_enum, default_value = "ikernel")]
        engine: GsiEngine,
        /// Target iOS build tag (default: 24C69 = iOS 27.3)
        #[arg(long, default_value = DEFAULT_IOS_BUILD)]
        ios_build: String,
        /// SELinux label mode for the oneios_treble init service
        #[arg(long, value_enum, default_value = "auto")]
        seclabel: SeclabelMode,
        /// Build for one phone from its own system image. The result holds the manufacturer's files: never share it
        #[arg(long, value_enum)]
        device: Option<Device>,
        /// adb public key the image accepts (with --device; may be repeated)
        #[arg(long, value_name = "FILE", requires = "device")]
        adb_key: Vec<PathBuf>,
    },
    /// Put a system image into a copy of a stock super image, for phones flashed in download mode only
    Super {
        /// The phone's stock super.img (sparse or raw)
        #[arg(long, value_name = "IMG")]
        base: PathBuf,
        /// The image that replaces the partition
        #[arg(long, value_name = "IMG")]
        image: PathBuf,
        /// The logical partition to replace
        #[arg(long, default_value = "system")]
        partition: String,
        /// Output super image (Android sparse)
        #[arg(long, value_name = "IMG")]
        out: PathBuf,
    },
    /// Write a stock vbmeta image with verification off, which a changed system needs (download mode only: with
    /// fastbootd use `phone gsi flash --vbmeta IMG --disable-verity`)
    Vbmeta {
        /// The phone's stock vbmeta.img
        #[arg(long, value_name = "IMG")]
        base: PathBuf,
        /// Output vbmeta image
        #[arg(long, value_name = "IMG")]
        out: PathBuf,
    },
    /// Emit rendered oneios-treble.rc and oneios-treble-init scripts into a directory
    Assets {
        /// Output directory
        #[arg(long, value_name = "DIR")]
        out: PathBuf,
        /// Target runtime engine (default: ikernel)
        #[arg(long, value_enum, default_value = "ikernel")]
        engine: GsiEngine,
        /// Target iOS build tag (default: 24C69 = iOS 27.3)
        #[arg(long, default_value = DEFAULT_IOS_BUILD)]
        ios_build: String,
        /// SELinux label mode
        #[arg(long, value_enum, default_value = "auto")]
        seclabel: SeclabelMode,
        /// Emit the scripts of one phone's own image instead
        #[arg(long, value_enum)]
        device: Option<Device>,
    },
}

pub fn run(_root: &Path, argv: &[String]) -> i32 {
    let args = match Args::try_parse_from(std::iter::once("build gsi").chain(argv.iter().map(String::as_str))) {
        Ok(a) => a,
        Err(e) => {
            let _ = e.print();
            return if e.use_stderr() { 2 } else { 0 };
        }
    };
    match execute(args.command) {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("build gsi: {err}");
            1
        }
    }
}

fn execute(cmd: Command) -> Result<(), String> {
    match cmd {
        Command::Transform { rootfs, engine, ios_build, seclabel } => {
            job::step("transform Treble GSI rootfs");
            let report = transform_rootfs(&rootfs, &TransformOptions { engine, ios_build, seclabel })
                .map_err(|e| format!("{e:#}"))?;
            println!(
                "build gsi: transformed {} (engine={}, ios_build={}, seclabel={}, removed_dirs={}, removed_rcs={}, removed_apex={}, kept_apex={})",
                report.sys_dir.display(),
                report.engine,
                report.ios_build,
                report.seclabel.as_deref().unwrap_or("none"),
                report.removed_dirs,
                report.removed_rcs,
                report.removed_apex,
                report.kept_apex
            );
            Ok(())
        }
        Command::Image { base, out, raw, size_mib, stage_runtime, engine, ios_build, seclabel, device, adb_key } => {
            job::step(&format!("build iKernel {} Treble GSI from {}", ios_build, base.display()));
            let report = match device {
                Some(Device::S24u) => {
                    if engine != GsiEngine::Ikernel || seclabel != SeclabelMode::Auto {
                        return Err("--device s24u always uses the ikernel engine and its own SELinux domain".into());
                    }
                    s24u::build_image(&S24uOptions {
                        base_image: base,
                        out_image: out,
                        raw_only: raw,
                        size_mib,
                        stage_runtime,
                        adb_keys: adb_key,
                        ios_build,
                    })
                }
                None => build_gsi_image(&ImageBuildOptions {
                    base_image: base,
                    out_image: out,
                    raw_only: raw,
                    size_mib,
                    stage_runtime,
                    transform: TransformOptions { engine, ios_build, seclabel },
                }),
            }
            .map_err(|e| format!("{e:#}"))?;
            println!(
                "build gsi: wrote {} ({} bytes, sparse={}, engine={}, ios_build={}, sha256={})",
                report.out_image.display(),
                report.size_bytes,
                report.sparse,
                report.transform.engine,
                report.transform.ios_build,
                report.sha256
            );
            if !report.redistributable {
                println!(
                    "build gsi: this image holds the manufacturer's files ({}): for this phone only, never share it",
                    report.base_build.as_deref().unwrap_or("unknown build")
                );
            }
            Ok(())
        }
        Command::Super { base, image, partition, out } => {
            job::step(&format!("replace {partition} in {}", base.display()));
            let layout = superimg::replace_partition(&base, &partition, &image, &out).map_err(|e| format!("{e:#}"))?;
            println!(
                "build gsi: wrote {} ({} partitions, only {partition} replaced; manufacturer's files: never share it)",
                out.display(),
                layout.partitions.len()
            );
            Ok(())
        }
        Command::Vbmeta { base, out } => {
            vbmeta::disable_verification(&base, &out).map_err(|e| format!("{e:#}"))?;
            println!("build gsi: wrote {} (hash trees and verification off)", out.display());
            Ok(())
        }
        Command::Assets { out, engine, ios_build, seclabel, device } => {
            job::step("emit Treble GSI init assets");
            fs::create_dir_all(&out).map_err(|e| format!("create {}: {e}", out.display()))?;
            let (rc, init) = match device {
                Some(Device::S24u) => (render_s24u_rc(), render_s24u_init()),
                None => (
                    render_treble_rc(engine, &ios_build, resolve_seclabel(seclabel, None))
                        .map_err(|e| format!("{e:#}"))?,
                    render_treble_init(engine),
                ),
            };
            fs::write(out.join("oneios-treble.rc"), rc).map_err(|e| format!("write oneios-treble.rc: {e}"))?;
            fs::write(out.join("oneios-treble-init"), init).map_err(|e| format!("write oneios-treble-init: {e}"))?;
            println!("build gsi: wrote Treble init assets to {}", out.display());
            Ok(())
        }
    }
}
