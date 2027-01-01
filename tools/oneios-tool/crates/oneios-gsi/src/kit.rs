//! What a runtime folder must hold before it goes into an image or onto a phone that has no other system.
//!
//! On One UI a missing file shows up at the switch, with One UI still there and the OneiOS app to bring the rest. On the
//! standalone image the first sign would be a phone that does not start iOS, or iOS without its camera or headset
//! library. The list is what an iKernel session on the S24 Ultra opens and what `prepare-v54` installs.

use anyhow::{ensure, Result};
use oneios_package::pack;
use std::path::{Path, PathBuf};

/// One entry of the list: any of `paths` is enough.
struct Part {
    paths: &'static [&'static str],
    why: &'static str,
}

const fn part(paths: &'static [&'static str], why: &'static str) -> Part {
    Part { paths, why }
}

/// iOS does not start, or shows nothing, without these.
const NEEDED: &[Part] = &[
    part(&["bin/xnuhost"], "the host process"),
    part(&["bin/ikernel"], "the engine"),
    part(&["bin/ikernel-gpuhost"], "the GPU process"),
    part(&["bin/reims-vgpu-compile"], "the shader compiler of the GPU process"),
    part(&["lib/libreims_vgpu.so", "lib/ikernel-gpu/libreims_vgpu.so"], "the Metal translation of the GPU process"),
    part(&["lib/libvulkan_freedreno.so", "lib/ikernel-gpu/libvulkan_freedreno.so"], "the Vulkan driver"),
    part(&["bin/libidroid_vulkan.so", "lib/libidroid_vulkan.so"], "the loader of the Vulkan driver"),
    part(&["bin/libhook_impl.so", "lib/libhook_impl.so"], "the loader of the Vulkan driver"),
    part(&["bin/libmain_hook.so", "lib/libmain_hook.so"], "the loader of the Vulkan driver"),
    part(&["bin/libfile_redirect_hook.so", "lib/libfile_redirect_hook.so"], "the loader of the Vulkan driver"),
    part(&["bin/libgsl_alloc_hook.so", "lib/libgsl_alloc_hook.so"], "the loader of the Vulkan driver"),
    part(&["lib/guest/reims-graphics.bundle/reims-graphics"], "iOS's Metal driver"),
    part(&["lib/guest/reims-graphics.bundle/Info.plist"], "iOS's Metal driver"),
    part(
        &[
            "lib/guest/24C69/NativeAdrenoMetal.bundle/NativeAdrenoMetal",
            "lib/guest/NativeAdrenoMetal.bundle/NativeAdrenoMetal",
        ],
        "iOS's second Metal driver, which `prepare-v54` requires",
    ),
    part(
        &["lib/guest/24C69/NativeAdrenoMetal.build.json", "lib/guest/NativeAdrenoMetal.build.json"],
        "the record of iOS's second Metal driver",
    ),
];

/// iOS starts without these and lacks a part of what the phone does in a One UI session.
const WANTED: &[Part] = &[
    part(&["bin/oneios-tool"], "the App Store services, which it sets up at every start"),
    part(&["bin/oneios-audio"], "sound and microphone"),
    part(&["bin/oneios-camera"], "the camera"),
    part(&["bin/camctl"], "the camera's own lens list (--camera-lenses hal)"),
    part(&["bin/oneios-encoder"], "video recording"),
    part(&["kernel/24C69/gpuaddon", "kernel/gpuaddon"], "Apple ID and App Store libraries"),
];

/// Optional libraries of the guest kit (`build ikernel guest`), by the constant `prepare-v54` installs them under.
const GUEST_WANTED: &[(&str, &str)] = &[
    (pack::IKERNEL_ISLAND, "the Dynamic Island's place, the Home Screen grid and the volume display"),
    (pack::IKERNEL_INSTALLER, "installing apps"),
    (pack::IKERNEL_STATUS_BAR, "the status bar"),
    (pack::IKERNEL_VPN_AUTH, "VPN sign-in"),
    (pack::IKERNEL_PASSCODE, "the screen passcode"),
    (pack::IKERNEL_FACE_ID, "Face ID"),
    (pack::IKERNEL_FACE_UNLOCK, "Face ID"),
    (pack::IKERNEL_HEADSET, "the headset library"),
    (pack::IKERNEL_MISD, "Personal Hotspot"),
];

/// A file the folder lacks and what it is for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Missing {
    pub path: String,
    pub why: &'static str,
}

/// What `runtime` lacks: what iOS cannot start without, then what it only misses.
pub fn missing(runtime: &Path) -> (Vec<Missing>, Vec<Missing>) {
    // An empty file is a build that failed.
    let has = |p: &Path| p.metadata().is_ok_and(|m| m.is_file() && m.len() > 0);
    let lacking = |parts: &[Part]| -> Vec<Missing> {
        let gone = parts.iter().filter(|part| !part.paths.iter().any(|p| has(&runtime.join(p))));
        gone.map(|part| Missing { path: part.paths[0].to_owned(), why: part.why }).collect()
    };
    let guest = |rel: &str| PathBuf::from(pack::IKERNEL_GUEST).join(rel);
    let absent = |rel: &str, why| {
        let path = guest(rel);
        (!has(&runtime.join(&path))).then(|| Missing { path: path.display().to_string(), why })
    };
    let mut needed = lacking(NEEDED);
    needed.extend(pack::ikernel_guest_files().filter_map(|(rel, _)| absent(rel, "the guest kit")));
    let mut wanted = lacking(WANTED);
    wanted.extend(GUEST_WANTED.iter().filter_map(|(rel, why)| absent(rel, why)));
    (needed, wanted)
}

fn lines(missing: &[Missing]) -> String {
    missing.iter().map(|m| format!("\n  {} ({})", m.path, m.why)).collect()
}

/// Refuse a runtime iOS cannot start from. Returns the text about the parts iOS would only miss, if any.
pub fn check(runtime: &Path) -> Result<Option<String>> {
    let (needed, wanted) = missing(runtime);
    ensure!(needed.is_empty(), "{} cannot start iOS, it lacks:{}", runtime.display(), lines(&needed));
    Ok((!wanted.is_empty()).then(|| format!("{} lacks parts iOS starts without:{}", runtime.display(), lines(&wanted))))
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::fs;

    /// Stand-ins for everything on the first list.
    pub fn stand_in(runtime: &Path, content: &str) {
        let guest = pack::ikernel_guest_files().map(|(rel, _)| format!("{}/{rel}", pack::IKERNEL_GUEST));
        for path in NEEDED.iter().map(|p| p.paths[0].to_owned()).chain(guest) {
            let to = runtime.join(path);
            fs::create_dir_all(to.parent().unwrap()).unwrap();
            fs::write(to, content).unwrap();
        }
    }

    #[test]
    fn tells_what_stops_ios_from_what_it_only_misses() {
        let dir = std::env::temp_dir().join(format!("oneios-gsi-kit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        stand_in(&dir, "x");
        let said = check(&dir).unwrap().unwrap();
        for part in ["liboneios-headset.dylib", "oneios-misd", "bin/camctl", "kernel/24C69/gpuaddon"] {
            assert!(said.contains(part), "{part}: {said}");
        }
        // The other place of a file counts, an empty file does not.
        fs::create_dir_all(dir.join("kernel")).unwrap();
        fs::write(dir.join("kernel/gpuaddon"), "x").unwrap();
        fs::write(dir.join("bin/camctl"), "").unwrap();
        let said = check(&dir).unwrap().unwrap();
        assert!(!said.contains("gpuaddon") && said.contains("bin/camctl"), "{said}");

        fs::remove_file(dir.join("lib/libvulkan_freedreno.so")).unwrap();
        fs::remove_file(dir.join(pack::IKERNEL_GUEST).join("usr/libexec/idroid-dns")).unwrap();
        let err = check(&dir).unwrap_err().to_string();
        assert!(err.contains("libvulkan_freedreno.so") && err.contains("idroid-dns"), "{err}");
        assert!(!err.contains("camctl"), "{err}");
        fs::remove_dir_all(&dir).unwrap();
    }
}
