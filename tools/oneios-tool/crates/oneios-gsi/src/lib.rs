//! OneiOS Project Treble GSI builder, rootfs transformer, and Fastboot/Fastbootd flash planner.
//!
//! Targets iOS 27.3 (`24C69`) with the native `ikernel` runtime over unmodified `/vendor` Treble
//! HALs (full CPU/RAM/GPU resources, zero Gunyah virtualization, FBE-safe init triggers, AIDL/HIDL
//! HWC composer suppression, and zero Apple files in any redistributable GSI artifact).

pub mod assets;
pub mod erofs;
pub mod ext4;
pub mod flash;
pub mod image;
pub mod kit;
pub mod s24u;
pub mod sparse;
pub mod superimg;
pub mod transform;
pub mod vbmeta;

pub use assets::{GsiEngine, SeclabelMode, DEFAULT_IOS_BUILD};
pub use flash::{
    execute_flash_plan, fastboot_devices, fastboot_set_active, parse_fastboot_devices, parse_fastboot_getvar,
    plan_flash, probe_fastboot, FastbootDevice, FastbootVars, FlashOptions, FlashPlan, FlashStep, TargetSlot,
};
pub use image::{build_gsi_image, detect_image_format, ImageBuildOptions, ImageBuildReport, ImageFormat};
pub use transform::{transform_rootfs, TransformOptions, TransformReport};
