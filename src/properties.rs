use std::ffi::{CString, CStr};
use std::os::raw::{c_char, c_uchar};
use crate::ffi::{__system_property_get, __system_property_set};

// system property utilities
pub(crate) fn get_prop(key: &str) -> Option<String> {
    const PROP_VALUE_MAX: usize = 92;
    let c_key = CString::new(key).ok()?;
    let mut buffer = [0u8; PROP_VALUE_MAX];
    let len = unsafe { __system_property_get(c_key.as_ptr() as *const c_uchar, buffer.as_mut_ptr() as *mut c_uchar) };
    if len > 0 {
        let c_str = unsafe { CStr::from_ptr(buffer.as_ptr() as *const c_char) };
        Some(c_str.to_string_lossy().into_owned())
    } else { None }
}
pub(crate) fn get_prop_int(key: &str) -> Option<i32> {
    parse_positive_or_int(get_prop(key)?.as_str())
}

pub(crate) fn get_prop_float(key: &str) -> Option<f32> {
    parse_finite_float(get_prop(key)?.as_str())
}

#[allow(dead_code)]
pub(crate) fn set_prop(key: &str, val: &str) -> bool {
    let c_key = CString::new(key).ok().unwrap();
    let c_val = CString::new(val).ok().unwrap();
    unsafe { __system_property_set(c_key.as_ptr() as *const c_uchar, c_val.as_ptr() as *const c_uchar) == 0 }
}

fn parse_positive_or_int(raw: &str) -> Option<i32> {
    raw.trim().parse::<i32>().ok()
}

fn parse_finite_float(raw: &str) -> Option<f32> {
    raw.trim().parse::<f32>().ok().filter(|v| v.is_finite())
}

#[allow(dead_code)]
fn is_truthy(raw: &str) -> bool {
    let t = raw.trim();
    t.eq_ignore_ascii_case("true") || t == "1"
}

/// Vendor alias wins so enforcing vendor SELinux works without `system_prop`
/// denials; an explicit `0`/`false` on it disables debug even if the sys alias
/// is set.
pub(crate) fn read_debug_enabled() -> bool {
    read_bool_prop(&[crate::paths::vendor_dbg(), crate::paths::persist_dbg()], false)
}

pub(crate) fn read_override_min() -> Option<i32> {
    [
        crate::paths::vendor_obright_min(),
        crate::paths::persist_obright_min(),
        crate::paths::legacy_devmin(),
    ]
    .into_iter()
    .filter_map(get_prop_int)
    .find(|&v| v > 0)
}

pub(crate) fn read_override_max() -> Option<i32> {
    [
        crate::paths::vendor_obright_max(),
        crate::paths::persist_obright_max(),
        crate::paths::legacy_devmax(),
    ]
    .into_iter()
    .filter_map(get_prop_int)
    .find(|&v| v > 0)
}

pub(crate) fn read_override_min_float() -> Option<f32> {
    [
        crate::paths::vendor_obright_min_float(),
        crate::paths::persist_obright_min_float(),
    ]
    .into_iter()
    .filter_map(get_prop_float)
    .find(|&v| v > 0.0 && v < 0.45)
}

/// Raw backlight level to hold during DOZE/AOD. Vendor property wins so the
/// HAL can be configured without touching system properties.
/// Vendor property wins, system alias is the fallback. Unset uses `default`.
pub(crate) fn read_bool_prop(keys: &[&str], default: bool) -> bool {
    for key in keys {
        if let Some(raw) = get_prop(key) {
            let value = raw.trim();
            if value == "1" || value.eq_ignore_ascii_case("true") {
                return true;
            }
            if value == "0" || value.eq_ignore_ascii_case("false") {
                return false;
            }
        }
    }
    default
}


pub(crate) fn aod_support() -> bool {
    read_bool_prop(
        &[crate::paths::vendor_aod_support(), crate::paths::persist_aod_support()],
        true,
    )
}

pub(crate) fn aod_all_day_support() -> bool {
    read_bool_prop(
        &[crate::paths::vendor_aod_all_day(), crate::paths::persist_aod_all_day()],
        true,
    )
}

pub(crate) fn aod_doze_only() -> bool {
    read_bool_prop(
        &[crate::paths::vendor_aod_doze_only(), crate::paths::persist_aod_doze_only()],
        true,
    )
}

pub(crate) fn aod_panoramic_support() -> bool {
    read_bool_prop(
        &[crate::paths::vendor_aod_panoramic(), crate::paths::persist_aod_panoramic()],
        true,
    )
}

fn resolve_positive_int<I: IntoIterator<Item = Option<i32>>>(values: I) -> Option<i32> {
    values.into_iter().flatten().find(|&v| v > 0)
}

pub(crate) fn read_doze_brightness() -> Option<i32> {
    resolve_positive_int(
        [
            crate::paths::vendor_obright_aod(),
            crate::paths::persist_obright_aod(),
            crate::paths::vendor_doze_brightness(),
            crate::paths::persist_doze_brightness(),
        ]
        .into_iter()
        .map(get_prop_int),
    )
}

pub(crate) fn read_override_node() -> Option<String> {
    [
        crate::paths::vendor_obright_node(),
        crate::paths::persist_obright_node(),
    ]
    .into_iter()
    .filter_map(get_prop)
    .map(|s| s.trim().to_string())
    .find(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_trimmed_int_and_float() {
        assert_eq!(parse_positive_or_int(" 10 \n"), Some(10));
        assert_eq!(parse_positive_or_int("abc"), None);
        assert_eq!(parse_finite_float(" 0.075 "), Some(0.075));
        assert_eq!(parse_finite_float("NaN"), None);
        assert_eq!(parse_finite_float("inf"), None);
    }

    #[test]
    fn truthy_accepts_true_and_one() {
        assert!(is_truthy("true"));
        assert!(is_truthy(" TRUE "));
        assert!(is_truthy("1"));
        assert!(!is_truthy("false"));
        assert!(!is_truthy("0"));
    }

    #[test]
    fn resolve_positive_int_skips_missing_zero_and_negative() {
        assert_eq!(resolve_positive_int([None, Some(-1), Some(0)]), None);
        assert_eq!(resolve_positive_int([None, Some(-1), Some(0), Some(200)]), Some(200));
        assert_eq!(resolve_positive_int([Some(200), Some(150)]), Some(200));
    }
}
