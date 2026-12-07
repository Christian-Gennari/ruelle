//! `ruelle-shell` binary entry point (runs on real ARMv7 Kobo hardware or
//! headless smoke mode under `qemu-arm`).
//!
//! Strictly zero network I/O — all Nostos sync & system requests go to
//! `ruelled` over a local Unix domain socket (`/tmp/ruelled.sock`).

use ruelle_core::AppState;
use ruelle_platform::kobo::{detect, KoboControls, KoboDisplay, KoboInput};
use ruelle_platform::{
    DeviceProfile, Display, DisplaySpec, HardwareButton, HardwareControls, InputEvent, Rect,
    RefreshMode,
};
use ruelle_protocol::{DaemonRequest, DaemonResponse, SyncReason};
use ruelle_shell::{FontPack, Shell, ShellSignal};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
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

fn send_daemon_ipc(socket: &PathBuf, req: &DaemonRequest) -> Option<DaemonResponse> {
    let mut stream = UnixStream::connect(socket).ok()?;
    let encoded = serde_json::to_string(req).ok()?;
    stream.write_all(encoded.as_bytes()).ok()?;
    stream.write_all(b"\n").ok()?;
    stream.flush().ok()?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    serde_json::from_str(line.trim()).ok()
}

fn run_kobo_loop(db_path: PathBuf, socket_path: PathBuf) -> Result<(), String> {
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
                    shell.render(&mut display, RefreshMode::Full);
                    controls.suspend();
                    // Woke up from suspend-to-RAM: refresh battery & redraw page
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
                                    if let Some(DaemonResponse::Ok {
                                        sync: Some(summary),
                                        ..
                                    }) = send_daemon_ipc(
                                        &socket_path,
                                        &DaemonRequest::SyncNow {
                                            reason: SyncReason::Manual,
                                        },
                                    ) {
                                        shell.state.sync_steps = summary.steps;
                                        shell.state.last_sync_label = "Just now".into();
                                        shell.render(&mut display, RefreshMode::Partial);
                                    }
                                }
                                ShellSignal::RequestExportMarkdown => {
                                    let _ = send_daemon_ipc(
                                        &socket_path,
                                        &DaemonRequest::ExportMarkdown {
                                            output_path: "/mnt/onboard/Ruelle-Highlights.md".into(),
                                        },
                                    );
                                }
                                ShellSignal::RequestRevertToNickel => {
                                    let _ = send_daemon_ipc(
                                        &socket_path,
                                        &DaemonRequest::RevertToNickel,
                                    );
                                    return Ok(());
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
        if let Err(e) = run_kobo_loop(db, sock) {
            eprintln!("ruelle-shell fatal: {e}");
            std::process::exit(1);
        }
        return;
    }

    println!(
        "ruelle-shell {} — run via ruelle-sim on desktop, or pass --kobo / --detect / --smoke / --version",
        env!("CARGO_PKG_VERSION")
    );
}
