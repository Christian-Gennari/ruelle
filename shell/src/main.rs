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
use ruelle_shell::{Action, FontPack, Shell, ShellSignal};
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

/// Liveness file read by the boot watchdog in `ruelle-boot.sh`. It holds the
/// Unix time until which the shell promises to be alive; the watchdog kills a
/// shell whose promise has expired (a hang), which the crash guard counts.
const HEARTBEAT_PATH: &str = "/tmp/ruelle-heartbeat";

fn heartbeat(alive_for_secs: u64) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let _ = std::fs::write(HEARTBEAT_PATH, (now + alive_for_secs).to_string());
}

/// Longest wait for the pre-sleep progress sync. Wi-Fi and Nostos can be slow
/// or down; the Kobo must still sleep.
const PRE_SLEEP_SYNC_LIMIT: Duration = Duration::from_secs(15);
/// Suspend attempts before the shell gives up and stays awake.
const SUSPEND_ATTEMPTS: u32 = 3;
/// Time without a touch or button press before the Kobo goes to sleep.
const AUTO_SLEEP: Duration = Duration::from_secs(15 * 60);
/// Pause between checks whether the cable is still connected.
const POWER_CHECK: Duration = Duration::from_secs(2);
/// Pause between refused suspend attempts.
const SUSPEND_RETRY_DELAY: Duration = Duration::from_secs(3);

/// Longest wait for ruelled to power Wi-Fi off before sleep.
const RADIO_OFF_LIMIT: Duration = Duration::from_secs(20);

/// Sends `req` and waits at most `limit` for the answer.
fn send_with_limit(
    socket: &Path,
    req: DaemonRequest,
    limit: Duration,
) -> Option<Result<DaemonResponse, String>> {
    let (tx, rx) = std::sync::mpsc::channel();
    let socket = socket.to_path_buf();
    thread::spawn(move || {
        let _ = tx.send(send_daemon_ipc(&socket, &req));
    });
    rx.recv_timeout(limit).ok()
}

/// Pushes reading progress before sleep, waiting at most `limit`.
fn pre_sleep_sync(socket: &Path, limit: Duration) {
    let req = DaemonRequest::SyncNow {
        reason: SyncReason::PreSleep,
    };
    if send_with_limit(socket, req, limit).is_none() {
        eprintln!("ruelle-shell: pre-sleep sync still running after {limit:?}; stopping it");
    }
}

/// Powers Wi-Fi off before sleep, whatever still uses it. With Wi-Fi on, the
/// kernel wakes at once, and the chip can be left in a broken state.
fn radio_off_before_sleep(socket: &Path) {
    match send_with_limit(socket, DaemonRequest::RadioOff, RADIO_OFF_LIMIT) {
        Some(Ok(DaemonResponse::Error { message })) | Some(Err(message)) => {
            eprintln!("ruelle-shell: Wi-Fi off before sleep failed: {message}");
        }
        Some(Ok(_)) => {}
        None => eprintln!("ruelle-shell: Wi-Fi still not off after {RADIO_OFF_LIMIT:?}"),
    }
}

/// Waits up to `delay`, returning true as soon as the power button is pressed
/// or the cover is opened.
fn wake_requested(input: &mut KoboInput, delay: Duration) -> bool {
    let deadline = std::time::Instant::now() + delay;
    while std::time::Instant::now() < deadline {
        if input.poll_events().into_iter().any(|(_, ev)| {
            matches!(
                ev,
                InputEvent::ButtonPress(HardwareButton::Power) | InputEvent::CoverOpened
            )
        }) {
            return true;
        }
        thread::sleep(Duration::from_millis(50));
    }
    false
}

/// Shows the sleep screen and suspends. Returns when the reader wakes the Kobo,
/// with the active screen drawn again. While the hardware cannot suspend (a
/// MediaTek Kobo on a cable) it stays on behind the sleep screen, and suspends
/// as soon as the cable is gone.
fn sleep_until_woken(
    shell: &mut Shell,
    display: &mut KoboDisplay,
    controls: &mut KoboControls,
    input: &mut KoboInput,
    socket: &Path,
) {
    // Show the sleep screen and turn the light off first, so the button
    // answers at once whatever the sync does.
    shell.render_sleep_screen(display);
    controls.set_frontlight(0, 0);
    if shell.state.auto_sync_progress && shell.state.nostos_connected {
        pre_sleep_sync(socket, PRE_SLEEP_SYNC_LIMIT);
    }
    radio_off_before_sleep(socket);
    let _ = shell.state.store.checkpoint_and_integrity_check();
    // Presses made while the sleep screen was being prepared must not wake the
    // Kobo again or put it back to sleep.
    let _ = input.poll_events();
    heartbeat(30 * 24 * 3600); // asleep is not hung
    let mut refused = 0;
    loop {
        if !controls.can_suspend() {
            controls.update_indicator_led();
            if wake_requested(input, POWER_CHECK) {
                break;
            }
            continue;
        }
        match controls.suspend() {
            Ok(()) => {
                // Connecting a cable also wakes the Kobo: keep the sleep
                // screen unless the button or cover was used.
                let cable = !controls.can_suspend();
                if cable && !wake_requested(input, Duration::from_millis(500)) {
                    continue;
                }
                // The press that woke the Kobo is still queued; drop it so it
                // does not start another sleep.
                thread::sleep(Duration::from_millis(300));
                let _ = input.poll_events();
                break;
            }
            Err(_) if !controls.can_suspend() => {}
            Err(e) => {
                refused += 1;
                eprintln!("ruelle-shell: {e} (attempt {refused})");
                // A press while retrying means the reader wants the Kobo
                // awake: stop trying.
                if wake_requested(input, SUSPEND_RETRY_DELAY) || refused >= SUSPEND_ATTEMPTS {
                    break;
                }
            }
        }
    }
    heartbeat(120);
    // Awake again: light, battery and the active screen.
    controls.set_frontlight(shell.state.frontlight_percent, shell.state.warmth_percent);
    shell.state.battery_percent = controls.battery_percent();
    shell.render(display, RefreshMode::Full);
}

fn send_daemon_ipc(socket: &PathBuf, req: &DaemonRequest) -> Result<DaemonResponse, String> {
    // Long blocking daemon calls are not hangs.
    heartbeat(match req {
        DaemonRequest::SyncNow { .. } | DaemonRequest::DownloadBook { .. } => 3 * 3600,
        DaemonRequest::UsbConnect => 7 * 24 * 3600,
        DaemonRequest::WifiScan
        | DaemonRequest::WifiConnect { .. }
        | DaemonRequest::StartPair { .. }
        | DaemonRequest::PollPair { .. }
        | DaemonRequest::ExportMarkdown { .. }
        | DaemonRequest::ReindexBooks
        | DaemonRequest::CheckUpdate
        | DaemonRequest::InstallUpdate { .. } => 30 * 60,
        _ => 5 * 60,
    });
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
/// Exit code that asks `ruelle-boot.sh` to start the freshly installed Ruelle
/// (in-app update, #89) without restarting the Kobo.
const EXIT_RELAUNCH: i32 = 4;
const KOBO_UPDATE_PACKAGE: &str = "/mnt/onboard/.kobo/KoboRoot.tgz";

enum KoboExit {
    /// Return to the boot shim (Return to Kobo Nickel).
    Normal,
    /// Restart the device (e.g. to install a KoboRoot.tgz update).
    Restart,
    /// Start the newly installed Ruelle without restarting the Kobo.
    Relaunch,
}

/// Open the library store, or keep the screen alive with an empty in-memory
/// store and a visible message if the database cannot be opened (read-only,
/// locked or otherwise unavailable).
fn open_app_state(db_path: &Path, width: u32, height: u32) -> AppState {
    match AppState::open(db_path, width, height) {
        Ok(state) => state,
        Err(e) => {
            eprintln!(
                "ruelle-shell: failed opening store {}: {e}",
                db_path.display()
            );
            let mut state = AppState::empty_offline();
            state.screen = Screen::Library;
            state.set_status(format!("Could not open library database: {e}"));
            state
        }
    }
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

    heartbeat(180); // startup deadline
    let fonts = FontPack::load_default()?;
    let mut state = open_app_state(&db_path, display.spec().width, display.spec().height);
    state.device_name = info.model_name.clone();
    state.battery_percent = controls.battery_percent();
    controls.set_frontlight(state.frontlight_percent, state.warmth_percent);
    controls.update_indicator_led();

    let mut shell = Shell::new(state, fonts);
    shell.render(&mut display, RefreshMode::Full);
    eprintln!("ruelle-shell: first frame shown");
    heartbeat(120);
    let mut last_beat = std::time::Instant::now();
    // A book-close sync runs in the background so the library stays usable
    // while Wi-Fi comes up; ruelled serves one request at a time, so a later
    // foreground request simply waits for it.
    let mut background_sync: Option<std::sync::mpsc::Receiver<Result<DaemonResponse, String>>> =
        None;
    let mut manual_sync: Option<std::sync::mpsc::Receiver<Result<DaemonResponse, String>>> = None;
    let mut last_progress_poll = std::time::Instant::now();
    let mut reload_pending = false;
    let mut last_input = std::time::Instant::now();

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
        let had_events = !events.is_empty();
        if had_events || manual_sync.is_some() {
            last_input = std::time::Instant::now();
        }
        if last_input.elapsed() >= AUTO_SLEEP {
            sleep_until_woken(
                &mut shell,
                &mut display,
                &mut controls,
                &mut input,
                &socket_path,
            );
            last_input = std::time::Instant::now();
        }
        for (at_ms, ev) in events {
            match ev {
                InputEvent::CoverClosed | InputEvent::ButtonPress(HardwareButton::Power) => {
                    sleep_until_woken(
                        &mut shell,
                        &mut display,
                        &mut controls,
                        &mut input,
                        &socket_path,
                    );
                }
                other => {
                    if shell.handle_input_at(other, at_ms, &mut display) {
                        for sig in shell.take_signals() {
                            match sig {
                                ShellSignal::FrontlightChanged { brightness, warmth } => {
                                    controls.set_frontlight(brightness, warmth);
                                }
                                ShellSignal::RequestSync {
                                    reason: SyncReason::BookClosed,
                                } => {
                                    if background_sync.is_none() {
                                        let (tx, rx) = std::sync::mpsc::channel();
                                        let socket = socket_path.clone();
                                        thread::spawn(move || {
                                            let _ = tx.send(send_daemon_ipc(
                                                &socket,
                                                &DaemonRequest::SyncNow {
                                                    reason: SyncReason::BookClosed,
                                                },
                                            ));
                                        });
                                        background_sync = Some(rx);
                                    }
                                }
                                ShellSignal::RequestSync { reason } => {
                                    if manual_sync.is_none() {
                                        let (tx, rx) = std::sync::mpsc::channel();
                                        let socket = socket_path.clone();
                                        thread::spawn(move || {
                                            let _ = tx.send(send_daemon_ipc(
                                                &socket,
                                                &DaemonRequest::SyncNow { reason },
                                            ));
                                        });
                                        manual_sync = Some(rx);
                                        last_progress_poll = std::time::Instant::now();
                                    }
                                }
                                ShellSignal::RequestCancelSync => {
                                    let _ =
                                        send_daemon_ipc(&socket_path, &DaemonRequest::CancelSync);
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
                                ShellSignal::RequestDownloadBook { book_id } => {
                                    match send_daemon_ipc(
                                        &socket_path,
                                        &DaemonRequest::DownloadBook {
                                            book_id: book_id.clone(),
                                        },
                                    ) {
                                        Ok(DaemonResponse::Ok { .. }) => {
                                            shell.state.clear_status();
                                            let _ = shell.state.reload_from_store();
                                            let idx = shell
                                                .state
                                                .books
                                                .iter()
                                                .position(|b| b.id == book_id);
                                            match idx {
                                                Some(i) if !shell.state.books[i].needs_download => {
                                                    shell.apply_action(
                                                        Action::OpenBook(i),
                                                        &mut display,
                                                    );
                                                    continue;
                                                }
                                                _ => shell.state.set_status(
                                                    "Download finished, but the book is missing. Tap Sync and try again.",
                                                ),
                                            }
                                        }
                                        Ok(DaemonResponse::Error { message }) => {
                                            shell
                                                .state
                                                .set_status(format!("Download failed: {message}"));
                                        }
                                        Err(e) => {
                                            shell.state.set_status(format!("Download error: {e}"));
                                        }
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
                                ShellSignal::RequestCheckUpdate => {
                                    use ruelle_core::UpdateState;
                                    match send_daemon_ipc(&socket_path, &DaemonRequest::CheckUpdate)
                                    {
                                        Ok(DaemonResponse::Ok {
                                            update: Some(info), ..
                                        }) => {
                                            shell.state.update_state = if info.available {
                                                UpdateState::Available {
                                                    version: info.latest,
                                                    size_bytes: info.size_bytes,
                                                }
                                            } else {
                                                UpdateState::UpToDate
                                            };
                                        }
                                        Ok(DaemonResponse::Ok { message, .. })
                                        | Ok(DaemonResponse::Error { message }) => {
                                            shell.state.update_state = UpdateState::Failed;
                                            shell.state.set_status(message);
                                        }
                                        Err(e) => {
                                            shell.state.update_state = UpdateState::Failed;
                                            shell.state.set_status(e);
                                        }
                                    }
                                    shell.render(&mut display, RefreshMode::Partial);
                                }
                                ShellSignal::RequestInstallUpdate { version } => {
                                    use ruelle_core::UpdateState;
                                    match send_daemon_ipc(
                                        &socket_path,
                                        &DaemonRequest::InstallUpdate { version },
                                    ) {
                                        Ok(DaemonResponse::Ok { .. }) => {
                                            let _ =
                                                shell.state.store.checkpoint_and_integrity_check();
                                            return Ok(KoboExit::Relaunch);
                                        }
                                        Ok(DaemonResponse::Error { message }) => {
                                            shell.state.update_state = UpdateState::Failed;
                                            shell.state.set_status(message);
                                        }
                                        Err(e) => {
                                            shell.state.update_state = UpdateState::Failed;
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
        if had_events {
            // Handling an event can take long (a USB session, for example).
            last_input = std::time::Instant::now();
        }
        shell.poll_background(&mut display);
        if let Some(rx) = &manual_sync {
            match rx.try_recv() {
                Ok(result) => {
                    manual_sync = None;
                    shell.state.sync_in_progress = false;
                    shell.state.sync_progress_label = None;
                    match result {
                        Ok(DaemonResponse::Ok {
                            sync: Some(summary),
                            message,
                            ..
                        }) => {
                            shell.state.sync_steps = summary.steps;
                            shell.state.sync_low_space_message = summary.low_space_notice;
                            let _ = shell.state.reload_from_store();
                            shell.state.last_sync_label = chrono::Utc::now().to_rfc3339();
                            shell.state.set_status(message);
                        }
                        Ok(DaemonResponse::Ok { message, .. }) => {
                            let _ = shell.state.reload_from_store();
                            shell.state.set_status(message);
                        }
                        Ok(DaemonResponse::Error { message }) => {
                            shell.state.set_status(format!("Sync failed: {message}"));
                        }
                        Err(e) => {
                            shell.state.set_status(format!("Sync error: {e}"));
                        }
                    }
                    shell.render(&mut display, RefreshMode::Partial);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    if last_progress_poll.elapsed() >= Duration::from_millis(500) {
                        last_progress_poll = std::time::Instant::now();
                        if let Ok(DaemonResponse::Ok {
                            sync_progress: Some(label),
                            ..
                        }) = send_daemon_ipc(&socket_path, &DaemonRequest::Status)
                        {
                            if shell.state.sync_progress_label.as_deref() != Some(label.as_str()) {
                                shell.state.sync_progress_label = Some(label);
                                if shell.state.screen == Screen::Sync {
                                    shell.render(&mut display, RefreshMode::Partial);
                                }
                            }
                        }
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    manual_sync = None;
                    shell.state.sync_in_progress = false;
                    shell.state.sync_progress_label = None;
                }
            }
        }
        if let Some(rx) = &background_sync {
            match rx.try_recv() {
                Ok(result) => {
                    background_sync = None;
                    if let Ok(DaemonResponse::Ok { sync, .. }) = result {
                        if let Some(summary) = sync {
                            shell.state.sync_steps = summary.steps;
                            shell.state.last_sync_label = chrono::Utc::now().to_rfc3339();
                        }
                        // Reloading re-opens the current book: never do it
                        // under the reader's feet.
                        reload_pending = true;
                    }
                    // Failures stay quiet; progress is still dirty and is
                    // sent by the next sync.
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => background_sync = None,
            }
        }
        if reload_pending && shell.state.screen != Screen::Reader {
            reload_pending = false;
            if shell.state.reload_from_store().is_ok() {
                shell.render(&mut display, RefreshMode::Partial);
            }
        }
        if last_beat.elapsed() >= Duration::from_secs(5) {
            heartbeat(120);
            controls.update_indicator_led();
            last_beat = std::time::Instant::now();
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
            Ok(KoboExit::Relaunch) => std::process::exit(EXIT_RELAUNCH),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unreadable_database_keeps_a_usable_error_screen() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("ruelle.db");
        // A directory where the database file should be cannot be opened.
        std::fs::create_dir(&db).unwrap();
        let state = open_app_state(&db, 1072, 1448);
        assert_eq!(state.screen, Screen::Library);
        assert!(state
            .status_banner
            .as_deref()
            .is_some_and(|msg| msg.contains("Could not open library database")));
    }
}
