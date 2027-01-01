//! The key a release APK is signed with. The password never reaches a command line, a log or git.

use super::{apk::normalize_digest, Lane, Result};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// This fork's key: a Gradle-style properties file (storeFile, storePassword, keyAlias, keyPassword). storeFile is
/// relative to the properties file. `ONEIOS_SIGNING_PROPERTIES` names another file.
const PROPERTIES: &str = "secrets/oneios-fork.properties";
/// Upstream's Android debug key, with the well-known password.
const DEBUG_KEYSTORE: &str = "secrets/oneios-debug.keystore";
/// The passwords reach keytool and apksigner in these variables of the child process only.
const STORE_ENV: &str = "ONEIOS_SIGN_STORE_PASSWORD";
const KEY_ENV: &str = "ONEIOS_SIGN_KEY_PASSWORD";

pub(super) struct Key {
    store: PathBuf,
    alias: String,
    store_password: String,
    key_password: String,
}

impl Key {
    pub fn load(root: &Path) -> Result<Self> {
        let named = env::var_os("ONEIOS_SIGNING_PROPERTIES").filter(|v| !v.is_empty()).map(PathBuf::from);
        let properties = named.clone().unwrap_or_else(|| root.join(PROPERTIES));
        if named.is_some() || properties.is_file() {
            return Self::parse(&properties);
        }
        let store = root.join(DEBUG_KEYSTORE);
        if !store.is_file() {
            return Err(format!("no {PROPERTIES} or {DEBUG_KEYSTORE} (see docs/releases.md, The fork's signing key)"));
        }
        let password = "android".to_owned();
        Ok(Self { store, alias: "androiddebugkey".into(), key_password: password.clone(), store_password: password })
    }

    fn parse(path: &Path) -> Result<Self> {
        let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let value = |name: &str| {
            text.lines()
                .filter_map(|line| line.trim().split_once('='))
                .find(|(key, value)| key.trim() == name && !value.trim().is_empty())
                .map(|(_, value)| value.trim().to_owned())
                .ok_or_else(|| format!("{}: no {name}", path.display()))
        };
        let store = path.parent().unwrap_or(Path::new("")).join(value("storeFile")?);
        if !store.is_file() {
            return Err(format!("{}: no such key store", store.display()));
        }
        let store_password = value("storePassword")?;
        let key_password = value("keyPassword").unwrap_or_else(|_| store_password.clone());
        Ok(Self { store, alias: value("keyAlias")?, store_password, key_password })
    }

    /// The certificate's SHA-256, as lower-case hex.
    pub fn digest(&self, lane: &Lane) -> Result<String> {
        let mut keytool = lane.exec("keytool", &["-list", "-v", "-storepass:env", STORE_ENV, "-alias", &self.alias]);
        keytool.arg("-keystore").arg(&self.store).env(STORE_ENV, &self.store_password).env("LC_ALL", "C");
        let text = lane.capture(&mut keytool).map_err(|_| "keytool cannot read the signing key".to_owned())?;
        text.lines()
            .find_map(|line| line.trim().strip_prefix("SHA256: ").and_then(normalize_digest))
            .ok_or_else(|| format!("{}: no certificate for the alias", self.store.display()))
    }

    /// Sign an aligned APK in place, replacing every signature it has.
    pub fn sign(&self, lane: &Lane, build_tools: &Path, apk: &Path) -> Result<()> {
        let mut sign: Command = lane.command(build_tools.join("apksigner"));
        sign.args(["sign", "--ks"])
            .arg(&self.store)
            .args(["--ks-key-alias", &self.alias])
            .args(["--ks-pass", &format!("env:{STORE_ENV}"), "--key-pass", &format!("env:{KEY_ENV}")])
            .args(["--v4-signing-enabled", "false"])
            .arg(apk)
            .env(STORE_ENV, &self.store_password)
            .env(KEY_ENV, &self.key_password);
        lane.run_redacted(&mut sign, &self.store_password)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_properties_file_names_the_store_beside_it() {
        let dir = env::temp_dir().join(format!("oneios-signing-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("key.properties");
        let write = |text: &str| fs::write(&file, text).unwrap();
        write("# fork\nstoreFile=key.p12\nstorePassword = a=b\nkeyAlias=fork\n");
        assert!(Key::parse(&file).err().unwrap().contains("no such key store"));
        fs::write(dir.join("key.p12"), b"x").unwrap();
        let key = Key::parse(&file).unwrap();
        assert_eq!(
            (key.alias.as_str(), key.store_password.as_str(), key.key_password.as_str()),
            ("fork", "a=b", "a=b")
        );
        assert_eq!(key.store, dir.join("key.p12"));
        write("storeFile=key.p12\nstorePassword=secret-fixture\n");
        let error = Key::parse(&file).err().unwrap();
        assert!(error.contains("no keyAlias") && !error.contains("secret-fixture"));
        fs::remove_dir_all(dir).unwrap();
    }
}
