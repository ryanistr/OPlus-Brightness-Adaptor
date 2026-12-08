use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};

use rsbinder::{BinderResult, Interface, SIBinder, Strong};

use crate::constants::{
    feature, split_feature_id, BRIGHTNESS_OFF, PANEL_ID_SLOTS, SERVICE_NAME,
};
use crate::logging::{log_d, log_e};
use crate::modes::dbg_on;
use crate::panel_bindings::vendor::oplus::hardware::displaypanelfeature::IDisplayPanelFeature::{
    BnDisplayPanelFeature, IDisplayPanelFeature,
};
use crate::range::BrightnessRange;
use crate::scaling::scale_brightness_curved;
use crate::state::{FeatureStore, Value};
use crate::writer::write_brightness;

pub struct HookSignal {
    last_probed_pid: AtomicI32,
    system_server_pid: Mutex<i32>,
    cv: Condvar,
}

impl HookSignal {
    pub fn new() -> Self {
        Self {
            last_probed_pid: AtomicI32::new(0),
            system_server_pid: Mutex::new(0),
            cv: Condvar::new(),
        }
    }

    /// Capture `system_server`'s PID from Binder IPC so the supervisor never scans `/proc`.
    pub fn offer_caller(&self, uid: u32, pid: i32) {
        if uid != 1000 || pid <= 0 || pid == std::process::id() as i32 {
            return;
        }
        if self.last_probed_pid.load(Ordering::Relaxed) == pid {
            return;
        }
        self.last_probed_pid.store(pid, Ordering::Relaxed);
        if crate::gui_hook::is_system_server_pid(pid) {
            if let Ok(mut guard) = self.system_server_pid.lock() {
                *guard = pid;
                self.cv.notify_all();
            }
        }
    }

    pub fn current_pid(&self) -> i32 {
        self.system_server_pid.lock().map(|g| *g).unwrap_or(0)
    }

    pub fn clear_pid_if(&self, stale_pid: i32) {
        if let Ok(mut guard) = self.system_server_pid.lock() {
            if *guard == stale_pid {
                *guard = 0;
                self.last_probed_pid.store(0, Ordering::Relaxed);
            }
        }
    }

    pub fn wait_timeout(&self, dur: std::time::Duration) -> i32 {
        if let Ok(guard) = self.system_server_pid.lock() {
            if *guard > 0 {
                return *guard;
            }
            let (guard, _) = self.cv.wait_timeout(guard, dur).unwrap_or_else(|e| e.into_inner());
            return *guard;
        }
        std::thread::sleep(dur);
        0
    }
}

pub struct Inner {
    pub store: FeatureStore,
    pub hw_min: AtomicI32,
    pub hw_max: AtomicI32,
    pub range: Arc<RwLock<BrightnessRange>>,
    pub last_hw_val: Mutex<i32>,
    pub last_raw_val: AtomicI32,
    pub has_brightness: AtomicBool,
    pub screen_state: AtomicI32,
    pub sysfs_fd: Option<i32>,
    pub bright_node: String,
    pub persistence_path: Option<PathBuf>,
    pub hook_signal: Arc<HookSignal>,
}

impl Inner {
    pub fn hw_min(&self) -> i32 {
        self.hw_min.load(Ordering::Relaxed)
    }

    pub fn hw_max(&self) -> i32 {
        self.hw_max.load(Ordering::Relaxed)
    }

    pub fn update_hw_bounds(&self, min: i32, max: i32) {
        self.hw_min.store(min, Ordering::Relaxed);
        self.hw_max.store(max, Ordering::Relaxed);
    }
    fn write_sysfs(&self, target_hw: i32, dbg: bool) {
        if let Some(fd) = self.sysfs_fd {
            if let Ok(mut last) = self.last_hw_val.lock() {
                write_brightness(fd, target_hw, &mut last, dbg);
            }
        }
    }

    /// Write the brightness, bypassing the writer's same-value skip.
    ///
    /// The panel re-initialises while it is off, so a write of the value it
    /// already had is skipped by the kernel's LED core and the panel stays
    /// dark. Forcing the write makes the driver re-apply the level.
    fn write_sysfs_forced(&self, target_hw: i32, dbg: bool) {
        if let Some(fd) = self.sysfs_fd {
            if let Ok(mut last) = self.last_hw_val.lock() {
                let prev = *last;
                *last = -1;
                write_brightness(fd, target_hw, &mut last, dbg);
                if *last < 0 {
                    *last = prev;
                }
            }
        }
    }

    /// Read the screen state, preferring the framework's live
    /// `debug.tracing.screen_state` property if set, otherwise the tracked atomic.
    /// Note: if `debug.tracing.screen_state` reports SCREEN_STATE_DOZE_SUSPEND (4),
    /// we actively clamp it on the system property to SCREEN_STATE_DOZE (3) and coerce it
    /// in memory because this panel does not support DOZE_SUSPEND.
    pub fn current_screen_state(&self) -> i32 {
        if let Some(prop_state) = crate::properties::get_prop_int("debug.tracing.screen_state") {
            if (crate::constants::SCREEN_STATE_OFF..=crate::constants::SCREEN_STATE_DOZE_SUSPEND)
                .contains(&prop_state)
            {
                let effective_state = if prop_state == crate::constants::SCREEN_STATE_DOZE_SUSPEND {
                                        crate::constants::SCREEN_STATE_DOZE
                } else {
                    prop_state
                };
                let current = self.screen_state.load(Ordering::SeqCst);
                if current != effective_state {
                    self.screen_state.store(effective_state, Ordering::SeqCst);
                }
                return effective_state;
            }
        }
        let current = self.screen_state.load(Ordering::SeqCst);
        if current == crate::constants::SCREEN_STATE_DOZE_SUSPEND {
                        self.screen_state.store(crate::constants::SCREEN_STATE_DOZE, Ordering::SeqCst);
            crate::constants::SCREEN_STATE_DOZE
        } else {
            current
        }
    }

    /// Whether the panel is fully off.
    pub fn is_screen_off(&self) -> bool {
        self.current_screen_state() == crate::constants::SCREEN_STATE_OFF
    }

    /// Whether AOD or Doze is active.
    pub fn is_doze_or_aod(&self) -> bool {
        let state = self.current_screen_state();
        state == crate::constants::SCREEN_STATE_DOZE
            || state == crate::constants::SCREEN_STATE_DOZE_SUSPEND
    }

    /// Whether AOD is enabled via system properties and the `feature::AOD` store.
    pub fn is_aod_enabled(&self) -> bool {
        if !crate::properties::aod_support() {
            return false;
        }
        self.store
            .get(0, feature::AOD)
            .and_then(|v| match v {
                Value::Int(n) => Some(n > 0),
                _ => None,
            })
            .unwrap_or(true)
    }

    /// Backlight level to hold while dozing (AOD).
    ///
    /// `STATE_DOZE` / `STATE_DOZE_SUSPEND` is always AOD: uses the configured
    /// AOD brightness property (`persist.vendor.rianixia.obright_aod` /
    /// `persist.sys.rianixia.obright_aod` / `doze_brightness`) when set,
    /// otherwise falls back to `hw_min` (which may be > 1 on some devices),
    /// clamped to `1..=hw_max`.
    pub fn doze_level(&self) -> i32 {
        self.resolve_doze_level(crate::properties::read_doze_brightness())
    }

    pub(crate) fn resolve_doze_level(&self, aod_brightness: Option<i32>) -> i32 {
        let max_hw = self.hw_max().max(1);
        match aod_brightness {
            Some(level) if level > 0 => level.clamp(1, max_hw),
            _ => self.hw_min().clamp(1, max_hw),
        }
    }

    /// Backlight level to hold when the panel is in `STATE_OFF`.
    ///
    /// Always returns `BRIGHTNESS_OFF` (0) unless AOD is enabled and a specific
    /// positive AOD brightness is configured.
    pub fn screen_off_level(&self) -> i32 {
        self.resolve_screen_off_level(
            self.is_aod_enabled(),
            crate::properties::read_doze_brightness(),
        )
    }

    pub(crate) fn resolve_screen_off_level(
        &self,
        aod_enabled: bool,
        aod_brightness: Option<i32>,
    ) -> i32 {
        if !aod_enabled {
            return BRIGHTNESS_OFF;
        }
        match aod_brightness {
            Some(level) if level > 0 => level.clamp(1, self.hw_max().max(1)),
            _ => BRIGHTNESS_OFF,
        }
    }

    /// Re-apply the configured doze level while the panel is dozing. Called by
    /// the low-frequency watchdog to win against any later framework write.
    pub fn enforce_doze_brightness(&self, dbg: bool) {
        if !self.is_doze_or_aod() {
            return;
        }
        let target = self.doze_level();
        // DisplayPowerController writes its own doze brightness on every
        // DOZE <-> DOZE_SUSPEND transition, bypassing our cached last value.
        // Compare against the live sysfs node so the override wins quickly
        // without writing when nothing changed.
        if crate::utils::read_file_int(&self.bright_node) == Some(target) {
            return;
        }
        // Force past the writer's cached value: DisplayPowerController writes
        // the node directly, so our cache can be stale while the node is not.
        self.write_sysfs_forced(target, dbg);
    }

    /// Ensure the panel backlight is holding the configured doze level.
    pub fn ensure_doze_level(&self, dbg: bool) {
        if self.is_doze_or_aod() {
            self.write_sysfs(self.doze_level(), dbg);
        }
    }

    /// The level to write when the panel is being turned off.
    ///
    /// Returns `doze_level()` while in DOZE/DOZE_SUSPEND, `screen_off_level()`
    /// for `STATE_OFF`, and `BRIGHTNESS_OFF` (0) otherwise.
    fn off_level(&self) -> i32 {
        match self.current_screen_state() {
            crate::constants::SCREEN_STATE_DOZE
            | crate::constants::SCREEN_STATE_DOZE_SUSPEND => self.doze_level(),
            crate::constants::SCREEN_STATE_OFF => self.screen_off_level(),
            _ => BRIGHTNESS_OFF,
        }
    }

    /// Apply a screen state transition.
    ///
    /// The panel must not be left holding the brightness it had when the
    /// screen goes off: the panel re-initialises on the next wake, and the
    /// kernel's LED core skips a write whose value it already cached, so
    /// re-writing the same value leaves the panel dark. Going off therefore
    /// drops the panel to 0, and coming back to ON raises it to the brightness
    /// that was requested, as a real change the driver cannot skip.
    pub fn apply_screen_state(&self, mut state: i32, dbg: bool) {
        if state == crate::constants::SCREEN_STATE_DOZE_SUSPEND {
                        state = crate::constants::SCREEN_STATE_DOZE;
        }
        let prev = self.screen_state.swap(state, Ordering::SeqCst);
        if prev == state {
            return;
        }

        if state == crate::constants::SCREEN_STATE_ON {
            if dbg {
                log_d(&format!(
                    "[PanelService] screen state {} -> ON, raising brightness back",
                    prev
                ));
            }
            let raw = self.last_raw_val.load(Ordering::SeqCst);
            if self.has_brightness.load(Ordering::SeqCst) && raw > 0 {
                self.apply_brightness_forced(raw);
            }
            return;
        }

        if dbg {
            log_d(&format!(
                "[PanelService] screen state {} -> {}, dropping brightness",
                prev, state
            ));
        }

        if state == crate::constants::SCREEN_STATE_DOZE
            || state == crate::constants::SCREEN_STATE_DOZE_SUSPEND
        {
            self.write_sysfs(self.doze_level(), dbg);
            return;
        }

        self.write_sysfs(self.off_level(), dbg);
    }

    /// Apply the panel power state sent over the panel-feature AIDL.
    ///
    /// This encoding is the panel feature's own (0/3 = off, 1/2 = on), not
    /// `debug.tracing.screen_state`, so it is kept separate from that.
    pub fn apply_power_state(&self, on: bool, dbg: bool) {
        if on {
            if dbg {
                log_d("[PanelService] panel power on, raising brightness back");
            }
            let raw = self.last_raw_val.load(Ordering::SeqCst);
            if self.has_brightness.load(Ordering::SeqCst) && raw > 0 {
                self.apply_brightness(raw);
            }
        } else {
            if dbg {
                log_d("[PanelService] panel power off, dropping brightness");
            }
            self.write_sysfs(self.off_level(), dbg);
        }
    }

    pub fn apply_brightness(&self, raw: i32) {
        self.apply_brightness_inner(raw, false);
    }

    /// Apply the brightness, forcing the write through even when the value is
    /// the one the writer last wrote.
    ///
    /// The panel re-initialises while the screen is off, so the kernel's LED
    /// core drops a write whose value it already cached and the panel stays
    /// dark. This is the wake path.
    pub fn apply_brightness_forced(&self, raw: i32) {
        self.apply_brightness_inner(raw, true);
    }

    /// The levels to write, in order, when the brightness changes with the
    /// screen state.
    ///
    /// The panel re-initialises while it is off, so the level it is restored
    /// to can be the one it already had, and the kernel's LED core skips that
    /// write. Going through an intermediate level makes both writes a real
    /// value change, so the driver applies the target.
    pub fn state_change_levels(&self, target_hw: i32) -> [i32; 2] {
        [crate::scaling::compute_state_change_level(self.hw_min(), self.hw_max()), target_hw]
    }

    fn apply_brightness_inner(&self, raw: i32, force: bool) {
        let dbg = dbg_on();
        self.last_raw_val.store(raw, Ordering::SeqCst);
        self.has_brightness.store(true, Ordering::SeqCst);

        if self.is_screen_off() {
            // The panel is off: keep it at the off level rather than applying
            // the user brightness, so the value it is restored to on wake
            // differs from the one it was left at.
            self.write_sysfs(self.off_level(), dbg);
            return;
        }

        if self.is_doze_or_aod() {
            // In AOD/Doze: keep panel at doze level (floored at hw_min),
            // do not blast full daytime brightness onto the sleeping panel.
            self.write_sysfs(self.off_level(), dbg);
            return;
        }

        let target_hw = if raw <= 0 {
            BRIGHTNESS_OFF
        } else {
            let range = *self.range.read().unwrap();
            scale_brightness_curved(raw, self.hw_min(), self.hw_max(), range.min, range.max)
        };

        if dbg {
            log_d(&format!(
                "[PanelService] apply_brightness: raw={} -> scaled hw={}",
                raw, target_hw
            ));
        }

        // The panel backlight node is a 1..511 scale (max_hw_brightness=511) and is what the
        // mediatek panel driver actually reads. The light HAL's backlight id is a 0..255 light, so
        // it cannot express the upper half of the panel range and is only a fallback.
        if self.sysfs_fd.is_some() {
            if force {
                let levels = self.state_change_levels(target_hw);
                for (i, level) in levels.iter().enumerate() {
                    if i > 0 {
                        std::thread::sleep(std::time::Duration::from_millis(
                            crate::constants::STATE_CHANGE_DELAY_MS,
                        ));
                    }
                    self.write_sysfs_forced(*level, dbg);
                }
            } else {
                self.write_sysfs(target_hw, dbg);
            }
        } else {
            log_e("[PanelService] no backlight sysfs node is open; brightness not applied");
        }

        // The Oplus 11-bit brightness is tracked in last_raw_val; the OS14 addon file mirror is
        // not used on OS15+ and the write is rejected for the service uid.
        // Persist to disk so last known brightness survives reboot
        if raw > 0 {
            if let Some(ref path) = self.persistence_path {
                let _ = std::fs::write(path, format!("{}\n", raw));
            }
        }
    }

    pub fn force_restore_brightness(&self, source: &str) {
        let dbg = dbg_on();

        // Invalidate cached hardware brightness so writer does not skip write
        if let Ok(mut last) = self.last_hw_val.lock() {
            *last = -1;
        }

        let mut target_raw = -1;

        // 1. Try the persistent file backup.
        if target_raw <= 0 {
            if let Some(ref path) = self.persistence_path {
                if let Ok(content) = std::fs::read_to_string(path) {
                    if let Ok(val) = content.trim().parse::<i32>() {
                        if val > 0 {
                            target_raw = val;
                            if dbg {
                                log_d(&format!(
                                    "[DisplayAdaptor] Restore ({}): fetched from {}: raw={}",
                                    source, path.display(), target_raw
                                ));
                            }
                        }
                    }
                }
            }
        }

        // 2. Try in-memory last_raw_val
        if target_raw <= 0 {
            let val = self.last_raw_val.load(Ordering::SeqCst);
            if val > 0 {
                target_raw = val;
            }
        }

        // 3. Default range minimum
        if target_raw <= 0 {
            target_raw = self.range.read().map(|r| r.min).unwrap_or(crate::constants::FALLBACK_MIN);
        }

        log_d(&format!(
            "[DisplayAdaptor] Restoring brightness (source={}): raw={}",
            source, target_raw
        ));

        self.apply_brightness(target_raw);
    }
}

pub struct PanelService {
    pub inner: Arc<Inner>,
}

impl PanelService {
    pub fn new(
        hw_min: i32,
        hw_max: i32,
        range: Arc<RwLock<BrightnessRange>>,
        sysfs_fd: Option<i32>,
        bright_node: String,
    ) -> (Self, Arc<Inner>) {
        let persistence_path = crate::state::resolve_addon_dir().map(|d| d.join("last_brightness"));
        let persisted_raw = persistence_path
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| s.trim().parse::<i32>().ok())
            .filter(|&v| v > 0);
        let has_initial = persisted_raw.is_some();
        let initial_raw = persisted_raw.unwrap_or_else(|| {
            range.read().map(|r| r.min).unwrap_or(crate::constants::FALLBACK_MIN)
        });
        let inner = Arc::new(Inner {
            store: FeatureStore::default(),
            hw_min: AtomicI32::new(hw_min),
            hw_max: AtomicI32::new(hw_max),
            range,
            last_hw_val: Mutex::new(-1),
            last_raw_val: AtomicI32::new(initial_raw),
            has_brightness: AtomicBool::new(has_initial),
            screen_state: AtomicI32::new(crate::constants::SCREEN_STATE_ON),
            sysfs_fd,
            bright_node,
            persistence_path,
            hook_signal: Arc::new(HookSignal::new()),
        });
        (Self { inner: Arc::clone(&inner) }, inner)
    }

    pub fn register(self) -> Result<Strong<dyn IDisplayPanelFeature>, rsbinder::Status> {
        let service: Strong<dyn IDisplayPanelFeature> = BnDisplayPanelFeature::new_binder(self);
        rsbinder::hub::add_service(SERVICE_NAME, service.as_binder())?;
        Ok(service)
    }
}

impl Interface for PanelService {
    fn as_binder(&self) -> SIBinder {
        panic!("PanelService is not a binder; wrap it with BnDisplayPanelFeature::new_binder")
    }
}

pub fn is_fp_feature(feature: i32) -> bool {
    matches!(
        feature,
        feature::FP_TYPE
            | feature::FP_PRESS
            | feature::DIMLAY_HBM
            | feature::DIMLAYER_BL_EN
            | 179
    )
}

impl IDisplayPanelFeature for PanelService {
    fn r#getDisplayPanelFeatureValue(
        &self,
        feature_id: i32,
        feature_values: &mut Vec<i32>,
    ) -> BinderResult<i32> {
        self.inner
            .hook_signal
            .offer_caller(rsbinder::get_calling_uid(), rsbinder::get_calling_pid() as i32);
        let (display, feature) = split_feature_id(feature_id);
        let slots = feature_values.len();
        let dbg = dbg_on();

        if is_fp_feature(feature) {
            if dbg {
                log_d(&format!(
                    "[PanelService] getDisplayPanelFeatureValue(0x{:x}) dropped (fingerprint feature; falling back to non-HAL path)",
                    feature
                ));
            }
            return Err(rsbinder::StatusCode::UnknownTransaction.into());
        }

        if feature == feature::MAX_BRIGHTNESS
            || feature == feature::LCD_MAX_BRIGHTNESS
            || feature == feature::LCD_MAX_BRIGHTNESS_ALT
        {
            let hw_max = self.inner.hw_max();
            if dbg {
                log_d(&format!(
                    "[PanelService] getDisplayPanelFeatureValue(MAX_BRIGHTNESS): {}",
                    hw_max
                ));
            }
            let mut values = vec![hw_max];
            values.resize(slots, 0);
            *feature_values = values;
            return Ok(0);
        }

        if feature == feature::O_BRIGHTNESS {
            let raw = self.inner.last_raw_val.load(Ordering::SeqCst);
            if dbg {
                log_d(&format!(
                    "[PanelService] getDisplayPanelFeatureValue(O_BRIGHTNESS): {}",
                    raw
                ));
            }
            let mut values = vec![raw];
            values.resize(slots, 0);
            *feature_values = values;
            return Ok(0);
        }

        if feature == feature::PANEL_ID {
            let mut produced = vec![0; PANEL_ID_SLOTS];
            produced.resize(slots, 0);
            *feature_values = produced;
            return Ok(0);
        }

        if feature == feature::AOD_PANEL_CAPABILITY {
            // Bits consumed by SystemUI SmoothTransitionController:
            //   1 -> gotoDozeWithOff = false (DOZE only)
            //   2 -> isSupportSmoothTransition (workshop / seamless AOD)
            //   4 -> isSupportPanoramicByPanelFeature
            //   8 -> isSupportPanoramicAllDayByPanelFeature
            // All switches default to on, preserving the previous 0x0f reply.
            let mut capability = 0i32;
            if crate::properties::aod_support() {
                if crate::properties::aod_doze_only() {
                    capability |= 1;
                }
                capability |= 2;
                if crate::properties::aod_panoramic_support() {
                    capability |= 4;
                    if crate::properties::aod_all_day_support() {
                        capability |= 8;
                    }
                }
            }
            let mut produced = vec![capability];
            produced.resize(slots, 0);
            *feature_values = produced;
            if dbg {
                log_d(&format!(
                    "[PanelService] getDisplayPanelFeatureValue(AOD_PANEL_CAPABILITY): {:?}",
                    feature_values
                ));
            }
            return Ok(0);
        }

        if feature == feature::AOD {
            if !crate::properties::aod_support() {
                let mut produced = vec![0];
                produced.resize(slots, 0);
                *feature_values = produced;
                return Ok(0);
            }
            let val = self
                .inner
                .store
                .get(display, feature)
                .and_then(|v| match v {
                    Value::Int(n) => Some(n),
                    _ => None,
                })
                .unwrap_or(1);
            let mut produced = vec![val];
            produced.resize(slots, 0);
            *feature_values = produced;
            return Ok(0);
        }

        if let Some(value) = self.inner.store.get(display, feature) {
            let mut produced: Vec<i32> = match &value {
                Value::Ints(v) => v.clone(),
                Value::Int(v) => vec![*v],
                Value::Strings(_) => Vec::new(),
            };
            produced.resize(slots, 0);
            *feature_values = produced;

            if dbg {
                log_d(&format!(
                    "[PanelService] getDisplayPanelFeatureValue(0x{:x}) -> {:?}",
                    feature, feature_values
                ));
            }
            return Ok(0);
        }

        if dbg {
            log_d(&format!(
                "[PanelService] getDisplayPanelFeatureValue(0x{:x}) unsupported; returning empty support",
                feature
            ));
        }
        // Never fail a capability query: SystemUI treats a failed binder call as
        // "panel feature unavailable" and disables the whole AOD feature chain.
        feature_values.resize(slots.max(1), 0);
        Ok(0)
    }

    fn r#setDisplayPanelFeatureValue(
        &self,
        feature_id: i32,
        feature_values: &[i32],
    ) -> BinderResult<i32> {
        self.inner
            .hook_signal
            .offer_caller(rsbinder::get_calling_uid(), rsbinder::get_calling_pid() as i32);
        let (display, feature) = split_feature_id(feature_id);
        let dbg = dbg_on();
        let val = feature_values.first().copied().unwrap_or(0);

        if is_fp_feature(feature) {
            if dbg {
                log_d(&format!(
                    "[PanelService] setDisplayPanelFeatureValue: id=0x{:x} (feature=0x{:x}) dropped (fingerprint feature; falling back to non-HAL path)",
                    feature_id, feature
                ));
            }
            return Err(rsbinder::StatusCode::UnknownTransaction.into());
        }

        if dbg {
            log_d(&format!(
                "[PanelService] setDisplayPanelFeatureValue: id=0x{:x} (feature=0x{:x}) values={:?}",
                feature_id, feature, feature_values
            ));
        }

        if feature == feature::O_BRIGHTNESS {
            self.inner.apply_brightness(val);
            return Ok(0);
        }

        if feature == feature::POWER_STATUS {
            // Android wakefulness: 0=ASLEEP, 1=AWAKE, 2=DREAMING, 3=DOZING
            let new_state = match val {
                1 => crate::constants::SCREEN_STATE_ON,
                2 | 3 => crate::constants::SCREEN_STATE_DOZE,
                _ => crate::constants::SCREEN_STATE_OFF,
            };
            self.inner.apply_screen_state(new_state, dbg);
            self.inner.store.set(display, feature, &Value::Int(val));
            return Ok(0);
        }

        if feature == feature::POWER || feature == feature::CLOSE_BL_FLAG {
            if val == 1 || val == 2 {
                self.inner.apply_screen_state(crate::constants::SCREEN_STATE_ON, dbg);
            } else if !self.inner.is_doze_or_aod() {
                self.inner.apply_screen_state(crate::constants::SCREEN_STATE_OFF, dbg);
            }
            self.inner.store.set(display, feature, &Value::Int(val));
            return Ok(0);
        }

        if feature == feature::AOD {
            // AOD mode / doze brightness parameter
            self.inner.store.set(display, feature, &Value::Int(val));
            if self.inner.is_doze_or_aod() {
                self.inner.write_sysfs(self.inner.doze_level(), dbg);
            }
            return Ok(0);
        }

        if feature == feature::PANEL_BLANK {
            // If the screen is dozing (AOD), refuse blanking requests to prevent blinking
            if val == 1 && self.inner.is_doze_or_aod() {
                if dbg {
                    log_d("[PanelService] PANEL_BLANK refused because display is in DOZE/AOD");
                }
                return Ok(0);
            }
            if val == 1 {
                self.inner.apply_screen_state(crate::constants::SCREEN_STATE_OFF, dbg);
            } else if val == 0 {
                self.inner.apply_screen_state(crate::constants::SCREEN_STATE_ON, dbg);
            }
            self.inner.store.set(display, feature, &Value::Int(val));
            return Ok(0);
        }

        let value = if feature_values.len() == 1 {
            Value::Int(feature_values[0])
        } else {
            Value::Ints(feature_values.to_vec())
        };

        self.inner.store.set(display, feature, &value);
        Ok(0)
    }

    fn r#getDisplayPanelInfo(
        &self,
        feature_id: i32,
        panel_info: &mut Vec<String>,
    ) -> BinderResult<i32> {
        self.inner
            .hook_signal
            .offer_caller(rsbinder::get_calling_uid(), rsbinder::get_calling_pid() as i32);
        let (display, feature) = split_feature_id(feature_id);
        let mut info = self.inner.store.info(display, feature).unwrap_or_default();
        if info.is_empty() {
            info = default_panel_info(feature);
        }
        *panel_info = info;
        Ok(0)
    }
}

fn default_panel_info(feature: i32) -> Vec<String> {
    match feature {
        feature::PANEL_INFO_MANUFACTURER => vec!["OnePlus".to_string()],
        feature::PANEL_INFO_PRODUCTION => vec!["2024".to_string()],
        feature::PANEL_INFO_DEV_INFO => vec!["CPH2493".to_string()],
        feature::PANEL_INFO_DMR => vec![String::new()],
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::OpenOptions;
    use std::os::unix::io::AsRawFd;

    fn test_service(hw_min: i32, hw_max: i32) -> (PanelService, Arc<Inner>) {
        let range = Arc::new(RwLock::new(BrightnessRange::new(222, 8191)));
        PanelService::new(
            hw_min,
            hw_max,
            range,
            None,
            crate::paths::bright_path().to_string(),
        )
    }

    #[test]
    fn get_max_brightness_returns_hw_max() {
        let (service, _inner) = test_service(1, 511);

        let mut values = vec![0i32; 1];
        assert_eq!(
            service.r#getDisplayPanelFeatureValue(feature::MAX_BRIGHTNESS, &mut values).unwrap(),
            0
        );
        assert_eq!(values, vec![511]);
    }

    #[test]
    fn get_panel_id_returns_5_slots() {
        let (service, _inner) = test_service(1, 511);

        let mut values = vec![0i32; 5];
        assert_eq!(
            service.r#getDisplayPanelFeatureValue(feature::PANEL_ID, &mut values).unwrap(),
            0
        );
        assert_eq!(values.len(), 5);
        assert_eq!(values, vec![0, 0, 0, 0, 0]);
    }

    #[test]
    fn set_o_brightness_updates_store() {
        let (service, inner) = test_service(1, 511);

        assert_eq!(
            service.r#setDisplayPanelFeatureValue(feature::O_BRIGHTNESS, &[4000]).unwrap(),
            0
        );
        assert_eq!(inner.last_raw_val.load(Ordering::SeqCst), 4000);

        let mut values = vec![0i32; 1];
        assert_eq!(
            service.r#getDisplayPanelFeatureValue(feature::O_BRIGHTNESS, &mut values).unwrap(),
            0
        );
        assert_eq!(values, vec![4000]);
    }

    #[test]
    fn test_scaling_math() {
        assert_eq!(scale_brightness_curved(222, 1, 511, 222, 8191), 1);
        assert_eq!(scale_brightness_curved(8191, 1, 511, 222, 8191), 511);
        let mid = scale_brightness_curved(4000, 1, 511, 222, 8191);
        assert!(mid > 200 && mid < 260);
    }

    #[test]
    fn scaling_floor_follows_hw_min() {
        // hw_min is the panel's own floor, used as-is
        assert_eq!(scale_brightness_curved(222, 1, 511, 222, 8191), 1);
        assert_eq!(scale_brightness_curved(222, 10, 511, 222, 8191), 10);
        assert_eq!(scale_brightness_curved(222, 50, 4096, 222, 8191), 50);
    }

    #[test]
    fn state_change_writes_intermediate_level_first() {
        // The intermediate level goes first, then the target.
        let (_service, inner) = test_service(1, 511);
        assert_eq!(
            inner.state_change_levels(5),
            [10, 5]
        );
        let (_service_4096, inner_4096) = test_service(1, 4096);
        assert_eq!(
            inner_4096.state_change_levels(40),
            [80, 40]
        );
        // The intermediate is above the floor, so it is a level the panel lights at.
        assert!(crate::scaling::compute_state_change_level(1, 511) > 1);
        assert!(crate::scaling::compute_state_change_level(1, 4096) > 1);
        // The intermediate never dips below the panel's own minimum.
        assert_eq!(crate::scaling::compute_state_change_level(15, 511), 15);
    }

    #[test]
    fn screen_state_off_drops_brightness_and_on_restores_it() {
        let (service, inner) = test_service(1, 511);

        // A brightness request while the screen is on is stored.
        service
            .r#setDisplayPanelFeatureValue(feature::O_BRIGHTNESS, &[4000])
            .unwrap();
        assert_eq!(inner.last_raw_val.load(Ordering::SeqCst), 4000);

        // Going off must not leave the panel holding that brightness.
        inner.apply_screen_state(crate::constants::SCREEN_STATE_OFF, false);
        assert!(inner.is_screen_off());

        // Coming back on restores the requested brightness.
        inner.apply_screen_state(crate::constants::SCREEN_STATE_ON, false);
        assert!(!inner.is_screen_off());
        assert_eq!(inner.last_raw_val.load(Ordering::SeqCst), 4000);
    }

    #[test]
    fn doze_keeps_the_panel_lit() {
        let (_service, inner) = test_service(1, 511);
        inner.apply_screen_state(crate::constants::SCREEN_STATE_DOZE, false);
        assert!(!inner.is_screen_off());
    }

    #[test]
    fn fp_features_are_dropped_with_unknown_transaction() {
        let (service, _inner) = test_service(1, 511);

        let mut values = vec![0i32; 1];
        assert!(service
            .r#getDisplayPanelFeatureValue(feature::FP_TYPE, &mut values)
            .is_err());
        assert!(service
            .r#getDisplayPanelFeatureValue(feature::FP_PRESS, &mut values)
            .is_err());
        assert!(service
            .r#getDisplayPanelFeatureValue(feature::DIMLAY_HBM, &mut values)
            .is_err());
        assert!(service
            .r#setDisplayPanelFeatureValue(feature::FP_PRESS, &[1])
            .is_err());
        assert!(service
            .r#setDisplayPanelFeatureValue(feature::DIMLAY_HBM, &[1])
            .is_err());
    }

    #[test]
    fn power_status_wakefulness_doze_handling() {
        let (service, inner) = test_service(1, 511);

        // Wakefulness 3 = DOZING -> should enter DOZE (always AOD; defaults to hw_min)
        service
            .r#setDisplayPanelFeatureValue(feature::POWER_STATUS, &[3])
            .unwrap();
        assert_eq!(inner.screen_state.load(Ordering::SeqCst), crate::constants::SCREEN_STATE_DOZE);
        assert!(!inner.is_screen_off());
        assert!(inner.is_doze_or_aod());
        assert_eq!(inner.off_level(), 1);

        // Wakefulness 1 = AWAKE -> should restore ON
        service
            .r#setDisplayPanelFeatureValue(feature::POWER_STATUS, &[1])
            .unwrap();
        assert_eq!(inner.screen_state.load(Ordering::SeqCst), crate::constants::SCREEN_STATE_ON);
        assert!(!inner.is_screen_off());
        assert!(!inner.is_doze_or_aod());

        // Wakefulness 0 = ASLEEP -> should enter OFF
        service
            .r#setDisplayPanelFeatureValue(feature::POWER_STATUS, &[0])
            .unwrap();
        assert_eq!(inner.screen_state.load(Ordering::SeqCst), crate::constants::SCREEN_STATE_OFF);
        assert!(inner.is_screen_off());
        assert_eq!(inner.off_level(), 0);
    }

    #[test]
    fn aod_feature_returns_valid_nit() {
        let (service, _inner) = test_service(1, 511);

        let mut values = vec![0i32; 1];
        // Before any set, AOD should return default (1) rather than failing
        assert_eq!(service.r#getDisplayPanelFeatureValue(feature::AOD, &mut values).unwrap(), 0);
        assert_eq!(values, vec![1]);

        // After setting to 0, should return 0
        service.r#setDisplayPanelFeatureValue(feature::AOD, &[0]).unwrap();
        assert_eq!(service.r#getDisplayPanelFeatureValue(feature::AOD, &mut values).unwrap(), 0);
        assert_eq!(values, vec![0]);
    }

    #[test]
    fn panel_blank_refused_during_doze() {
        let (service, inner) = test_service(1, 511);

        // Put screen in DOZE
        inner.apply_screen_state(crate::constants::SCREEN_STATE_DOZE, false);
        assert!(inner.is_doze_or_aod());

        // Blanking request should be refused
        assert_eq!(
            service
                .r#setDisplayPanelFeatureValue(feature::PANEL_BLANK, &[1])
                .unwrap(),
            0
        );
        assert_eq!(inner.screen_state.load(Ordering::SeqCst), crate::constants::SCREEN_STATE_DOZE);
        assert!(inner.is_doze_or_aod());
        assert!(!inner.is_screen_off());

        // If not in doze, blanking is accepted
        inner.apply_screen_state(crate::constants::SCREEN_STATE_ON, false);
        assert!(!inner.is_doze_or_aod());
        assert_eq!(
            service
                .r#setDisplayPanelFeatureValue(feature::PANEL_BLANK, &[1])
                .unwrap(),
            0
        );
        assert_eq!(inner.screen_state.load(Ordering::SeqCst), crate::constants::SCREEN_STATE_OFF);
        assert!(inner.is_screen_off());
    }

    #[test]
    fn doze_suspend_coerced_to_doze() {
        let (_service, inner) = test_service(1, 511);

        inner.apply_screen_state(crate::constants::SCREEN_STATE_DOZE_SUSPEND, false);
        assert_eq!(inner.screen_state.load(Ordering::SeqCst), crate::constants::SCREEN_STATE_DOZE);
        assert!(inner.is_doze_or_aod());
        assert_eq!(inner.off_level(), 1);
    }

    #[test]
    fn hook_signal_ignores_non_system_uid_and_self_pid() {
        let signal = HookSignal::new();
        signal.offer_caller(0, 1234);
        signal.offer_caller(1000, std::process::id() as i32);
        assert_eq!(signal.current_pid(), 0);
    }

    #[test]
    fn inner_hw_bounds_update_atomically() {
        let (service, inner) = test_service(1, 511);
        inner.update_hw_bounds(10, 4095);
        assert_eq!(inner.hw_min(), 10);
        assert_eq!(inner.hw_max(), 4095);

        let mut values = vec![0i32; 1];
        assert_eq!(
            service.r#getDisplayPanelFeatureValue(feature::MAX_BRIGHTNESS, &mut values).unwrap(),
            0
        );
        assert_eq!(values, vec![4095]);
    }

    #[test]
    fn display_state_off_is_not_doze_and_always_zero() {
        let (_service, inner) = test_service(10, 511);

        // Android Display.STATE_OFF == 1
        assert_eq!(crate::constants::SCREEN_STATE_OFF, 1);
        inner.apply_screen_state(crate::constants::SCREEN_STATE_OFF, false);
        assert!(inner.is_screen_off());
        assert!(!inner.is_doze_or_aod());
        assert_eq!(inner.off_level(), BRIGHTNESS_OFF);
    }

    #[test]
    fn resolve_doze_level_always_aod_with_hw_min_fallback() {
        let (service, inner) = test_service(10, 511);

        // No specific brightness or non-positive -> falls back to hw_min (which may be > 1)
        assert_eq!(inner.resolve_doze_level(None), 10);
        assert_eq!(inner.resolve_doze_level(Some(0)), 10);
        assert_eq!(inner.resolve_doze_level(Some(-5)), 10);

        // Positive override -> clamped to 1..=hw_max
        assert_eq!(inner.resolve_doze_level(Some(1)), 1);
        assert_eq!(inner.resolve_doze_level(Some(40)), 40);
        assert_eq!(inner.resolve_doze_level(Some(999)), 511);

        // hw_min == 0 still clamps to at least 1 in DOZE
        inner.update_hw_bounds(0, 511);
        assert_eq!(inner.resolve_doze_level(None), 1);
        inner.update_hw_bounds(10, 511);

        // STATE_DOZE is always AOD, even if feature::AOD == 0
        service.r#setDisplayPanelFeatureValue(feature::AOD, &[0]).unwrap();
        assert!(!inner.is_aod_enabled());
        assert_eq!(inner.doze_level(), 10);
    }

    #[test]
    fn resolve_screen_off_level_requires_aod_enabled_and_specific_brightness() {
        let (_service, inner) = test_service(10, 511);

        // AOD disabled -> always 0, even with specific brightness set
        assert_eq!(inner.resolve_screen_off_level(false, None), BRIGHTNESS_OFF);
        assert_eq!(inner.resolve_screen_off_level(false, Some(40)), BRIGHTNESS_OFF);

        // AOD enabled, but no positive specific brightness -> 0
        assert_eq!(inner.resolve_screen_off_level(true, None), BRIGHTNESS_OFF);
        assert_eq!(inner.resolve_screen_off_level(true, Some(0)), BRIGHTNESS_OFF);
        assert_eq!(inner.resolve_screen_off_level(true, Some(-5)), BRIGHTNESS_OFF);

        // AOD enabled + positive specific brightness -> clamped to 1..=hw_max
        assert_eq!(inner.resolve_screen_off_level(true, Some(1)), 1);
        assert_eq!(inner.resolve_screen_off_level(true, Some(40)), 40);
        assert_eq!(inner.resolve_screen_off_level(true, Some(999)), 511);
    }

    #[test]
    fn enforce_doze_brightness_uses_discovered_bright_node() {
        let tmp_path = std::env::temp_dir().join(format!(
            "obright_test_node_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::write(&tmp_path, "123\n").unwrap();
        let file = OpenOptions::new().read(true).write(true).open(&tmp_path).unwrap();
        let fd = file.as_raw_fd();

        let range = Arc::new(RwLock::new(BrightnessRange::new(222, 8191)));
        let (_service, inner) = PanelService::new(
            10,
            511,
            range,
            Some(fd),
            tmp_path.to_string_lossy().into_owned(),
        );

        // In SCREEN_STATE_OFF, enforce_doze_brightness does nothing
        inner.apply_screen_state(crate::constants::SCREEN_STATE_OFF, false);
        std::fs::write(&tmp_path, "123\n").unwrap();
        inner.enforce_doze_brightness(false);
        assert_eq!(crate::utils::read_file_int(tmp_path.to_str().unwrap()), Some(123));

        // In SCREEN_STATE_DOZE, enforce_doze_brightness reads tmp_path and enforces doze_level() (hw_min = 10)
        inner.apply_screen_state(crate::constants::SCREEN_STATE_DOZE, false);
        std::fs::write(&tmp_path, "123\n").unwrap();
        inner.enforce_doze_brightness(false);
        assert_eq!(crate::utils::read_file_int(tmp_path.to_str().unwrap()), Some(10));

        drop(file);
        let _ = std::fs::remove_file(&tmp_path);
    }
}
