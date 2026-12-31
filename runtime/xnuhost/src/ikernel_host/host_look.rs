// SPDX-License-Identifier: MIT
//! What iOS says and draws about the phone it runs on, for the native engine: the name Settings shows as the model and
//! the panel's corner radius. ikernel puts both into `/product` as it loads the IOKit registry
//! (`runtime/ikernel/src/iokit.rs`, `HostProduct`), where MobileGestalt reads them. The model identifier (`iPhone18,2`),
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
    /// the panel's corner radius in points, for a panel whose corners are not the iPhone 17 Pro Max's 62
    corner: Option<u32>,
}

const LOOKS: &[Look] = &[
    // Square corners: One UI's own overlay for e3q says rounded_corner_radius_top and _bottom 2 dp. Not 0, which UIKit
    // and SpringBoard read as a phone with a home button.
    Look { model: "SM-S928", name: "Galaxy S24 Ultra", names_ios: true, corner: Some(2) },
    Look { model: "SM-S938", name: "Galaxy S25 Ultra", names_ios: false, corner: None },
    Look { model: "SM-S948", name: "Galaxy S26 Ultra", names_ios: false, corner: None },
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

/// `ikernel-corner-radius`: `auto`, `iphone` or 1 to 200 points.
pub fn corner_radius(value: &str) -> Option<String> {
    let value = value.trim();
    let points = value.parse().is_ok_and(|r: u32| (1..=200).contains(&r));
    (points || matches!(value, "auto" | "iphone")).then(|| value.to_owned())
}

/// The two variables ikernel reads. Neither is set where the iPhone's own value stays.
pub fn env(out: &mut Vec<String>, model: &str, settings: &Settings) {
    out.retain(|v| !v.starts_with("ONEIOS_PRODUCT_NAME=") && !v.starts_with("ONEIOS_PANEL_CORNER_RADIUS="));
    let look = look(model);
    let name = match settings.product_name.as_str() {
        "auto" => look.filter(|l| l.names_ios).map(|l| l.name),
        "iphone" => None,
        name => Some(name),
    };
    if let Some(name) = name {
        set_env_var(out, "ONEIOS_PRODUCT_NAME", name);
    }
    let corner = match settings.corner_radius.as_str() {
        "auto" => look.and_then(|l| l.corner),
        radius => radius.parse().ok(),
    };
    if let Some(radius) = corner {
        set_env_var(out, "ONEIOS_PANEL_CORNER_RADIUS", &radius.to_string());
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
    fn only_the_s24_ultra_names_itself_and_squares_its_corners_by_default() {
        let s = Settings::default();
        for model in ["SM-S928B", "SM-S928U1", "SM-S9280"] {
            assert_eq!(
                of(model, &s),
                ["KEEP=1", "ONEIOS_PRODUCT_NAME=Galaxy S24 Ultra", "ONEIOS_PANEL_CORNER_RADIUS=2"]
            );
        }
        for model in ["SM-S938B", "SM-S948B", "SM-S931B", "SM-S921B", "Mi A3", ""] {
            assert_eq!(of(model, &s), ["KEEP=1"], "{model}");
        }
        assert_eq!(marketing_name("SM-S938B"), Some("Galaxy S25 Ultra"));
        assert_eq!(marketing_name("SM-S931B"), None);
    }

    #[test]
    fn settings_turn_each_off_or_give_a_value() {
        let mut s = Settings::default();
        s.set("ikernel-product-name", "iphone").unwrap();
        assert_eq!(of("SM-S928B", &s), ["KEEP=1", "ONEIOS_PANEL_CORNER_RADIUS=2"]);
        s.set("ikernel-corner-radius", "iphone").unwrap();
        assert_eq!(of("SM-S928B", &s), ["KEEP=1"]);
        s.set("ikernel-product-name", " Pocket Phone ").unwrap();
        s.set("ikernel-corner-radius", "34").unwrap();
        assert_eq!(of("SM-S931B", &s), ["KEEP=1", "ONEIOS_PRODUCT_NAME=Pocket Phone", "ONEIOS_PANEL_CORNER_RADIUS=34"]);
        for bad in ["caf\u{e9}", "a\nb", &"x".repeat(49)] {
            assert!(s.set("ikernel-product-name", bad).is_err(), "{bad:?}");
        }
        for bad in ["", "0", "201", "-1", "round"] {
            assert!(s.set("ikernel-corner-radius", bad).is_err(), "{bad:?}");
        }
        let mut empty = s.clone();
        empty.set("ikernel-product-name", " ").unwrap();
        assert_eq!(empty.product_name, "auto");
        let mut higher = Settings::default();
        higher.merge_under(&s);
        assert_eq!((higher.product_name.as_str(), higher.corner_radius.as_str()), ("Pocket Phone", "34"));
    }
}
