//! Ruelle OS on-device framebuffer shell (`ruelle-shell`).
//!
//! Runs directly on Kobo Linux (`/dev/fb0` + `/dev/input/event*` + frontlight
//! sysfs) with zero network access — all sync & pairing is delegated to
//! `ruelled` over a local Unix domain socket (`/tmp/ruelled.sock`).

use ruelle_core::{AppState, Screen};
use ruelle_platform::kobo::detect::TouchTransform;
use ruelle_platform::kobo::input::{touch_range, InputDecoder, RawEvdevEvent};
use ruelle_platform::kobo::{detect, KoboControls, KoboDisplay};
use ruelle_platform::{
    DeviceProfile, Display, DisplaySpec, HardwareButton, HardwareControls, InputEvent, Rect,
    RefreshMode,
};
use ruelle_protocol::{DaemonRequest, DaemonResponse, SyncReason};
use ruelle_shell::{Action, FontPack, Shell, ShellSignal};
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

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
/// Pause between status requests while a manual sync runs.
const PROGRESS_POLL: Duration = Duration::from_millis(500);
/// The watchdog allows 120 s; refresh the promise half as often at most.
const HEARTBEAT_EVERY: Duration = Duration::from_secs(30);

/// Longest wait for ruelled to power Wi-Fi off before sleep.
const RADIO_OFF_LIMIT: Duration = Duration::from_secs(20);

/// Reads `/dev/input/event*` without blocking, with one descriptor set that can
/// be polled so an idle Kobo sleeps instead of waking 60 times a second.
struct InputDevices {
    devices: Vec<File>,
    decoder: InputDecoder,
}

impl InputDevices {
    fn open_all(mut transform: TouchTransform, screen_w: u32, screen_h: u32) -> io::Result<Self> {
        let mut devices = Vec::new();
        for idx in 0..8 {
            let path = format!("/dev/input/event{idx}");
            if let Ok(file) = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&path)
            {
                if let Some((mx, my)) = touch_range(&file) {
                    eprintln!(
                        "ruelle-input: calibrated touch from {path} raw_max={mx}x{my} (swap_xy={}, mirror_x={}, mirror_y={})",
                        transform.swap_xy, transform.mirror_x, transform.mirror_y
                    );
                    transform.raw_max_x = mx;
                    transform.raw_max_y = my;
                }
                devices.push(file);
            }
        }
        Ok(Self {
            devices,
            decoder: InputDecoder::new(transform, screen_w, screen_h),
        })
    }

    fn fds(&self) -> Vec<RawFd> {
        self.devices.iter().map(|d| d.as_raw_fd()).collect()
    }

    fn poll_events(&mut self) -> Vec<(i64, InputEvent)> {
        let mut out = Vec::new();
        let ev_size = std::mem::size_of::<libc::input_event>();
        let mut raw_buf = vec![0u8; ev_size];

        for dev in &mut self.devices {
            loop {
                match dev.read_exact(&mut raw_buf) {
                    Ok(()) => {
                        // SAFETY: `raw_buf` has exact size of `libc::input_event`.
                        let ev: libc::input_event = unsafe {
                            std::ptr::read_unaligned(raw_buf.as_ptr() as *const libc::input_event)
                        };
                        if let Some(decoded) = self.decoder.push(RawEvdevEvent {
                            ev_type: ev.type_,
                            code: ev.code,
                            value: ev.value,
                        }) {
                            #[allow(clippy::unnecessary_cast)]
                            let ms = ev.time.tv_sec as i64 * 1000 + ev.time.tv_usec as i64 / 1000;
                            out.push((ms, decoded));
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => break,
                }
            }
        }
        out
    }
}

/// Blocks in `poll(2)` until an input descriptor or the wake pipe is ready, or
/// the timeout expires. Returns true when something is ready.
fn wait_ready(fds: &[RawFd], wake: Option<RawFd>, timeout: Duration) -> io::Result<bool> {
    let deadline = Instant::now() + timeout;
    let mut pollfds: Vec<libc::pollfd> = fds
        .iter()
        .chain(wake.iter())
        .map(|&fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        })
        .collect();
    loop {
        let now = Instant::now();
        let remaining = deadline.saturating_duration_since(now);
        let millis = if remaining.is_zero() {
            0
        } else {
            remaining
                .as_nanos()
                .div_ceil(1_000_000)
                .min(i32::MAX as u128) as i32
        };
        for p in &mut pollfds {
            p.revents = 0;
        }
        // SAFETY: `pollfds` is a valid mutable array for the syscall duration.
        let rc = unsafe { libc::poll(pollfds.as_mut_ptr(), pollfds.len() as libc::nfds_t, millis) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                if Instant::now() >= deadline {
                    return Ok(false);
                }
                continue;
            }
            return Err(err);
        }
        if rc == 0 {
            return Ok(false);
        }
        if !pollfds.iter().any(|p| p.revents & libc::POLLIN != 0) {
            // Only errors or a hang-up: poll returns at once every time, so
            // pause here or the loop would spin.
            thread::sleep(
                deadline
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(50)),
            );
            return Ok(false);
        }
        return Ok(true);
    }
}

struct WakePipe {
    read: File,
    write: Arc<File>,
}

#[derive(Clone)]
struct Waker {
    write: Arc<File>,
}

impl Waker {
    fn wake(&self) {
        let _ = (&*self.write).write(&[1u8]);
    }
}

impl WakePipe {
    fn new() -> io::Result<Self> {
        let mut fds = [0i32; 2];
        // SAFETY: `fds` has room for two descriptors.
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: both descriptors are newly created and owned here.
        let read = unsafe { File::from_raw_fd(fds[0]) };
        let write = unsafe { File::from_raw_fd(fds[1]) };
        Ok(Self {
            read,
            write: Arc::new(write),
        })
    }

    fn read_fd(&self) -> RawFd {
        self.read.as_raw_fd()
    }

    fn waker(&self) -> Waker {
        Waker {
            write: Arc::clone(&self.write),
        }
    }

    fn drain(&mut self) {
        let mut buf = [0u8; 64];
        loop {
            match self.read.read(&mut buf) {
                Ok(0) => break,
                Ok(_) => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }
    }
}

fn ipc_timeout_for(req: &DaemonRequest) -> Duration {
    match req {
        DaemonRequest::Status => Duration::from_secs(3),
        DaemonRequest::CancelSync | DaemonRequest::Unpair => Duration::from_secs(5),
        DaemonRequest::RadioOff => Duration::from_secs(25),
        DaemonRequest::ExportMarkdown { .. } | DaemonRequest::WifiListSaved => {
            Duration::from_secs(60)
        }
        DaemonRequest::StartPair { .. }
        | DaemonRequest::PollPair { .. }
        | DaemonRequest::WifiScan
        | DaemonRequest::WifiConnect { .. }
        | DaemonRequest::CheckUpdate => Duration::from_secs(120),
        DaemonRequest::ReindexBooks | DaemonRequest::InstallUpdate { .. } => {
            Duration::from_secs(30 * 60)
        }
        DaemonRequest::SyncNow { .. } | DaemonRequest::DownloadBook { .. } => {
            Duration::from_secs(3 * 3600)
        }
        DaemonRequest::UsbConnect => Duration::from_secs(7 * 24 * 3600),
        DaemonRequest::RevertToNickel => Duration::from_secs(10),
    }
}

fn ipc_error_text(err: &io::Error) -> String {
    match err.kind() {
        io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound => {
            "background service not running".into()
        }
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => {
            "background service did not answer in time".into()
        }
        io::ErrorKind::UnexpectedEof
        | io::ErrorKind::BrokenPipe
        | io::ErrorKind::ConnectionReset
        | io::ErrorKind::ConnectionAborted => "background service stopped".into(),
        _ => "background service unreachable".into(),
    }
}

/// Sends `req` and waits at most `limit` for the answer.
fn send_with_limit(
    socket: &Path,
    req: DaemonRequest,
    limit: Duration,
) -> Option<Result<DaemonResponse, String>> {
    let (tx, rx) = std::sync::mpsc::channel();
    let socket = socket.to_path_buf();
    thread::spawn(move || {
        let _ = tx.send(send_daemon_ipc_with_timeout(&socket, &req, limit));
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
fn wake_requested(input: &mut InputDevices, delay: Duration) -> bool {
    let deadline = Instant::now() + delay;
    loop {
        let now = Instant::now();
        if now >= deadline {
            return false;
        }
        let remaining = deadline - now;
        match wait_ready(&input.fds(), None, remaining) {
            Ok(true) => {
                if input.poll_events().into_iter().any(|(_, ev)| {
                    matches!(
                        ev,
                        InputEvent::ButtonPress(HardwareButton::Power) | InputEvent::CoverOpened
                    )
                }) {
                    return true;
                }
            }
            Ok(false) => return false,
            Err(_) => thread::sleep(remaining.min(Duration::from_millis(50))),
        }
    }
}

/// Shows the sleep screen and suspends. Returns when the reader wakes the Kobo,
/// with the active screen drawn again. While the hardware cannot suspend (a
/// MediaTek Kobo on a cable) it stays on behind the sleep screen, and suspends
/// as soon as the cable is gone.
fn sleep_until_woken(
    shell: &mut Shell,
    display: &mut KoboDisplay,
    controls: &mut KoboControls,
    input: &mut InputDevices,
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

fn send_daemon_ipc_with_timeout(
    socket: &Path,
    req: &DaemonRequest,
    timeout: Duration,
) -> Result<DaemonResponse, String> {
    let mut stream = UnixStream::connect(socket).map_err(|e| ipc_error_text(&e))?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|e| ipc_error_text(&e))?;
    stream
        .set_write_timeout(Some(Duration::from_secs(10)))
        .map_err(|e| ipc_error_text(&e))?;
    let encoded = serde_json::to_string(req).map_err(|_| "cannot encode request".to_string())?;
    stream
        .write_all(encoded.as_bytes())
        .map_err(|e| ipc_error_text(&e))?;
    stream.write_all(b"\n").map_err(|e| ipc_error_text(&e))?;
    stream.flush().map_err(|e| ipc_error_text(&e))?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) => return Err("background service stopped".into()),
        Ok(_) => {}
        Err(e) => return Err(ipc_error_text(&e)),
    }
    if line.trim().is_empty() {
        return Err("background service sent an invalid answer".into());
    }
    serde_json::from_str(line.trim())
        .map_err(|_| "background service sent an invalid answer".into())
}

fn spawn_ipc(
    socket: &Path,
    req: DaemonRequest,
    timeout: Duration,
    waker: &Waker,
) -> std::sync::mpsc::Receiver<Result<DaemonResponse, String>> {
    let (tx, rx) = std::sync::mpsc::channel();
    let socket = socket.to_path_buf();
    let waker = waker.clone();
    thread::spawn(move || {
        let result = send_daemon_ipc_with_timeout(&socket, &req, timeout);
        let _ = tx.send(result);
        waker.wake();
    });
    rx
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
    /// Restart the device (e.g., to install a KoboRoot.tgz update).
    Restart,
    /// Start the newly installed Ruelle without restarting the Kobo.
    Relaunch,
}

enum PendingKind {
    StartPair,
    PollPair,
    Unpair,
    DownloadBook { book_id: String, from: Screen },
    UsbConnect,
    WifiListSaved,
    WifiScan,
    WifiConnect,
    CheckUpdate,
    InstallUpdate,
    ReindexBooks { initial: bool },
    ExportMarkdown,
    RevertToNickel,
    CancelSync,
}

struct PendingOp {
    kind: PendingKind,
    rx: std::sync::mpsc::Receiver<Result<DaemonResponse, String>>,
}

fn same_pending(a: &PendingKind, b: &PendingKind) -> bool {
    match (a, b) {
        (
            PendingKind::DownloadBook { book_id: x, .. },
            PendingKind::DownloadBook { book_id: y, .. },
        ) => x == y,
        (PendingKind::ReindexBooks { initial: x }, PendingKind::ReindexBooks { initial: y }) => {
            x == y
        }
        _ => std::mem::discriminant(a) == std::mem::discriminant(b),
    }
}

/// Sends `req` in the background unless the same request still runs.
fn queue_op(
    pending: &mut Vec<PendingOp>,
    kind: PendingKind,
    req: DaemonRequest,
    socket: &Path,
    waker: &Waker,
) {
    if pending.iter().any(|p| same_pending(&p.kind, &kind)) {
        return;
    }
    let timeout = ipc_timeout_for(&req);
    let rx = spawn_ipc(socket, req, timeout, waker);
    pending.push(PendingOp { kind, rx });
}

/// Reloads the library now, or after the open book is closed: a reload opens
/// the current book again and must not happen while the user reads.
fn reload_library(shell: &mut Shell, reload_pending: &mut bool) {
    if shell.state.screen.in_book() {
        *reload_pending = true;
    } else {
        let _ = shell.state.reload_from_store();
    }
}

/// What the main loop waits for besides input and finished requests.
struct Timers {
    last_beat: Instant,
    last_input: Instant,
    usb: bool,
    /// Last progress question, when the next one may be sent.
    progress_poll: Option<Instant>,
    reindex_at: Option<Instant>,
    pdf_work: bool,
    search_work: bool,
}

/// How long the main loop may sleep when nothing happens.
fn loop_timeout(now: Instant, t: &Timers) -> Duration {
    let mut deadline = t.last_beat + HEARTBEAT_EVERY;
    if !t.usb {
        deadline = deadline.min(t.last_input + AUTO_SLEEP);
        if let Some(last) = t.progress_poll {
            deadline = deadline.min(last + PROGRESS_POLL);
        }
        if let Some(at) = t.reindex_at {
            deadline = deadline.min(at);
        }
        if t.pdf_work || t.search_work {
            deadline = deadline.min(now + Duration::from_millis(30));
        }
    }
    deadline.saturating_duration_since(now)
}

struct InitialReindex {
    done: bool,
    attempts: u32,
    retry_at: Option<Instant>,
}

#[allow(clippy::too_many_arguments)]
fn apply_daemon_result(
    shell: &mut Shell,
    display: &mut KoboDisplay,
    kind: PendingKind,
    result: Result<DaemonResponse, String>,
    manual_sync: &mut Option<std::sync::mpsc::Receiver<Result<DaemonResponse, String>>>,
    status_rx: &mut Option<std::sync::mpsc::Receiver<Result<DaemonResponse, String>>>,
    initial_reindex: &mut InitialReindex,
    usb_pending: &mut bool,
    reload_pending: &mut bool,
    data_dir: &Path,
) -> Option<KoboExit> {
    match kind {
        PendingKind::StartPair => {
            match result {
                Ok(DaemonResponse::Ok {
                    pair: Some(pair), ..
                }) => {
                    shell.state.pair_code = Some(pair.code);
                    shell.state.pair_id = Some(pair.pair_id);
                    shell.state.pair_status = Some("Waiting for approval in Nostos…".into());
                    shell.state.clear_status();
                }
                Ok(DaemonResponse::Error { message }) => {
                    shell.state.pair_status = Some(message.clone());
                    shell.state.set_status(format!("Pairing failed: {message}"));
                }
                Ok(_) => {
                    shell.state.pair_status = Some("Unexpected daemon response".into());
                }
                Err(e) => {
                    shell.state.pair_status = Some(e.clone());
                    shell.state.set_status(e);
                }
            }
            shell.render(display, RefreshMode::Partial);
        }
        PendingKind::PollPair => {
            match result {
                Ok(DaemonResponse::Ok {
                    pair_poll: Some(poll),
                    ..
                }) => {
                    if poll.status == "approved" {
                        reload_library(shell, reload_pending);
                        shell.state.nostos_connected = true;
                        shell.state.pair_code = None;
                        shell.state.pair_id = None;
                        shell.state.pair_status = None;
                        if !shell.state.screen.in_book() {
                            shell.state.screen = Screen::Sync;
                        }
                        shell.state.set_status("Paired with Nostos");
                    } else {
                        shell.state.pair_status = Some(if poll.status == "pending" {
                            "Waiting for approval".into()
                        } else {
                            format!("Pairing: {}", poll.status)
                        });
                        shell.state.clear_status();
                    }
                }
                Ok(DaemonResponse::Error { message }) => {
                    shell.state.pair_status = Some(message.clone());
                    shell
                        .state
                        .set_status(format!("Pair check failed: {message}"));
                }
                Ok(_) => {}
                Err(e) => {
                    shell.state.pair_status = Some(e.clone());
                    shell.state.set_status(e);
                }
            }
            shell.render(display, RefreshMode::Partial);
        }
        PendingKind::Unpair => {
            match result {
                Ok(DaemonResponse::Ok { message, .. }) => {
                    reload_library(shell, reload_pending);
                    shell.state.set_status(message);
                }
                Ok(DaemonResponse::Error { message }) => {
                    shell.state.set_status(format!("Unpair failed: {message}"));
                }
                Err(e) => shell.state.set_status(e),
            }
            shell.render(display, RefreshMode::Partial);
        }
        PendingKind::DownloadBook { book_id, from } => {
            match result {
                Ok(DaemonResponse::Ok { .. }) => {
                    if shell.state.screen != from || from.in_book() {
                        // The user went on to something else: do not pull
                        // them into the downloaded book.
                        reload_library(shell, reload_pending);
                        if !shell.state.screen.in_book() {
                            shell.state.clear_status();
                            shell.render(display, RefreshMode::Partial);
                        }
                        return None;
                    }
                    shell.state.clear_status();
                    let _ = shell.state.reload_from_store();
                    let idx = shell.state.books.iter().position(|b| b.id == book_id);
                    match idx {
                        Some(i) if !shell.state.books[i].needs_download => {
                            shell.apply_action(Action::OpenBook(i), display);
                            return None;
                        }
                        _ => shell.state.set_status("Download finished; book missing"),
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
            shell.render(display, RefreshMode::Partial);
        }
        PendingKind::UsbConnect => {
            let mut reattached = false;
            for _ in 0..15 {
                if shell.state.store.reattach_after_usb().is_ok() {
                    reattached = true;
                    break;
                }
                thread::sleep(Duration::from_millis(200));
            }
            if !reattached {
                eprintln!("ruelle-shell: failed to reattach store after USB");
            }
            *usb_pending = false;
            match result {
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
                shell
                    .state
                    .set_status("Kobo update found — restarting to install…");
                shell.render(display, RefreshMode::Full);
                return Some(KoboExit::Restart);
            }
            shell.render(display, RefreshMode::Full);
        }
        PendingKind::WifiListSaved => {
            match result {
                Ok(DaemonResponse::Ok {
                    wifi_networks,
                    message,
                    ..
                }) => {
                    shell.state.wifi_networks = wifi_networks;
                    if shell.state.wifi_ssid_draft.is_empty() {
                        if let Some(first) = shell.state.wifi_networks.first() {
                            shell.state.wifi_ssid_draft = first.ssid.clone();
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
            shell.render(display, RefreshMode::Partial);
        }
        PendingKind::WifiScan => {
            match result {
                Ok(DaemonResponse::Ok {
                    wifi_networks,
                    message,
                    ..
                }) => {
                    shell.state.wifi_networks = wifi_networks;
                    shell.state.wifi_status = Some(message);
                }
                Ok(DaemonResponse::Error { message }) => {
                    shell.state.wifi_status = Some(format!("Scan failed: {message}"));
                }
                Err(e) => {
                    shell.state.wifi_status = Some(format!("Scan error: {e}"));
                }
            }
            shell.render(display, RefreshMode::Partial);
        }
        PendingKind::WifiConnect => {
            match result {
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
                    shell.state.wifi_status = Some(format!("Wi-Fi failed: {message}"));
                    shell.state.set_status(format!("Wi-Fi failed: {message}"));
                }
                Err(e) => {
                    shell.state.wifi_status = Some(format!("Wi-Fi error: {e}"));
                    shell.state.set_status(e);
                }
            }
            shell.render(display, RefreshMode::Partial);
        }
        PendingKind::CheckUpdate => {
            use ruelle_core::UpdateState;
            match result {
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
                Ok(DaemonResponse::Ok { message, .. }) | Ok(DaemonResponse::Error { message }) => {
                    shell.state.update_state = UpdateState::Failed;
                    shell.state.set_status(message);
                }
                Err(e) => {
                    shell.state.update_state = UpdateState::Failed;
                    shell.state.set_status(e);
                }
            }
            shell.render(display, RefreshMode::Partial);
        }
        PendingKind::InstallUpdate => {
            use ruelle_core::UpdateState;
            match result {
                Ok(DaemonResponse::Ok { .. }) => {
                    let _ = shell.state.store.checkpoint_and_integrity_check();
                    return Some(KoboExit::Relaunch);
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
            shell.render(display, RefreshMode::Partial);
        }
        PendingKind::ReindexBooks { initial } => {
            if initial {
                match result {
                    Ok(DaemonResponse::Ok { .. }) => {
                        initial_reindex.done = true;
                        if shell.state.books.is_empty()
                            && shell.state.reload_from_store().is_ok()
                            && !shell.state.books.is_empty()
                        {
                            if shell.state.screen == Screen::FirstRun {
                                shell.state.screen = Screen::Library;
                            }
                            shell.render(display, RefreshMode::Full);
                        }
                    }
                    Ok(DaemonResponse::Error { .. }) => {
                        initial_reindex.done = true;
                        if shell.state.books.is_empty() && shell.state.reload_from_store().is_ok() {
                            shell.render(display, RefreshMode::Full);
                        }
                    }
                    Err(_) => {
                        if initial_reindex.attempts < 8 {
                            initial_reindex.retry_at =
                                Some(Instant::now() + Duration::from_millis(250));
                        } else {
                            initial_reindex.done = true;
                        }
                    }
                }
            } else {
                match result {
                    Ok(DaemonResponse::Ok { message, .. }) => {
                        reload_library(shell, reload_pending);
                        shell.state.set_status(message);
                    }
                    Ok(DaemonResponse::Error { message }) => {
                        shell
                            .state
                            .set_status(format!("Re-index failed: {message}"));
                    }
                    Err(e) => shell.state.set_status(e),
                }
                shell.render(display, RefreshMode::Partial);
            }
        }
        PendingKind::ExportMarkdown => {
            match result {
                Ok(DaemonResponse::Ok { message, .. }) => {
                    shell.state.set_status(message);
                }
                Ok(DaemonResponse::Error { message }) => {
                    shell.state.set_status(format!("Export failed: {message}"));
                }
                Err(e) => shell.state.set_status(e),
            }
            shell.render(display, RefreshMode::Partial);
        }
        PendingKind::RevertToNickel => match result {
            Ok(DaemonResponse::Ok { .. }) => return Some(KoboExit::Normal),
            Ok(DaemonResponse::Error { message }) => {
                shell
                    .state
                    .set_status(format!("Could not return to Nickel: {message}"));
                shell.render(display, RefreshMode::Partial);
            }
            // The way back must not depend on a running ruelled: the boot shim
            // also accepts this marker.
            Err(e) => match File::create(data_dir.join("revert")).and_then(|f| f.sync_all()) {
                Ok(()) => return Some(KoboExit::Normal),
                Err(_) => {
                    shell
                        .state
                        .set_status(format!("Could not return to Nickel: {e}"));
                    shell.render(display, RefreshMode::Partial);
                }
            },
        },
        PendingKind::CancelSync => {
            if let Err(e) = result {
                if manual_sync.is_some() {
                    *manual_sync = None;
                    *status_rx = None;
                    shell.state.fail_sync(e);
                    shell.render(display, RefreshMode::Partial);
                }
            }
        }
    }
    None
}

fn pdf_work_pending(shell: &Shell) -> bool {
    let Some(book) = shell.state.active_book() else {
        return false;
    };
    if !book.is_pdf() {
        return false;
    }
    if !book.pdf_text_loaded && book.pdf.as_ref().is_some_and(|pdf| pdf.text_requested()) {
        return true;
    }
    if !book.is_pdf_page_view() {
        return false;
    }
    let Some(pdf) = book.pdf.as_ref() else {
        return false;
    };
    let (w, h) = (shell.state.viewport_w, shell.state.viewport_h);
    if w == 0 || h == 0 {
        return false;
    }
    let parts = pdf.parts_for_page(book.current_page, w, h, book.pdf_zoom);
    let part = book.pdf_part.min(parts.saturating_sub(1));
    let key = pdf.key_for(book.current_page, part, w, h, book.pdf_zoom);
    !pdf.displayed_page().is_some_and(|(k, _)| k == key) && !pdf.failed_for(&key)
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
    let mut input = InputDevices::open_all(
        info.touch_transform,
        display.spec().width,
        display.spec().height,
    )
    .map_err(|e| format!("failed opening /dev/input/event*: {e}"))?;
    let mut controls = KoboControls::from_info(&info);
    let mut wake = WakePipe::new().map_err(|e| format!("failed creating wake pipe: {e}"))?;
    let waker = wake.waker();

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
    let mut last_beat = Instant::now();
    // A book-close sync runs in the background so the library stays usable
    // while Wi-Fi comes up; ruelled serves one request at a time, so a later
    // foreground request simply waits for it.
    let mut background_sync: Option<std::sync::mpsc::Receiver<Result<DaemonResponse, String>>> =
        None;
    let mut manual_sync: Option<std::sync::mpsc::Receiver<Result<DaemonResponse, String>>> = None;
    let mut status_rx: Option<std::sync::mpsc::Receiver<Result<DaemonResponse, String>>> = None;
    let mut pending: Vec<PendingOp> = Vec::new();
    let mut usb_pending = false;
    let mut last_progress_poll = Instant::now();
    let mut reload_pending = false;
    let mut last_input = Instant::now();
    let mut initial_reindex = InitialReindex {
        done: !shell.state.books.is_empty(),
        attempts: 0,
        retry_at: shell.state.books.is_empty().then(Instant::now),
    };

    loop {
        let events = if usb_pending {
            Vec::new()
        } else {
            input.poll_events()
        };
        let had_events = !events.is_empty();
        if had_events || manual_sync.is_some() || !pending.is_empty() {
            last_input = Instant::now();
        }
        if !usb_pending && last_input.elapsed() >= AUTO_SLEEP {
            sleep_until_woken(
                &mut shell,
                &mut display,
                &mut controls,
                &mut input,
                &socket_path,
            );
            last_input = Instant::now();
        }
        for (at_ms, ev) in events {
            if usb_pending {
                break; // the store is detached
            }
            match ev {
                InputEvent::CoverClosed | InputEvent::ButtonPress(HardwareButton::Power) => {
                    sleep_until_woken(
                        &mut shell,
                        &mut display,
                        &mut controls,
                        &mut input,
                        &socket_path,
                    );
                    last_input = Instant::now();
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
                                        let req = DaemonRequest::SyncNow {
                                            reason: SyncReason::BookClosed,
                                        };
                                        background_sync = Some(spawn_ipc(
                                            &socket_path,
                                            req.clone(),
                                            ipc_timeout_for(&req),
                                            &waker,
                                        ));
                                    }
                                }
                                ShellSignal::RequestSync { reason } => {
                                    if manual_sync.is_none() {
                                        manual_sync = Some(spawn_ipc(
                                            &socket_path,
                                            DaemonRequest::SyncNow { reason },
                                            ipc_timeout_for(&DaemonRequest::SyncNow { reason }),
                                            &waker,
                                        ));
                                        last_progress_poll = Instant::now();
                                    }
                                }
                                ShellSignal::RequestCancelSync => {
                                    queue_op(
                                        &mut pending,
                                        PendingKind::CancelSync,
                                        DaemonRequest::CancelSync,
                                        &socket_path,
                                        &waker,
                                    );
                                }
                                ShellSignal::RequestStartPair {
                                    server_url,
                                    device_name,
                                } => {
                                    queue_op(
                                        &mut pending,
                                        PendingKind::StartPair,
                                        DaemonRequest::StartPair {
                                            server_url,
                                            device_name,
                                        },
                                        &socket_path,
                                        &waker,
                                    );
                                }
                                ShellSignal::RequestPollPair {
                                    server_url,
                                    pair_id,
                                } => {
                                    queue_op(
                                        &mut pending,
                                        PendingKind::PollPair,
                                        DaemonRequest::PollPair {
                                            server_url,
                                            pair_id,
                                        },
                                        &socket_path,
                                        &waker,
                                    );
                                }
                                ShellSignal::RequestUnpair => {
                                    queue_op(
                                        &mut pending,
                                        PendingKind::Unpair,
                                        DaemonRequest::Unpair,
                                        &socket_path,
                                        &waker,
                                    );
                                }
                                ShellSignal::RequestDownloadBook { book_id } => {
                                    queue_op(
                                        &mut pending,
                                        PendingKind::DownloadBook {
                                            book_id: book_id.clone(),
                                            from: shell.state.screen,
                                        },
                                        DaemonRequest::DownloadBook { book_id },
                                        &socket_path,
                                        &waker,
                                    );
                                }
                                ShellSignal::RequestUsbConnect => {
                                    if !usb_pending {
                                        shell.render_usb_screen(&mut display);
                                        if let Err(e) = shell.state.store.detach_for_usb() {
                                            eprintln!(
                                                "ruelle-shell: warning detaching store for USB: {e}"
                                            );
                                        }
                                        usb_pending = true;
                                        queue_op(
                                            &mut pending,
                                            PendingKind::UsbConnect,
                                            DaemonRequest::UsbConnect,
                                            &socket_path,
                                            &waker,
                                        );
                                    }
                                }
                                ShellSignal::RequestWifiListSaved => {
                                    queue_op(
                                        &mut pending,
                                        PendingKind::WifiListSaved,
                                        DaemonRequest::WifiListSaved,
                                        &socket_path,
                                        &waker,
                                    );
                                }
                                ShellSignal::RequestWifiScan => {
                                    queue_op(
                                        &mut pending,
                                        PendingKind::WifiScan,
                                        DaemonRequest::WifiScan,
                                        &socket_path,
                                        &waker,
                                    );
                                }
                                ShellSignal::RequestWifiConnect { ssid, password } => {
                                    queue_op(
                                        &mut pending,
                                        PendingKind::WifiConnect,
                                        DaemonRequest::WifiConnect { ssid, password },
                                        &socket_path,
                                        &waker,
                                    );
                                }
                                ShellSignal::RequestCheckUpdate => {
                                    queue_op(
                                        &mut pending,
                                        PendingKind::CheckUpdate,
                                        DaemonRequest::CheckUpdate,
                                        &socket_path,
                                        &waker,
                                    );
                                }
                                ShellSignal::RequestInstallUpdate { version } => {
                                    queue_op(
                                        &mut pending,
                                        PendingKind::InstallUpdate,
                                        DaemonRequest::InstallUpdate { version },
                                        &socket_path,
                                        &waker,
                                    );
                                }
                                ShellSignal::RequestReindexBooks => {
                                    queue_op(
                                        &mut pending,
                                        PendingKind::ReindexBooks { initial: false },
                                        DaemonRequest::ReindexBooks,
                                        &socket_path,
                                        &waker,
                                    );
                                }
                                ShellSignal::RequestExportMarkdown => {
                                    queue_op(
                                        &mut pending,
                                        PendingKind::ExportMarkdown,
                                        DaemonRequest::ExportMarkdown {
                                            output_path: "/mnt/onboard/Ruelle-Highlights.md".into(),
                                        },
                                        &socket_path,
                                        &waker,
                                    );
                                }
                                ShellSignal::RequestRevertToNickel => {
                                    queue_op(
                                        &mut pending,
                                        PendingKind::RevertToNickel,
                                        DaemonRequest::RevertToNickel,
                                        &socket_path,
                                        &waker,
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
        if had_events {
            // Handling an event can take long (a USB session, for example).
            last_input = Instant::now();
        }

        // First re-index on a fresh library: ask the daemon off the UI thread.
        if !initial_reindex.done
            && !pending
                .iter()
                .any(|p| matches!(&p.kind, PendingKind::ReindexBooks { initial: true }))
        {
            if let Some(at) = initial_reindex.retry_at {
                if Instant::now() >= at {
                    initial_reindex.retry_at = None;
                    initial_reindex.attempts += 1;
                    queue_op(
                        &mut pending,
                        PendingKind::ReindexBooks { initial: true },
                        DaemonRequest::ReindexBooks,
                        &socket_path,
                        &waker,
                    );
                }
            }
        }

        // Drain finished shell IPC operations.
        // During a USB session the store is detached and the USB screen must
        // stay: every other result waits until the session ends.
        let usb_before = usb_pending;
        let mut i = 0;
        while i < pending.len() {
            if usb_pending && !matches!(pending[i].kind, PendingKind::UsbConnect) {
                i += 1;
                continue;
            }
            match pending[i].rx.try_recv() {
                Ok(result) => {
                    let op = pending.remove(i);
                    if let Some(exit) = apply_daemon_result(
                        &mut shell,
                        &mut display,
                        op.kind,
                        result,
                        &mut manual_sync,
                        &mut status_rx,
                        &mut initial_reindex,
                        &mut usb_pending,
                        &mut reload_pending,
                        db_path.parent().unwrap_or(Path::new(".")),
                    ) {
                        return Ok(exit);
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => i += 1,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    let op = pending.remove(i);
                    if let Some(exit) = apply_daemon_result(
                        &mut shell,
                        &mut display,
                        op.kind,
                        Err("background service stopped".into()),
                        &mut manual_sync,
                        &mut status_rx,
                        &mut initial_reindex,
                        &mut usb_pending,
                        &mut reload_pending,
                        db_path.parent().unwrap_or(Path::new(".")),
                    ) {
                        return Ok(exit);
                    }
                }
            }
        }

        if usb_before && !usb_pending {
            let _ = input.poll_events(); // taps on the USB screen
            last_input = Instant::now();
            waker.wake(); // handle the results that waited
        }

        if !usb_pending {
            shell.poll_background(&mut display);
        }
        if let Some(rx) = manual_sync.as_ref().filter(|_| !usb_pending) {
            match rx.try_recv() {
                Ok(result) => {
                    manual_sync = None;
                    status_rx = None;
                    match result {
                        Ok(DaemonResponse::Ok {
                            sync: Some(summary),
                            ..
                        }) => {
                            shell.state.finish_sync(&summary);
                            reload_library(&mut shell, &mut reload_pending);
                            shell.state.last_sync_label = chrono::Utc::now().to_rfc3339();
                        }
                        Ok(DaemonResponse::Ok { .. }) => {
                            shell.state.sync_in_progress = false;
                            shell.state.sync_progress_label = None;
                            reload_library(&mut shell, &mut reload_pending);
                        }
                        Ok(DaemonResponse::Error { message }) => {
                            shell.state.fail_sync(message);
                        }
                        Err(e) => {
                            shell.state.fail_sync(e);
                        }
                    }
                    shell.render(&mut display, RefreshMode::Partial);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    if let Some(status) = &status_rx {
                        match status.try_recv() {
                            Ok(Ok(DaemonResponse::Ok {
                                sync_progress: Some(label),
                                ..
                            })) => {
                                if shell.state.set_sync_progress(Some(label.as_str()))
                                    && shell.state.screen == Screen::Sync
                                {
                                    shell.render(&mut display, RefreshMode::Partial);
                                }
                                status_rx = None;
                            }
                            Ok(_) => status_rx = None,
                            Err(std::sync::mpsc::TryRecvError::Empty) => {}
                            Err(std::sync::mpsc::TryRecvError::Disconnected) => status_rx = None,
                        }
                    }
                    if status_rx.is_none() && last_progress_poll.elapsed() >= PROGRESS_POLL {
                        last_progress_poll = Instant::now();
                        let req = DaemonRequest::Status;
                        status_rx = Some(spawn_ipc(
                            &socket_path,
                            req.clone(),
                            ipc_timeout_for(&req),
                            &waker,
                        ));
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    manual_sync = None;
                    status_rx = None;
                    shell.state.fail_sync("background service stopped");
                    shell.render(&mut display, RefreshMode::Partial);
                }
            }
        }
        if let Some(rx) = background_sync.as_ref().filter(|_| !usb_pending) {
            match rx.try_recv() {
                Ok(result) => {
                    background_sync = None;
                    if let Ok(DaemonResponse::Ok { sync, .. }) = result {
                        if let Some(summary) = sync {
                            shell.state.record_sync_summary(&summary);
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
        if reload_pending && !usb_pending && !shell.state.screen.in_book() {
            reload_pending = false;
            if shell.state.reload_from_store().is_ok() {
                shell.render(&mut display, RefreshMode::Partial);
            }
        }
        if last_beat.elapsed() >= HEARTBEAT_EVERY {
            heartbeat(120);
            controls.update_indicator_led();
            last_beat = Instant::now();
        }

        let now = Instant::now();
        let timeout = loop_timeout(
            now,
            &Timers {
                last_beat,
                last_input,
                usb: usb_pending,
                // An outstanding question wakes the loop with its answer.
                progress_poll: (manual_sync.is_some() && status_rx.is_none())
                    .then_some(last_progress_poll),
                reindex_at: initial_reindex.retry_at.filter(|_| !initial_reindex.done),
                pdf_work: !usb_pending && pdf_work_pending(&shell),
                search_work: !usb_pending && shell.state.has_pending_search(),
            },
        );
        let wait_fds = if usb_pending { Vec::new() } else { input.fds() };
        if wait_ready(&wait_fds, Some(wake.read_fd()), timeout).is_err() {
            thread::sleep(timeout.min(Duration::from_millis(50)));
        }
        wake.drain();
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
    use std::os::unix::net::UnixListener;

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

    fn idle_timers(now: Instant) -> Timers {
        Timers {
            last_beat: now,
            last_input: now,
            usb: false,
            progress_poll: None,
            reindex_at: None,
            pdf_work: false,
            search_work: false,
        }
    }

    #[test]
    fn the_loop_sleeps_until_the_next_heartbeat_when_idle() {
        let now = Instant::now();
        assert_eq!(loop_timeout(now, &idle_timers(now)), HEARTBEAT_EVERY);
    }

    #[test]
    fn the_loop_wakes_for_each_timer() {
        let now = Instant::now();
        let poll = Timers {
            progress_poll: Some(now),
            ..idle_timers(now)
        };
        assert_eq!(loop_timeout(now, &poll), PROGRESS_POLL);
        let pdf = Timers {
            pdf_work: true,
            ..idle_timers(now)
        };
        assert_eq!(loop_timeout(now, &pdf), Duration::from_millis(30));
        let search = Timers {
            search_work: true,
            ..idle_timers(now)
        };
        assert_eq!(loop_timeout(now, &search), Duration::from_millis(30));
        let reindex = Timers {
            reindex_at: Some(now + Duration::from_millis(250)),
            ..idle_timers(now)
        };
        assert_eq!(loop_timeout(now, &reindex), Duration::from_millis(250));
    }

    #[test]
    fn a_usb_session_only_keeps_the_heartbeat() {
        let start = Instant::now();
        let now = start + AUTO_SLEEP * 2;
        let usb = Timers {
            last_beat: now,
            last_input: start,
            usb: true,
            progress_poll: Some(start),
            reindex_at: Some(start),
            pdf_work: true,
            search_work: true,
        };
        assert_eq!(loop_timeout(now, &usb), HEARTBEAT_EVERY);
    }

    #[test]
    fn a_broken_descriptor_does_not_make_the_loop_spin() {
        let wake = WakePipe::new().unwrap();
        let (read, write) = (wake.read, wake.write);
        drop(write); // hang-up without data
        let started = Instant::now();
        assert!(!wait_ready(&[read.as_raw_fd()], None, Duration::from_secs(5)).unwrap());
        assert!(started.elapsed() >= Duration::from_millis(45));
    }

    #[test]
    fn idle_wait_blocks_until_the_timeout_instead_of_spinning() {
        let started = Instant::now();
        let ready = wait_ready(&[], None, Duration::from_millis(200)).unwrap();
        assert!(!ready);
        assert!(
            started.elapsed() >= Duration::from_millis(180),
            "poll must sleep, not spin"
        );
    }

    #[test]
    fn idle_loop_wakes_only_at_the_deadline() {
        let wake = WakePipe::new().unwrap();
        let started = Instant::now();
        let deadline = started + Duration::from_millis(250);
        let mut wakeups = 0;
        while Instant::now() < deadline {
            let timeout = deadline.saturating_duration_since(Instant::now());
            wait_ready(&[], Some(wake.read_fd()), timeout).unwrap();
            wakeups += 1;
        }
        assert!(wakeups <= 1, "idle loop woke {wakeups} times in 250 ms");
    }

    #[test]
    fn wait_wakes_at_once_for_input_or_wake_pipe() {
        let wake = WakePipe::new().unwrap();
        let waker = wake.waker();
        let started = Instant::now();
        let worker = thread::spawn(move || {
            thread::sleep(Duration::from_millis(60));
            waker.wake();
        });
        assert!(wait_ready(&[], Some(wake.read_fd()), Duration::from_secs(5)).unwrap());
        worker.join().unwrap();
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn ipc_recovers_from_missing_dead_slow_garbage_and_restarted_daemon() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("ruelled.sock");

        // Socket missing.
        let err =
            send_daemon_ipc_with_timeout(&sock, &DaemonRequest::Status, Duration::from_millis(500))
                .unwrap_err();
        assert!(
            err.contains("not running") || err.contains("unreachable"),
            "{err}"
        );

        // Daemon accepts and closes without an answer.
        {
            let listener = UnixListener::bind(&sock).unwrap();
            let server = thread::spawn(move || {
                let (stream, _) = listener.accept().unwrap();
                drop(stream);
            });
            let err = send_daemon_ipc_with_timeout(
                &sock,
                &DaemonRequest::Status,
                Duration::from_millis(500),
            )
            .unwrap_err();
            assert!(
                err.contains("stopped") || err.contains("did not answer"),
                "{err}"
            );
            server.join().unwrap();
        }

        // Daemon answers garbage.
        let _ = std::fs::remove_file(&sock);
        {
            let listener = UnixListener::bind(&sock).unwrap();
            let server = thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                // Closing with an unread request would reset the connection.
                let mut line = String::new();
                let _ = BufReader::new(stream.try_clone().unwrap()).read_line(&mut line);
                let _ = writeln!(stream, "not json at all");
            });
            let err = send_daemon_ipc_with_timeout(
                &sock,
                &DaemonRequest::Status,
                Duration::from_millis(500),
            )
            .unwrap_err();
            assert!(err.contains("invalid answer"), "{err}");
            server.join().unwrap();
        }

        // Slow daemon times out without blocking the caller forever.
        let _ = std::fs::remove_file(&sock);
        {
            let listener = UnixListener::bind(&sock).unwrap();
            let (done_tx, done_rx) = std::sync::mpsc::channel();
            let server = thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                let _ = BufReader::new(stream.try_clone().unwrap()).read_line(&mut line);
                let _ = done_rx.recv_timeout(Duration::from_secs(2));
                let _ = writeln!(stream, "{{\"status\":\"ok\",\"message\":\"late\"}}");
            });
            let started = Instant::now();
            let err = send_daemon_ipc_with_timeout(
                &sock,
                &DaemonRequest::Status,
                Duration::from_millis(150),
            )
            .unwrap_err();
            assert!(err.contains("in time"), "{err}");
            assert!(started.elapsed() < Duration::from_secs(1));
            let _ = done_tx.send(());
            server.join().unwrap();
        }

        // A restarted daemon answers the next request on the same socket path.
        let _ = std::fs::remove_file(&sock);
        let listener = UnixListener::bind(&sock).unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            let _ = BufReader::new(stream.try_clone().unwrap()).read_line(&mut line);
            let _ = writeln!(stream, "{{\"status\":\"ok\",\"message\":\"ruelled v0\"}}");
        });
        let resp =
            send_daemon_ipc_with_timeout(&sock, &DaemonRequest::Status, Duration::from_millis(500))
                .unwrap();
        assert!(matches!(resp, DaemonResponse::Ok { .. }));
        server.join().unwrap();
    }
}
