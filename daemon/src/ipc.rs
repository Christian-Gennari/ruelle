//! Local Unix domain socket IPC between `ruelle-shell` (zero network access)
//! and `ruelled` (the sole process allowed to open network connections).

use crate::boot;
use crate::sync::{DaemonPaths, ForceOff, RadioGate, SyncClient};
use crate::usb::{reindex_books_dir, run_usb_handoff, ScriptUsbStorageDriver};
use ruelle_core::store::RuelleStore;
use ruelle_protocol::{DaemonRequest, DaemonResponse};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::panic::AssertUnwindSafe;
use std::path::Path;
use std::time::Duration;

use std::sync::{mpsc, Arc, Mutex};
use std::thread;

/// An accepted client must send its one request line within this time.
const IPC_READ_TIMEOUT: Duration = Duration::from_secs(10);
/// A client that stops reading must not block the worker forever.
const IPC_WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// Largest accepted request line (a sync request with many notes is far smaller).
const MAX_IPC_REQUEST_BYTES: usize = 4 * 1024 * 1024;

fn ok_response(message: impl Into<String>) -> DaemonResponse {
    DaemonResponse::Ok {
        message: message.into(),
        pair: None,
        pair_poll: None,
        sync: None,
        sync_progress: None,
        wifi_networks: Vec::new(),
        update: None,
    }
}

pub fn handle_request<R: RadioGate>(
    req: DaemonRequest,
    client: &SyncClient,
    radio: &mut R,
    store: &mut RuelleStore,
    paths: &DaemonPaths,
) -> DaemonResponse {
    match req {
        DaemonRequest::Status => {
            let paired = store.get_kv("paired").ok().flatten().as_deref() == Some("1");
            let pending = store.dirty_annotations().map(|v| v.len()).unwrap_or(0);
            DaemonResponse::Ok {
                message: format!(
                    "ruelled v{} ({}, {} dirty annotations)",
                    env!("CARGO_PKG_VERSION"),
                    if paired { "paired" } else { "unpaired" },
                    pending
                ),
                pair: None,
                pair_poll: None,
                sync: None,
                sync_progress: client.current_progress(),
                wifi_networks: Vec::new(),
                update: None,
            }
        }
        DaemonRequest::RadioOff => {
            client.request_cancel();
            match radio.force_off_handle()() {
                Ok(()) => ok_response("Wi-Fi is off"),
                Err(message) => DaemonResponse::Error { message },
            }
        }
        DaemonRequest::CancelSync => {
            client.request_cancel();
            ok_response("Cancelling sync…")
        }
        DaemonRequest::StartPair {
            server_url,
            device_name,
        } => match client.start_pair(radio, &server_url, &device_name, "ed25519:ruelle-kobo") {
            Ok(pair) => DaemonResponse::Ok {
                message: format!("Pairing code {} ready", pair.code),
                pair: Some(pair),
                pair_poll: None,
                sync: None,
                sync_progress: None,
                wifi_networks: Vec::new(),
                update: None,
            },
            Err(e) => DaemonResponse::Error {
                message: e.to_string(),
            },
        },
        DaemonRequest::PollPair {
            server_url,
            pair_id,
        } => {
            let device_name = store
                .get_kv("device_name")
                .ok()
                .flatten()
                .unwrap_or_else(|| "Kobo Ruelle".into());
            match client.poll_pair(radio, store, &server_url, &device_name, &pair_id) {
                Ok(poll) => DaemonResponse::Ok {
                    message: format!("Pairing status: {}", poll.status),
                    pair: None,
                    pair_poll: Some(poll),
                    sync: None,
                    sync_progress: None,
                    wifi_networks: Vec::new(),
                    update: None,
                },
                Err(e) => DaemonResponse::Error {
                    message: e.to_string(),
                },
            }
        }
        DaemonRequest::SyncNow { reason } => match client.sync_all(radio, store, reason) {
            Ok(summary) => {
                let message = if summary.cancelled {
                    format!("Sync cancelled ({} downloaded)", summary.books_downloaded)
                } else if let Some(ref notice) = summary.low_space_notice {
                    notice.clone()
                } else {
                    "Sync complete".into()
                };
                DaemonResponse::Ok {
                    message,
                    pair: None,
                    pair_poll: None,
                    sync: Some(summary),
                    sync_progress: None,
                    wifi_networks: Vec::new(),
                    update: None,
                }
            }
            Err(e) => DaemonResponse::Error {
                message: e.to_string(),
            },
        },
        DaemonRequest::DownloadBook { book_id } => {
            match client.download_book(radio, store, &book_id) {
                Ok(path) => ok_response(format!("Downloaded to {}", path.display())),
                Err(e) => DaemonResponse::Error {
                    message: e.to_string(),
                },
            }
        }
        DaemonRequest::ExportMarkdown { output_path } => match store.export_highlights_markdown() {
            Ok(md) => match fs::write(&output_path, md) {
                Ok(()) => ok_response(format!("Exported highlights to {output_path}")),
                Err(e) => DaemonResponse::Error {
                    message: e.to_string(),
                },
            },
            Err(e) => DaemonResponse::Error {
                message: e.to_string(),
            },
        },
        DaemonRequest::Unpair => match client.unpair(store) {
            Ok(()) => ok_response("Device unpaired"),
            Err(e) => DaemonResponse::Error {
                message: e.to_string(),
            },
        },
        DaemonRequest::UsbConnect => {
            let script = std::env::var("RUELLE_USB_SCRIPT")
                .unwrap_or_else(|_| ScriptUsbStorageDriver::DEFAULT_SCRIPT.into());
            let mut driver = ScriptUsbStorageDriver::new(script);
            match run_usb_handoff(store, paths, &mut driver) {
                Ok(report) => ok_response(format!(
                    "USB session complete: {} scanned ({} new, {} updated)",
                    report.scanned_files, report.new_books, report.updated_books
                )),
                Err(message) => DaemonResponse::Error { message },
            }
        }
        DaemonRequest::ReindexBooks => match reindex_books_dir(store, &paths.books_dir) {
            Ok(report) => ok_response(format!(
                "Indexed {} books ({} new, {} updated, {} skipped)",
                report.scanned_files, report.new_books, report.updated_books, report.skipped_files
            )),
            Err(message) => DaemonResponse::Error { message },
        },
        DaemonRequest::CheckUpdate => {
            match crate::update::check(radio, env!("CARGO_PKG_VERSION")) {
                Ok(info) => {
                    let message = if info.available {
                        format!("Ruelle {} available", info.latest)
                    } else {
                        "Ruelle is up to date".to_string()
                    };
                    DaemonResponse::Ok {
                        message,
                        pair: None,
                        pair_poll: None,
                        sync: None,
                        sync_progress: None,
                        wifi_networks: Vec::new(),
                        update: Some(info),
                    }
                }
                Err(message) => DaemonResponse::Error { message },
            }
        }
        DaemonRequest::InstallUpdate { version } => match crate::update::install(
            radio,
            &paths.data_dir,
            env!("CARGO_PKG_VERSION"),
            &version,
        ) {
            Ok(message) => ok_response(message),
            Err(message) => DaemonResponse::Error { message },
        },
        DaemonRequest::RevertToNickel => match boot::request_revert(&paths.data_dir) {
            Ok(()) => {
                ok_response("Ruelle takeover disabled; stock Kobo Nickel will start on next boot.")
            }
            Err(message) => DaemonResponse::Error { message },
        },
        DaemonRequest::WifiListSaved => match radio.saved_networks() {
            Ok(nets) => DaemonResponse::Ok {
                message: if nets.is_empty() {
                    "No saved Wi-Fi networks yet".into()
                } else {
                    format!("{} saved network(s)", nets.len())
                },
                pair: None,
                pair_poll: None,
                sync: None,
                sync_progress: None,
                wifi_networks: nets,
                update: None,
            },
            Err(message) => DaemonResponse::Error { message },
        },
        DaemonRequest::WifiScan => match radio.scan_networks() {
            Ok(nets) => DaemonResponse::Ok {
                message: if nets.is_empty() {
                    "No Wi-Fi networks found nearby".into()
                } else {
                    format!("Found {} nearby network(s) · radio turned off", nets.len())
                },
                pair: None,
                pair_poll: None,
                sync: None,
                sync_progress: None,
                wifi_networks: nets,
                update: None,
            },
            Err(message) => DaemonResponse::Error { message },
        },
        DaemonRequest::WifiConnect { ssid, password } => {
            match radio.connect_network(&ssid, &password) {
                Ok(message) => {
                    let saved = radio.saved_networks().unwrap_or_default();
                    DaemonResponse::Ok {
                        message,
                        pair: None,
                        pair_poll: None,
                        sync: None,
                        sync_progress: None,
                        wifi_networks: saved,
                        update: None,
                    }
                }
                Err(message) => DaemonResponse::Error { message },
            }
        }
    }
}

fn write_response(stream: &mut UnixStream, resp: &DaemonResponse) -> std::io::Result<()> {
    let encoded = serde_json::to_string(resp)
        .unwrap_or_else(|_| "{\"status\":\"error\",\"message\":\"serialization failure\"}".into());
    stream.write_all(encoded.as_bytes())?;
    stream.write_all(b"\n")?;
    stream.flush()
}

fn read_request_line(stream: &UnixStream) -> std::io::Result<String> {
    let clone = stream.try_clone()?;
    let mut limited = BufReader::new(clone.take((MAX_IPC_REQUEST_BYTES + 1) as u64));
    let mut line = String::new();
    let read = limited.read_line(&mut line)?;
    if read == 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "empty request",
        ));
    }
    if line.len() > MAX_IPC_REQUEST_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "request too long",
        ));
    }
    Ok(line)
}

/// Handle a single newline-delimited JSON IPC request on an accepted stream.
pub fn serve_one<R: RadioGate>(
    listener: &UnixListener,
    client: &SyncClient,
    radio: &mut R,
    store: &mut RuelleStore,
    paths: &DaemonPaths,
) -> std::io::Result<()> {
    let (mut stream, _) = listener.accept()?;
    let _ = stream.set_read_timeout(Some(IPC_READ_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IPC_WRITE_TIMEOUT));
    let line = read_request_line(&stream)?;
    let resp = match serde_json::from_str::<DaemonRequest>(line.trim()) {
        Ok(req) => handle_request(req, client, radio, store, paths),
        Err(e) => DaemonResponse::Error {
            message: format!("invalid request json: {e}"),
        },
    };
    write_response(&mut stream, &resp)
}

fn handle_connection(
    mut stream: UnixStream,
    tx: mpsc::Sender<(DaemonRequest, UnixStream)>,
    client: Arc<SyncClient>,
    force_off: Arc<Mutex<ForceOff>>,
) {
    let _ = stream.set_read_timeout(Some(IPC_READ_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IPC_WRITE_TIMEOUT));
    let line = match read_request_line(&stream) {
        Ok(line) => line,
        Err(e) => {
            eprintln!("ruelled ipc read error: {e}");
            if e.kind() == std::io::ErrorKind::InvalidData {
                let message = if e.to_string().contains("request too long") {
                    "invalid request json: request too long"
                } else {
                    "invalid request json"
                };
                let _ = write_response(
                    &mut stream,
                    &DaemonResponse::Error {
                        message: message.into(),
                    },
                );
            }
            return;
        }
    };
    match serde_json::from_str::<DaemonRequest>(line.trim()) {
        Ok(DaemonRequest::CancelSync) => {
            client.request_cancel();
            let _ = write_response(&mut stream, &ok_response("Cancelling sync…"));
        }
        Ok(DaemonRequest::RadioOff) => {
            client.request_cancel();
            let result = {
                let guard = force_off.lock().unwrap_or_else(|e| e.into_inner());
                guard()
            };
            let resp = match result {
                Ok(()) => ok_response("Wi-Fi is off"),
                Err(message) => DaemonResponse::Error { message },
            };
            let _ = write_response(&mut stream, &resp);
        }
        Ok(DaemonRequest::Status) => {
            let progress = client.current_progress();
            let resp = DaemonResponse::Ok {
                message: progress
                    .clone()
                    .unwrap_or_else(|| format!("ruelled v{}", env!("CARGO_PKG_VERSION"))),
                pair: None,
                pair_poll: None,
                sync: None,
                sync_progress: progress,
                wifi_networks: Vec::new(),
                update: None,
            };
            let _ = write_response(&mut stream, &resp);
        }
        Ok(req) => {
            if let Err(e) = tx.send((req, stream)) {
                let (_, mut stream) = e.0;
                let _ = write_response(
                    &mut stream,
                    &DaemonResponse::Error {
                        message: "ruelled is shutting down".into(),
                    },
                );
            }
        }
        Err(e) => {
            let _ = write_response(
                &mut stream,
                &DaemonResponse::Error {
                    message: format!("invalid request json: {e}"),
                },
            );
        }
    }
}

/// Run the daemon IPC accept loop with a serialized worker for radio/store
/// operations so `CancelSync`, `RadioOff` and `Status` (live download progress) answer
/// immediately while a large sync is running (#82). Each connection is read on
/// its own thread, so a slow or stuck client never blocks other clients.
pub fn serve_loop<R: RadioGate + Send + 'static>(
    listener: UnixListener,
    client: Arc<SyncClient>,
    mut radio: R,
    mut store: RuelleStore,
    paths: DaemonPaths,
) {
    let (tx, rx) = mpsc::channel::<(DaemonRequest, UnixStream)>();
    let worker_client = Arc::clone(&client);
    let force_off = Arc::new(Mutex::new(radio.force_off_handle()));
    thread::spawn(move || {
        while let Ok((req, mut stream)) = rx.recv() {
            let resp = match std::panic::catch_unwind(AssertUnwindSafe(|| {
                handle_request(req, &worker_client, &mut radio, &mut store, &paths)
            })) {
                Ok(resp) => resp,
                Err(_) => {
                    eprintln!("ruelled ipc request panicked");
                    DaemonResponse::Error {
                        message: "daemon request failed".into(),
                    }
                }
            };
            if let Err(e) = write_response(&mut stream, &resp) {
                eprintln!("ruelled ipc write error: {e}");
            }
        }
    });

    for incoming in listener.incoming() {
        let stream = match incoming {
            Ok(s) => s,
            Err(e) => {
                eprintln!("ruelled ipc accept error: {e}");
                continue;
            }
        };
        let tx = tx.clone();
        let client = Arc::clone(&client);
        let force_off = Arc::clone(&force_off);
        thread::spawn(move || handle_connection(stream, tx, client, force_off));
    }
}

/// Client helper used by `ruelle-shell` (and tests) to send a request over the
/// local Unix domain socket.
pub fn send_request<P: AsRef<Path>>(
    socket_path: P,
    req: &DaemonRequest,
) -> std::io::Result<DaemonResponse> {
    let mut stream = UnixStream::connect(socket_path)?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30 * 60)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
    let encoded = serde_json::to_string(req)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    stream.write_all(encoded.as_bytes())?;
    stream.write_all(b"\n")?;
    stream.flush()?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    if line.trim().is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "daemon closed the connection",
        ));
    }
    serde_json::from_str(line.trim())
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}
