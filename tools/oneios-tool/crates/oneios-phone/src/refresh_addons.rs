//! Install the staged release's boot add-on and refresh an existing SAPD kit from local public files.
use crate::adb::{Adb, STAGE};
use anyhow::{ensure, Context, Result};
use std::path::Path;

const FILES: [&str; 12] = [
    "NOTICE",
    "lib/libhakios-mescal.dylib",
    "lib/libhakios-store.dylib",
    "lib/liboneios-activation.dylib",
    "lib/liboneios-appleid.dylib",
    "lib/liboneios-fairplay.dylib",
    "lib/liboneios-location.dylib",
    "oneios-anisetted",
    "oneios-fairplayd",
    "oneios-init",
    "oneios-oslog",
    "sapd-ios",
];

/// The NAC and FairPlay engine files `sapd kit-fetch` adds to a kit. A kit placed before them signs App Store requests
/// but not the iCloud token exchange, which Apple then answers with HTTP 400 (reason 3005).
const ENGINES: [&str; 5] = [
    "sapd-home/fp-engines/AOSKit_x86_64",
    "sapd-home/fp-engines/AOSKit_x86_64.zlib",
    "sapd-home/fp-engines/AppleAccount_26A434",
    "sapd-home/fp-engines/fairplayd_26A434",
    "sapd-home/fp-engines/FairPlayIOKit_26A434",
];

fn checksum(dir: &Path, name: &str) -> Result<String> {
    let path = dir.join(name);
    let meta = path.symlink_metadata().with_context(|| format!("missing {}", path.display()))?;
    ensure!(meta.is_file() && (1..=64 * 1024 * 1024).contains(&meta.len()), "invalid kit file {name}");
    Ok(oneios_common::sha256_hex(&std::fs::read(path)?))
}

/// The files to send with their SHA-256: every public one, then the engine files DIR has.
fn inventory(dir: &Path) -> Result<Vec<(&'static str, String)>> {
    for folder in [dir.to_owned(), dir.join("lib")] {
        ensure!(folder.symlink_metadata()?.is_dir(), "not a kit directory: {}", folder.display());
    }
    let engines = ENGINES.into_iter().filter(|name| dir.join(name).symlink_metadata().is_ok());
    FILES.into_iter().chain(engines).map(|name| Ok((name, checksum(dir, name)?))).collect()
}

const REFRESH: &str = r#"
set -eu
cd -P "$stage"
[ "$(pwd -P)" = "$stage" ] && [ -d sapd-kit ] && [ ! -L sapd-kit ] && [ -d sapd-kit/lib ] && [ ! -L sapd-kit/lib ] || exit 1
umask 077
kit=$(mktemp -d "$stage/sapd-refresh.XXXXXX")
trap 'rm -rf "$kit"' EXIT
assets=sapd-home/Library/Caches/ipatool/sap/apple-assets-v2
[ "$(realpath "sapd-kit/$assets")" = "$stage/sapd-kit/$assets" ] || exit 1
mkdir -p "$kit/lib" "$kit/$assets"
for f in CommerceKit CommerceCore CoreFP CoreFP.icxs; do
    src="sapd-kit/$assets/$f"
    [ -f "$src" ] && [ ! -L "$src" ] || exit 1
    cp "$src" "$kit/$assets/$f"
done
engines=sapd-home/fp-engines
if [ -d "sapd-kit/$engines" ] && [ ! -L "sapd-kit/$engines" ]; then
    [ "$(realpath "sapd-kit/$engines")" = "$stage/sapd-kit/$engines" ] || exit 1
    mkdir -p "$kit/$engines"
    for f in AOSKit_x86_64 AOSKit_x86_64.zlib AppleAccount_26A434 fairplayd_26A434 FairPlayIOKit_26A434; do
        src="sapd-kit/$engines/$f"
        if [ -f "$src" ] && [ ! -L "$src" ]; then
            cp "$src" "$kit/$engines/$f"
        fi
    done
fi
"#;

fn action(tmp: &str, files: &[(&str, String)]) -> String {
    let mut script = format!("stage={STAGE}\n{REFRESH}");
    for (i, (path, hash)) in files.iter().enumerate() {
        let mode = if *path == "NOTICE" || ENGINES.contains(path) { "0644" } else { "0755" };
        script += &format!(
            "[ ! -d sapd-kit/{path} ] || exit 1\nmkdir -p \"$kit/$(dirname {path})\"\ncp {tmp}/{i} \"$kit/{path}\"\nchmod {mode} \"$kit/{path}\"\n\
             echo \"{hash}  $kit/{path}\" | sha256sum -c -\n"
        );
    }
    // Use the same verified image, trust and manifest updates as the OneOS app.
    script += "sh bin/oneios_root.sh addon-merge replace </dev/null\n";
    script += "sh bin/oneios_root.sh sapd-place \"$kit\" </dev/null\n";
    for (path, _) in files {
        script += &format!("mkdir -p \"sapd-kit/$(dirname {path})\"\nmv -f \"$kit/{path}\" sapd-kit/{path}\n");
    }
    script
}

pub(crate) fn refresh(adb: &Adb, dir: &str) -> Result<()> {
    let root = Path::new(dir);
    let files = inventory(root)?;
    if !files.iter().any(|(name, _)| ENGINES[..3].contains(name)) {
        eprintln!(
            "refresh-addons: {dir} has no NAC engine: iCloud sign-in needs one already on the phone, or a kit from \
             `oneios-tool sapd kit-fetch --out DIR`"
        );
    }
    adb.need_root()?;
    adb.refuse_in_session()?;
    crate::phone::image_check(adb)?;
    const PREFIX: &str = "/data/local/tmp/oneios-sapd.";
    let temp = adb.shell(&format!("mktemp -d {PREFIX}XXXXXX"))?;
    let tmp = temp.out.trim();
    ensure!(
        temp.ok()
            && tmp.strip_prefix(PREFIX).is_some_and(|s| s.len() == 6 && s.bytes().all(|b| b.is_ascii_alphanumeric())),
        "cannot create an adb transfer directory"
    );
    let result = (|| -> Result<String> {
        for (i, (path, _)) in files.iter().enumerate() {
            adb.push(&format!("{dir}/{path}"), &format!("{tmp}/{i}"))?;
        }
        adb.root_ok(&action(tmp, &files), "refreshing runtime and SAPD add-ons")
    })();
    let cleanup = adb.shell(&format!("rm -rf {tmp}"));
    print!("{}", result?);
    ensure!(cleanup?.ok(), "remove the transfer files in {tmp}");
    let n = crate::phone::image_check(adb)?;
    println!("image: manifest.json agrees with all {n} files");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::process::Command;

    #[test]
    fn refresh_only_stages_public_files_and_preserves_private_materials() {
        let base = std::env::temp_dir().canonicalize().unwrap().join(format!("oneios-kit-{}", std::process::id()));
        fs::create_dir(&base).unwrap();
        let _cleanup = oneios_common::job::temp(&base);
        let assets = base.join("sapd-kit/sapd-home/Library/Caches/ipatool/sap/apple-assets-v2");
        fs::create_dir_all(&assets).unwrap();
        for name in ["CommerceKit", "CommerceCore", "CoreFP", "CoreFP.icxs"] {
            fs::write(assets.join(name), "private").unwrap();
        }
        let engines = base.join("sapd-kit/sapd-home/fp-engines");
        fs::create_dir_all(&engines).unwrap();
        fs::write(engines.join("AOSKit_x86_64"), "private-nac").unwrap();
        for dir in ["lib", "bin", "sapd-kit/lib", "transfer"] {
            fs::create_dir_all(base.join(dir)).unwrap();
        }
        fs::write(
            base.join("bin/oneios_root.sh"),
            "echo \"$1\" >> actions\nif [ \"$1\" = sapd-place ]; then test -s \"$2/sapd-ios\" && test -s \"$2/oneios-anisetted\" && test -s \"$2/sapd-home/fp-engines/AOSKit_x86_64\"; fi\n",
        )
        .unwrap();
        for (i, name) in FILES.iter().enumerate() {
            fs::write(base.join(name), name).unwrap();
            fs::write(base.join(format!("transfer/{i}")), name).unwrap();
            fs::write(base.join("sapd-kit").join(name), "old").unwrap();
        }
        let script = action("transfer", &inventory(&base).unwrap()).replace(STAGE, base.to_str().unwrap());
        let run = || Command::new("sh").args(["-c", &script]).output().unwrap();
        fs::write(base.join("transfer/0"), "corrupted").unwrap();
        assert!(!run().status.success());
        assert!(!base.join("actions").exists());
        fs::write(base.join("transfer/0"), FILES[0]).unwrap();
        let out = run();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(fs::read_to_string(base.join("actions")).unwrap(), "addon-merge\nsapd-place\n");
        let public = |dir: &Path| inventory(dir).unwrap().into_iter().take(FILES.len()).collect::<Vec<_>>();
        assert_eq!(public(&base), public(&base.join("sapd-kit")));
        assert_eq!(fs::read_to_string(assets.join("CommerceKit")).unwrap(), "private");
        assert_eq!(fs::read_to_string(engines.join("AOSKit_x86_64")).unwrap(), "private-nac");
        // A kit from before the NAC engines gets them from the new kit; the phone's other engine files stay.
        fs::remove_dir_all(&engines).unwrap();
        fs::create_dir_all(base.join("sapd-home/fp-engines")).unwrap();
        for name in [ENGINES[0], ENGINES[2]] {
            fs::write(base.join(name), name).unwrap();
        }
        let files = inventory(&base).unwrap();
        assert_eq!(files.len(), FILES.len() + 2);
        for (i, (name, _)) in files.iter().enumerate() {
            fs::write(base.join(format!("transfer/{i}")), name).unwrap();
        }
        let script = action("transfer", &files).replace(STAGE, base.to_str().unwrap());
        let out = Command::new("sh").args(["-c", &script]).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(files, inventory(&base.join("sapd-kit")).unwrap());
        fs::remove_file(base.join("NOTICE")).unwrap();
        symlink("sapd-ios", base.join("NOTICE")).unwrap();
        assert!(inventory(&base).is_err());
    }
}
