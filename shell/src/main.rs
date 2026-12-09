//! Ruelle OS on-device framebuffer shell (`ruelle-shell`).
//!
//! Runs directly on Kobo Linux (`/dev/fb0` + `/dev/input/event*` + frontlight
//! sysfs) with zero network access — all sync & pairing is delegated to
//! `ruelled` over a local Unix domain socket (`/tmp/ruelled.sock`).

use ruelle_core::{AppState, Screen};
use ruelle_platform::kobo::{detect, KoboControls, KoboDisplay, KoboInput};
use ruelle_platform::{
    DeviceProfile, Display, DisplaySpec, HardwareButton, HardwareControls, InputEvent, Rect,
    RefreshMode,
};
use ruelle_protocol::{DaemonRequest, DaemonResponse, SyncReason};
use ruelle_shell::{FontPack, Shell, ShellSignal};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

struct HeadlessBuffer {
    spec: DisplaySpec,
    pixels: Vec<u8>,
    flushes: usize,
}

impl HeadlessBuffer {
    fn new(profile: DeviceProfile) -> Self {
        let spec = profile.spec();
        Self {
            spec,
            pixels: vec![255; (spec.width * spec.height * 4) as usize],
            flushes: 0,
        }
    }
}

impl Display for HeadlessBuffer {
    fn spec(&self) -> DisplaySpec {
        self.spec
    }

    fn pixels_mut(&mut self) -> &mut [u8] {
        &mut self.pixels
    }

    fn flush(&mut self, _rect: Rect, _mode: RefreshMode) {
        self.flushes += 1;
    }
}

fn send_daemon_ipc(socket: &PathBuf, req: &DaemonRequest) -> Result<DaemonResponse, String> {
    let mut stream =
        UnixStream::connect(socket).map_err(|e| format!("ruelled unreachable: {e}"))?;
    let encoded = serde_json::to_string(req).map_err(|e| format!("encode error: {e}"))?;
    stream
        .write_all(encoded.as_bytes())
        .map_err(|e| format!("write error: {e}"))?;
    stream
        .write_all(b"\n")
        .map_err(|e| format!("write newline error: {e}"))?;
    stream.flush().map_err(|e| format!("flush error: {e}"))?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .map_err(|e| format!("read error: {e}"))?;
    serde_json::from_str(line.trim()).map_err(|e| format!("decode error: {e}"))
}

/// Exit code that asks `ruelle-boot.sh` to stop services, sync, and restart
/// the Kobo. BusyBox init ignores `reboot` while rcS still runs Ruelle, so the
/// boot shim performs the restart itself (stock rcS then installs any
/// `.kobo/KoboRoot.tgz` update, exactly as after a Nickel USB session).
const EXIT_RESTART: i32 = 3;
const KOBO_UPDATE_PACKAGE: &str = "/mnt/onboard/.kobo/KoboRoot.tgz";

enum KoboExit {
    /// Return to the boot shim (Return to Kobo Nickel).
    Normal,
    /// Restart the device (e.g. to install a KoboRoot.tgz update).
    Restart,
}

fn run_kobo_loop(db_path: PathBuf, socket_path: PathBuf) -> Result<KoboExit, String> {
    let info = detect()
        .ok_or_else(|| "no Kobo hardware detected at /mnt/onboard/.kobo/version".to_string())?;
    eprintln!(
        "ruelle-shell: detected {} (id={}, codename={}, epdc={:?}, {}x{}, color={})",
        info.model_name,
        info.model_id,
        info.codename,
        info.epdc,
        info.display.width,
        info.display.height,
        info.is_kaleido3
    );

    let mut display = KoboDisplay::open(&info, "/dev/fb0")
        .map_err(|e| format!("failed opening /dev/fb0: {e}"))?;
    let mut input = KoboInput::open_all(
        info.touch_transform,
        display.spec().width,
        display.spec().height,
    )
    .map_err(|e| format!("failed opening /dev/input/event*: {e}"))?;
    let mut controls = KoboControls::from_info(&info);

    let fonts = FontPack::load_default()?;
    let mut state = AppState::open(&db_path, display.spec().width, display.spec().height)
        .map_err(|e| format!("failed opening store {}: {e}", db_path.display()))?;
    state.device_name = info.model_name.clone();
    state.battery_percent = controls.battery_percent();
    controls.set_frontlight(state.frontlight_percent, state.warmth_percent);

    let mut shell = Shell::new(state, fonts);
    shell.render(&mut display, RefreshMode::Full);

    // On first launch with an empty library, ask ruelled to index any existing
    // sideloaded EPUB/PDF books in /mnt/onboard/Books/ after the initial frame
    // is already visible on screen.
    if shell.state.books.is_empty() {
        for _ in 0..8 {
            if send_daemon_ipc(&socket_path, &DaemonRequest::ReindexBooks).is_ok() {
                if shell.state.reload_from_store().is_ok() && !shell.state.books.is_empty() {
                    if shell.state.screen == Screen::FirstRun {
                        shell.state.screen = Screen::Library;
                    }
                    shell.render(&mut display, RefreshMode::Full);
                }
                break;
            }
            thread::sleep(Duration::from_millis(250));
        }
    }

    loop {
        let events = input.poll_events();
        for ev in events {
            match ev {
                InputEvent::CoverClosed | InputEvent::ButtonPress(HardwareButton::Power) => {
                    if shell.state.auto_sync_progress && shell.state.nostos_connected {
                        let _ = send_daemon_ipc(
                            &socket_path,
                            &DaemonRequest::SyncNow {
                                reason: SyncReason::PreSleep,
                            },
                        );
                    }
                    let _ = shell.state.store.checkpoint_and_integrity_check();
                    shell.render_sleep_screen(&mut display);
                    controls.suspend();
                    // Woke up from suspend-to-RAM: refresh battery & redraw active screen
                    shell.state.battery_percent = controls.battery_percent();
                    shell.render(&mut display, RefreshMode::Full);
                }
                other => {
                    if shell.handle_input(other, &mut display) {
                        for sig in shell.take_signals() {
                            match sig {
                                ShellSignal::FrontlightChanged { brightness, warmth } => {
                                    controls.set_frontlight(brightness, warmth);
                                }
                                ShellSignal::RequestSync => {
                                    match send_daemon_ipc(
                                        &socket_path,
                                        &DaemonRequest::SyncNow {
                                            reason: SyncReason::Manual,
                                        },
                                    ) {
                                        Ok(DaemonResponse::Ok {
                                            sync: Some(summary),
                                            message,
                                            ..
                                        }) => {
                                            shell.state.sync_steps = summary.steps;
                                            let _ = shell.state.reload_from_store();
                                            shell.state.last_sync_label = "Just now".into();
                                            shell.state.set_status(message);
                                        }
                                        Ok(DaemonResponse::Ok { message, .. }) => {
                                            let _ = shell.state.reload_from_store();
                                            shell.state.set_status(message);
                                        }
                                        Ok(DaemonResponse::Error { message }) => {
                                            shell
                                                .state
                                                .set_status(format!("Sync failed: {message}"));
                                        }
                                        Err(e) => {
                                            shell.state.set_status(format!("Sync error: {e}"));
                                        }
                                    }
                                    shell.render(&mut display, RefreshMode::Partial);
                                }
                                ShellSignal::RequestStartPair {
                                    server_url,
                                    device_name,
                                } => {
                                    match send_daemon_ipc(
                                        &socket_path,
                                        &DaemonRequest::StartPair {
                                            server_url,
                                            device_name,
                                        },
                                    ) {
                                        Ok(DaemonResponse::Ok {
                                            pair: Some(pair), ..
                                        }) => {
                                            shell.state.pair_code = Some(pair.code);
                                            shell.state.pair_id = Some(pair.pair_id);
                                            shell.state.pair_status =
                                                Some("Waiting for approval in Nostos…".into());
                                            shell.state.clear_status();
                                        }
                                        Ok(DaemonResponse::Error { message }) => {
                                            shell.state.pair_status = Some(message.clone());
                                            shell
                                                .state
                                                .set_status(format!("Pairing failed: {message}"));
                                        }
                                        Ok(_) => {
                                            shell.state.pair_status =
                                                Some("Unexpected daemon response".into());
                                        }
                                        Err(e) => {
                                            shell.state.pair_status = Some(e.clone());
                                            shell.state.set_status(e);
                                        }
                                    }
                                    shell.render(&mut display, RefreshMode::Partial);
                                }
                                ShellSignal::RequestPollPair {
                                    server_url,
                                    pair_id,
                                } => {
                                    match send_daemon_ipc(
                                        &socket_path,
                                        &DaemonRequest::PollPair {
                                            server_url,
                                            pair_id,
                                        },
                                    ) {
                                        Ok(DaemonResponse::Ok {
                                            pair_poll: Some(poll),
                                            ..
                                        }) => {
                                            if poll.status == "approved" {
                                                let _ = shell.state.reload_from_store();
                                                shell.state.nostos_connected = true;
                                                shell.state.pair_code = None;
                                                shell.state.pair_id = None;
                                                shell.state.pair_status = None;
                                                shell.state.screen = Screen::Sync;
                                                shell.state.set_status(
                                                    "Paired with Nostos! Tap Sync Now to download your books & Topics.",
                                                );
                                            } else {
                                                shell.state.pair_status = Some(format!(
                                                    "Status: {} — tap Check Approval once approved",
                                                    poll.status
                                                ));
                                                shell.state.clear_status();
                                            }
                                        }
                                        Ok(DaemonResponse::Error { message }) => {
                                            shell.state.pair_status = Some(message.clone());
                                            shell.state.set_status(format!(
                                                "Pair check failed: {message}"
                                            ));
                                        }
                                        Ok(_) => {}
                                        Err(e) => {
                                            shell.state.pair_status = Some(e.clone());
                                            shell.state.set_status(e);
                                        }
                                    }
                                    shell.render(&mut display, RefreshMode::Partial);
                                }
                                ShellSignal::RequestUnpair => {
                                    match send_daemon_ipc(&socket_path, &DaemonRequest::Unpair) {
                                        Ok(DaemonResponse::Ok { message, .. }) => {
                                            let _ = shell.state.reload_from_store();
                                            shell.state.set_status(message);
                                        }
                                        Ok(DaemonResponse::Error { message }) => {
                                            shell
                                                .state
                                                .set_status(format!("Unpair failed: {message}"));
                                        }
                                        Err(e) => shell.state.set_status(e),
                                    }
                                    shell.render(&mut display, RefreshMode::Partial);
                                }
                                ShellSignal::RequestUsbConnect => {
                                    shell.render_usb_screen(&mut display);
                                    if let Err(e) = shell.state.store.detach_for_usb() {
                                        eprintln!(
                                            "ruelle-shell: warning detaching store for USB: {e}"
                                        );
                                    }
                                    let usb_res =
                                        send_daemon_ipc(&socket_path, &DaemonRequest::UsbConnect);
                                    let mut reattached = false;
                                    for _ in 0..15 {
                                        if shell.state.store.reattach_after_usb().is_ok() {
                                            reattached = true;
                                            break;
                                        }
                                        thread::sleep(Duration::from_millis(200));
                                    }
                                    if !reattached {
                                        eprintln!(
                                            "ruelle-shell: failed to reattach store after USB"
                                        );
                                    }
                                    match usb_res {
                                        Ok(DaemonResponse::Ok { message, .. }) => {
                                            let _ = shell.state.reload_from_store();
                                            shell.state.set_status(message);
                                        }
                                        Ok(DaemonResponse::Error { message }) => {
                                            let _ = shell.state.reload_from_store();
                                            shell.state.set_status(format!("USB error: {message}"));
                                        }
                                        Err(e) => {
                                            let _ = shell.state.reload_from_store();
                                            shell.state.set_status(e);
                                        }
                                    }
                                    if Path::new(KOBO_UPDATE_PACKAGE).is_file() {
                                        shell.state.set_status(
                                            "Kobo update found — restarting to install…",
                                        );
                                        shell.render(&mut display, RefreshMode::Full);
                                        return Ok(KoboExit::Restart);
                                    }
                                    shell.render(&mut display, RefreshMode::Full);
                                }
                                ShellSignal::RequestWifiListSaved => {
                                    match send_daemon_ipc(
                                        &socket_path,
                                        &DaemonRequest::WifiListSaved,
                                    ) {
                                        Ok(DaemonResponse::Ok {
                                            wifi_networks,
                                            message,
                                            ..
                                        }) => {
                                            shell.state.wifi_networks = wifi_networks;
                                            if shell.state.wifi_ssid_draft.is_empty() {
                                                if let Some(first) =
                                                    shell.state.wifi_networks.first()
                                                {
                                                    shell.state.wifi_ssid_draft =
                                                        first.ssid.clone();
                                                }
                                            }
                                            shell.state.wifi_status = Some(message);
                                        }
                                        Ok(DaemonResponse::Error { message }) => {
                                            shell.state.wifi_status = Some(message);
                                        }
                                        Err(e) => {
                                            shell.state.wifi_status = Some(e);
                                        }
                                    }
                                    shell.render(&mut display, RefreshMode::Partial);
                                }
                                ShellSignal::RequestWifiScan => {
                                    match send_daemon_ipc(&socket_path, &DaemonRequest::WifiScan) {
                                        Ok(DaemonResponse::Ok {
                                            wifi_networks,
                                            message,
                                            ..
                                        }) => {
                                            shell.state.wifi_networks = wifi_networks;
                                            shell.state.wifi_status = Some(message);
                                        }
                                        Ok(DaemonResponse::Error { message }) => {
                                            shell.state.wifi_status =
                                                Some(format!("Scan failed: {message}"));
                                        }
                                        Err(e) => {
                                            shell.state.wifi_status =
                                                Some(format!("Scan error: {e}"));
                                        }
                                    }
                                    shell.render(&mut display, RefreshMode::Partial);
                                }
                                ShellSignal::RequestWifiConnect { ssid, password } => {
                                    match send_daemon_ipc(
                                        &socket_path,
                                        &DaemonRequest::WifiConnect { ssid, password },
                                    ) {
                                        Ok(DaemonResponse::Ok {
                                            wifi_networks,
                                            message,
                                            ..
                                        }) => {
                                            if !wifi_networks.is_empty() {
                                                shell.state.wifi_networks = wifi_networks;
                                            }
                                            shell.state.wifi_password_draft.clear();
                                            shell.state.wifi_status = Some(message.clone());
                                            shell.state.set_status(message);
                                        }
                                        Ok(DaemonResponse::Error { message }) => {
                                            shell.state.wifi_status =
                                                Some(format!("Wi-Fi failed: {message}"));
                                            shell
                                                .state
                                                .set_status(format!("Wi-Fi failed: {message}"));
                                        }
                                        Err(e) => {
                                            shell.state.wifi_status =
                                                Some(format!("Wi-Fi error: {e}"));
                                            shell.state.set_status(e);
                                        }
                                    }
                                    shell.render(&mut display, RefreshMode::Partial);
                                }
                                ShellSignal::RequestReindexBooks => {
                                    match send_daemon_ipc(
                                        &socket_path,
                                        &DaemonRequest::ReindexBooks,
                                    ) {
                                        Ok(DaemonResponse::Ok { message, .. }) => {
                                            let _ = shell.state.reload_from_store();
                                            shell.state.set_status(message);
                                        }
                                        Ok(DaemonResponse::Error { message }) => {
                                            shell
                                                .state
                                                .set_status(format!("Re-index failed: {message}"));
                                        }
                                        Err(e) => shell.state.set_status(e),
                                    }
                                    shell.render(&mut display, RefreshMode::Partial);
                                }
                                ShellSignal::RequestExportMarkdown => {
                                    match send_daemon_ipc(
                                        &socket_path,
                                        &DaemonRequest::ExportMarkdown {
                                            output_path: "/mnt/onboard/Ruelle-Highlights.md".into(),
                                        },
                                    ) {
                                        Ok(DaemonResponse::Ok { message, .. }) => {
                                            shell.state.set_status(message);
                                        }
                                        Ok(DaemonResponse::Error { message }) => {
                                            shell
                                                .state
                                                .set_status(format!("Export failed: {message}"));
                                        }
                                        Err(e) => shell.state.set_status(e),
                                    }
                                    shell.render(&mut display, RefreshMode::Partial);
                                }
                                ShellSignal::RequestRevertToNickel => {
                                    let _ = send_daemon_ipc(
                                        &socket_path,
                                        &DaemonRequest::RevertToNickel,
                                    );
                                    return Ok(KoboExit::Normal);
                                }
                            }
                        }
                    }
                }
            }
        }
        thread::sleep(Duration::from_millis(16));
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("ruelle-shell {}", env!("CARGO_PKG_VERSION"));
        return;
    }

    if args.iter().any(|a| a == "--detect") {
        match detect() {
            Some(info) => println!(
                "{} (id={}, codename={}, epdc={:?}, kaleido3={})",
                info.model_name, info.model_id, info.codename, info.epdc, info.is_kaleido3
            ),
            None => println!("no Kobo hardware detected"),
        }
        return;
    }

    if args.iter().any(|a| a == "--smoke") {
        let fonts = FontPack::load_default().expect("load system fonts");
        let mut shell = Shell::new(AppState::sample(), fonts);
        let mut buf = HeadlessBuffer::new(DeviceProfile::ClaraBw);
        shell.render(&mut buf, RefreshMode::Full);
        assert_eq!(buf.flushes, 1);
        println!(
            "ruelle-shell smoke ok ({}x{}, {} flush)",
            buf.spec.width, buf.spec.height, buf.flushes
        );
        return;
    }

    if args.iter().any(|a| a == "--kobo") || detect().is_some() {
        let db = PathBuf::from("/mnt/onboard/.adds/ruelle/ruelle.db");
        let sock = PathBuf::from("/tmp/ruelled.sock");
        match run_kobo_loop(db, sock) {
            Ok(KoboExit::Normal) => {}
            Ok(KoboExit::Restart) => std::process::exit(EXIT_RESTART),
            Err(e) => {
                eprintln!("ruelle-shell fatal: {e}");
                std::process::exit(1);
            }
        }
        return;
    }

    println!(
        "ruelle-shell {} — run via ruelle-sim on desktop, or pass --kobo / --detect / --smoke / --version",
        env!("CARGO_PKG_VERSION")
    );
}
