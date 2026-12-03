#![allow(dead_code)]

// file paths & property keys
pub(crate) fn min_bright_path() -> &'static str { "/sys/class/leds/lcd-backlight/min_brightness" }
pub(crate) fn max_bright_path() -> &'static str { "/sys/class/leds/lcd-backlight/max_hw_brightness" }
pub(crate) fn max_bright_fallback_path() -> &'static str { "/sys/class/leds/lcd-backlight/max_brightness" }
pub(crate) fn bright_path() -> &'static str { "/sys/class/leds/lcd-backlight/brightness" }
pub(crate) fn log_tag() -> &'static str { "Xia-DisplayAdaptor" }
pub(crate) fn persist_dbg() -> &'static str { "persist.sys.rianixia.debug" }
pub(crate) fn vendor_dbg() -> &'static str { "persist.vendor.rianixia.debug" }
pub(crate) fn persist_obright_min() -> &'static str { "persist.sys.rianixia.obright_min" }
pub(crate) fn vendor_obright_min() -> &'static str { "persist.vendor.rianixia.obright_min" }
pub(crate) fn persist_obright_max() -> &'static str { "persist.sys.rianixia.obright_max" }
pub(crate) fn vendor_obright_max() -> &'static str { "persist.vendor.rianixia.obright_max" }
pub(crate) fn legacy_devmin() -> &'static str { "persist.sys.rianixia.custom.devmin.brightness" }
pub(crate) fn legacy_devmax() -> &'static str { "persist.sys.rianixia.custom.devmax.brightness" }
pub(crate) fn vendor_obright_min_float() -> &'static str { "persist.vendor.rianixia.obright_min_float" }
pub(crate) fn persist_obright_min_float() -> &'static str { "persist.sys.rianixia.obright_min_float" }
pub(crate) fn vendor_obright_node() -> &'static str { "persist.vendor.rianixia.obright_node" }
pub(crate) fn persist_obright_node() -> &'static str { "persist.sys.rianixia.obright_node" }
pub(crate) fn persist_hw_min() -> &'static str { "persist.sys.rianixia.hw_min" }
pub(crate) fn persist_hw_max() -> &'static str { "persist.sys.rianixia.hw_max" }


// Raw backlight level (1..max_hw_brightness) to hold while the panel is in
// DOZE / AOD. Unset or <= 0 falls back to the panel minimum (hw_min).
pub(crate) fn vendor_obright_aod() -> &'static str { "persist.vendor.rianixia.obright_aod" }
pub(crate) fn persist_obright_aod() -> &'static str { "persist.sys.rianixia.obright_aod" }
pub(crate) fn vendor_doze_brightness() -> &'static str { "persist.vendor.rianixia.doze_brightness" }
pub(crate) fn persist_doze_brightness() -> &'static str { "persist.sys.rianixia.doze_brightness" }

// AOD capability switches. The persist.vendor. variant wins so the HAL can be
// configured under enforcing vendor SELinux; the persist.sys. names in the
// request are supported as the alias/fallback.
pub(crate) fn vendor_aod_support() -> &'static str { "persist.vendor.rianixia.aod_support" }
pub(crate) fn persist_aod_support() -> &'static str { "persist.sys.rianixia.aod_support" }
pub(crate) fn vendor_aod_all_day() -> &'static str { "persist.vendor.rianixia.aod_all_day_support" }
pub(crate) fn persist_aod_all_day() -> &'static str { "persist.sys.rianixia.aod_all_day_support" }
pub(crate) fn vendor_aod_doze_only() -> &'static str { "persist.vendor.rianixia.aod_doze_only" }
pub(crate) fn persist_aod_doze_only() -> &'static str { "persist.sys.rianixia.aod_doze_only" }
pub(crate) fn vendor_aod_panoramic() -> &'static str { "persist.vendor.rianixia.aod_panoramic_support" }
pub(crate) fn persist_aod_panoramic() -> &'static str { "persist.sys.rianixia.aod_panoramic_support" }
