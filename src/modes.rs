use std::fs::OpenOptions;
use std::os::unix::io::AsRawFd;
use std::sync::{Arc, RwLock};

use crate::constants::SERVICE_NAME;
use crate::logging::{log_d, log_e};
use crate::paths::bright_path;
use crate::properties::{get_prop, read_debug_enabled, read_override_min_float};
use crate::range::BrightnessRange;
use crate::service::PanelService;
use crate::state::ensure_addon_dir;
use crate::utils::{get_max_brightness, get_min_brightness};

// debug check
pub fn dbg_on() -> bool {
    read_debug_enabled()
}

// main runner
pub fn run() {
    let dbg = dbg_on();
    // Diagnostic modes are dev-only: the argument alone must not trigger them
    // on a production device.
    if dbg && std::env::args().any(|a| a == "--selftest") {
        match crate::selftest::run() {
            Ok(r) => log_d(&format!(
                "[HwcSelftest] page={:#x} state={:#x} support_ret={} support={} set_ret={} set_val={} node_set={} off_ret={} node_off={} write_ret={}",
                r.page, r.state_page, r.support_result, r.support_flag, r.set_result, r.set_value,
                r.node_after_set, r.off_result, r.node_after_off, r.write_result
            )),
            Err(e) => log_e(&format!("[HwcSelftest] failed: {}", e)),
        }
        return;
    }

    if dbg && std::env::args().any(|a| a == "--gui-hook") {
        match crate::gui_hook::install() {
            Ok(report) => log_d(&format!(
                "[GuiHook] installed: pid={} page={:#x} fd={} range={}..{}",
                report.pid, report.page, report.led_fd, report.min_bri, report.max_bri
            )),
            Err(e) => log_e(&format!("[GuiHook] install failed: {}", e)),
        }
        return;
    }

    if dbg && std::env::args().any(|a| a == "--hook-only") {
        let res = crate::gui_hook::install().or_else(|_| crate::hwc_hook::install());
        match res {
            Ok(report) => log_d(&format!(
                "[Hook] installed: pid={} page={:#x} fd={} range={}..{}",
                report.pid, report.page, report.led_fd, report.min_bri, report.max_bri
            )),
            Err(e) => log_e(&format!("[Hook] install failed: {}", e)),
        }
        return;
    }

    log_d("[DisplayAdaptor] Starting vendor.oplus.hardware.displaypanelfeature-service AIDL HAL...");

    ensure_addon_dir();

    if let Err(err) = rsbinder::ProcessState::init_default() {
        log_e(&format!("[DisplayAdaptor] Failed to init ProcessState: {}", err));
        std::process::exit(1);
    }
    rsbinder::ProcessState::start_thread_pool();

    let (hw_min, hw_max, bright_node) = match crate::hwc_hook::discover_backlight() {
        Ok(bl) => (bl.min, bl.max, bl.node),
        Err(_) => (
            get_min_brightness(dbg),
            get_max_brightness(dbg),
            bright_path().to_string(),
        ),
    };
    if dbg {
        log_d(&format!(
            "[DisplayAdaptor] Detected hardware brightness limits: min={}, max={}, node={}",
            hw_min, hw_max, bright_node
        ));
    }

    let mut range = BrightnessRange::init();
    range.refresh_range();
    if dbg {
        log_d(&format!(
            "[DisplayAdaptor] Initialized input range: min={}, max={}",
            range.min, range.max
        ));
    }
    let range_arc = Arc::new(RwLock::new(range));

    let file_fd = match OpenOptions::new().write(true).open(&bright_node) {
        Ok(file) => {
            let fd = file.as_raw_fd();
            std::mem::forget(file);
            Some(fd)
        }
        Err(e) => {
            log_e(&format!(
                "[DisplayAdaptor] Could not open sysfs brightness file {}: {}",
                bright_node,
                e
            ));
            None
        }
    };

    let (service, inner) = PanelService::new(
        hw_min,
        hw_max,
        Arc::clone(&range_arc),
        file_fd,
        bright_node,
    );

    if let Err(err) = service.register() {
        log_e(&format!(
            "[DisplayAdaptor] Failed to register service {}: {:?}",
            SERVICE_NAME, err
        ));
        std::process::exit(1);
    }
    log_d(&format!("[DisplayAdaptor] Registered {}", SERVICE_NAME));

    // Keep the configured doze/AOD backlight level stable. A single write at
    // the state transition can be overwritten by a later DisplayPowerController
    // brightness update, so re-apply at a low frequency only while dozing.
    let doze_inner = Arc::clone(&inner);
    std::thread::spawn(move || loop {
        std::thread::sleep(std::time::Duration::from_millis(100));
        doze_inner.enforce_doze_brightness(dbg);
    });


    // Inject brightness interceptor into system_server (libgui.so) without scanning /proc
    // during early HAL startup. system_server's PID is captured from Binder IPC first, with
    // a capped post-boot fallback only if no Binder call arrives.
    std::thread::spawn(move || {
        let mut installed_pid = 0;
        let mut applied_bounds = (hw_min, hw_max);
        let mut applied_min_float_bits = read_override_min_float().unwrap_or(0.0).to_bits();
        let mut consecutive_failures = 0u32;
        let mut fallback_scans = 0u32;

        loop {
            if installed_pid > 0 {
                let alive = std::fs::read_to_string(format!("/proc/{}/status", installed_pid))
                    .map(|s| !s.contains("State:\tZ"))
                    .unwrap_or(false);
                if !alive {
                    inner.hook_signal.clear_pid_if(installed_pid);
                    installed_pid = 0;
                    consecutive_failures = 0;
                    continue;
                }

                let cur_min_float_bits = read_override_min_float().unwrap_or(0.0).to_bits();
                if let Ok(bl) = crate::hwc_hook::discover_backlight() {
                    if (bl.min, bl.max) != applied_bounds
                        || cur_min_float_bits != applied_min_float_bits
                    {
                        inner.update_hw_bounds(bl.min, bl.max);
                        if let Ok(report) = crate::gui_hook::install_for_pid(installed_pid) {
                            applied_bounds = (report.min_bri, report.max_bri);
                            applied_min_float_bits = cur_min_float_bits;
                        }
                    }
                }
                std::thread::sleep(std::time::Duration::from_secs(2));
                continue;
            }

            let candidate_pid = inner.hook_signal.wait_timeout(std::time::Duration::from_secs(2));
            if candidate_pid > 0 {
                match crate::gui_hook::install_for_pid(candidate_pid) {
                    Ok(report) => {
                        log_d(&format!(
                            "[Hook] installed: pid={} page={:#x} fd={} range={}..{}",
                            report.pid, report.page, report.led_fd, report.min_bri, report.max_bri
                        ));
                        inner.update_hw_bounds(report.min_bri, report.max_bri);
                        installed_pid = report.pid;
                        applied_bounds = (report.min_bri, report.max_bri);
                        applied_min_float_bits = read_override_min_float().unwrap_or(0.0).to_bits();
                        consecutive_failures = 0;
                    }
                    Err(e) => {
                        consecutive_failures = consecutive_failures.saturating_add(1);
                        log_e(&format!("[Hook] install failed: {}", e));
                        if !crate::gui_hook::is_system_server_pid(candidate_pid) {
                            inner.hook_signal.clear_pid_if(candidate_pid);
                        }
                        let delay_secs = (1u64 << consecutive_failures.min(6)).min(60);
                        std::thread::sleep(std::time::Duration::from_secs(delay_secs));
                    }
                }
                continue;
            }

            if get_prop("sys.boot_completed").as_deref() == Some("1") && fallback_scans < 3 {
                fallback_scans += 1;
                match crate::gui_hook::install() {
                    Ok(report) => {
                        log_d(&format!(
                            "[Hook] installed (post-boot fallback): pid={} page={:#x} fd={} range={}..{}",
                            report.pid, report.page, report.led_fd, report.min_bri, report.max_bri
                        ));
                        inner.update_hw_bounds(report.min_bri, report.max_bri);
                        installed_pid = report.pid;
                        applied_bounds = (report.min_bri, report.max_bri);
                        applied_min_float_bits = read_override_min_float().unwrap_or(0.0).to_bits();
                        consecutive_failures = 0;
                    }
                    Err(e) => {
                        log_e(&format!("[Hook] fallback install failed: {}", e));
                        std::thread::sleep(std::time::Duration::from_secs(5 * fallback_scans as u64));
                    }
                }
            }
        }
    });

    if let Err(err) = rsbinder::ProcessState::join_thread_pool() {
        log_e(&format!("[DisplayAdaptor] Binder thread pool exited: {:?}", err));
        std::process::exit(1);
    }
}
