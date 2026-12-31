// SPDX-License-Identifier: MIT
//! What iOS says about the phone it runs on, for the native engine: the name Settings shows as the model. ikernel puts it
//! into `/product` as it loads the IOKit registry
//! (`runtime/ikernel/src/iokit.rs`, `HostProduct`), where MobileGestalt reads it. The model identifier (`iPhone18,2`),
//! which Apple ID and the App Store go by, is never part of it.

use super::options::Settings;
use super::run::set_env_var;

struct Look {
    /// the start of `ro.product.model`
    model: &'static str,
    /// the marketing name (also what the OneiOS app in iOS shows as the host)
    name: &'static str,
    /// iOS shows `name` without being asked
    names_ios: bool,
}

const LOOKS: &[Look] = &[
    Look { model: "SM-S928", name: "Galaxy S24 Ultra", names_ios: true },
    Look { model: "SM-S938", name: "Galaxy S25 Ultra", names_ios: false },
    Look { model: "SM-S948", name: "Galaxy S26 Ultra", names_ios: false },
];

fn look(model: &str) -> Option<&'static Look> {
    LOOKS.iter().find(|l| model.starts_with(l.model))
}

/// The Ultra models' marketing name.
pub fn marketing_name(model: &str) -> Option<&'static str> {
    look(model).map(|l| l.name)
}

/// `ikernel-product-name`: `auto` (also empty), `iphone` (keep the iPhone's) or a name ikernel takes (printable ASCII, 48 at
/// most, without the spaces around it).
pub fn product_name(value: &str) -> Option<String> {
    let name = value.trim();
    let valid = name.len() <= 48 && name.bytes().all(|b| (b' '..=b'~').contains(&b));
    valid.then(|| if name.is_empty() { "auto".to_owned() } else { name.to_owned() })
}

/// The variable ikernel reads. It is not set where the iPhone's own value stays.
pub fn env(out: &mut Vec<String>, model: &str, settings: &Settings) {
    out.retain(|v| !v.starts_with("ONEIOS_PRODUCT_NAME="));
    let look = look(model);
    let name = match settings.product_name.as_str() {
        "auto" => look.filter(|l| l.names_ios).map(|l| l.name),
        "iphone" => None,
        name => Some(name),
    };
    if let Some(name) = name {
        set_env_var(out, "ONEIOS_PRODUCT_NAME", name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(model: &str, settings: &Settings) -> Vec<String> {
        let mut out = vec!["KEEP=1".to_owned(), "ONEIOS_PRODUCT_NAME=inherited".to_owned()];
        env(&mut out, model, settings);
        out
    }

    #[test]
    fn only_the_s24_ultra_names_itself_by_default() {
        let s = Settings::default();
        for model in ["SM-S928B", "SM-S928U1", "SM-S9280"] {
            assert_eq!(of(model, &s), ["KEEP=1", "ONEIOS_PRODUCT_NAME=Galaxy S24 Ultra"]);
        }
        for model in ["SM-S938B", "SM-S948B", "SM-S931B", "SM-S921B", "Mi A3", ""] {
            assert_eq!(of(model, &s), ["KEEP=1"], "{model}");
        }
        assert_eq!(marketing_name("SM-S938B"), Some("Galaxy S25 Ultra"));
        assert_eq!(marketing_name("SM-S931B"), None);
    }

    #[test]
    fn the_setting_turns_it_off_or_gives_a_name() {
        let mut s = Settings::default();
        s.set("ikernel-product-name", "iphone").unwrap();
        assert_eq!(of("SM-S928B", &s), ["KEEP=1"]);
        s.set("ikernel-product-name", " Pocket Phone ").unwrap();
        assert_eq!(of("SM-S931B", &s), ["KEEP=1", "ONEIOS_PRODUCT_NAME=Pocket Phone"]);
        for bad in ["caf\u{e9}", "a\nb", &"x".repeat(49)] {
            assert!(s.set("ikernel-product-name", bad).is_err(), "{bad:?}");
        }
        let mut empty = s.clone();
        empty.set("ikernel-product-name", " ").unwrap();
        assert_eq!(empty.product_name, "auto");
        let mut higher = Settings::default();
        higher.merge_under(&s);
        assert_eq!(higher.product_name, "Pocket Phone");
    }
}
