//! Local Unix domain socket IPC between `ruelle-shell` (zero network access)
//! and `ruelled` (the sole process allowed to open network connections).

use crate::boot;
use crate::sync::{DaemonPaths, RadioGate, SyncClient};
use crate::usb::{reindex_books_dir, run_usb_handoff, ScriptUsbStorageDriver};
use ruelle_core::store::RuelleStore;
use ruelle_protocol::{DaemonRequest, DaemonResponse};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;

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
                wifi_networks: Vec::new(),
            }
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
                wifi_networks: Vec::new(),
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
                    wifi_networks: Vec::new(),
                },
                Err(e) => DaemonResponse::Error {
                    message: e.to_string(),
                },
            }
        }
        DaemonRequest::SyncNow { reason } => match client.sync_all(radio, store, reason) {
            Ok(summary) => DaemonResponse::Ok {
                message: "Sync complete".into(),
                pair: None,
                pair_poll: None,
                sync: Some(summary),
                wifi_networks: Vec::new(),
            },
            Err(e) => DaemonResponse::Error {
                message: e.to_string(),
            },
        },
        DaemonRequest::DownloadBook { book_id } => {
            match client.download_book(radio, store, &book_id) {
                Ok(path) => DaemonResponse::Ok {
                    message: format!("Downloaded to {}", path.display()),
                    pair: None,
                    pair_poll: None,
                    sync: None,
                    wifi_networks: Vec::new(),
                },
                Err(e) => DaemonResponse::Error {
                    message: e.to_string(),
                },
            }
        }
        DaemonRequest::ExportMarkdown { output_path } => match store.export_highlights_markdown() {
            Ok(md) => match fs::write(&output_path, md) {
                Ok(()) => DaemonResponse::Ok {
                    message: format!("Exported highlights to {output_path}"),
                    pair: None,
                    pair_poll: None,
                    sync: None,
                    wifi_networks: Vec::new(),
                },
                Err(e) => DaemonResponse::Error {
                    message: e.to_string(),
                },
            },
            Err(e) => DaemonResponse::Error {
                message: e.to_string(),
            },
        },
        DaemonRequest::Unpair => match client.unpair(store) {
            Ok(()) => DaemonResponse::Ok {
                message: "Device unpaired".into(),
                pair: None,
                pair_poll: None,
                sync: None,
                wifi_networks: Vec::new(),
            },
            Err(e) => DaemonResponse::Error {
                message: e.to_string(),
            },
        },
        DaemonRequest::UsbConnect => {
            let script = std::env::var("RUELLE_USB_SCRIPT")
                .unwrap_or_else(|_| ScriptUsbStorageDriver::DEFAULT_SCRIPT.into());
            let mut driver = ScriptUsbStorageDriver::new(script);
            match run_usb_handoff(store, paths, &mut driver) {
                Ok(report) => DaemonResponse::Ok {
                    message: format!(
                        "USB session complete: {} scanned ({} new, {} updated)",
                        report.scanned_files, report.new_books, report.updated_books
                    ),
                    pair: None,
                    pair_poll: None,
                    sync: None,
                    wifi_networks: Vec::new(),
                },
                Err(message) => DaemonResponse::Error { message },
            }
        }
        DaemonRequest::ReindexBooks => match reindex_books_dir(store, &paths.books_dir) {
            Ok(report) => DaemonResponse::Ok {
                message: format!(
                    "Indexed {} books ({} new, {} updated, {} skipped)",
                    report.scanned_files,
                    report.new_books,
                    report.updated_books,
                    report.skipped_files
                ),
                pair: None,
                pair_poll: None,
                sync: None,
                wifi_networks: Vec::new(),
            },
            Err(message) => DaemonResponse::Error { message },
        },
        DaemonRequest::RevertToNickel => match boot::request_revert(&paths.data_dir) {
            Ok(()) => DaemonResponse::Ok {
                message: "Ruelle takeover disabled; stock Kobo Nickel will start on next boot."
                    .into(),
                pair: None,
                pair_poll: None,
                sync: None,
                wifi_networks: Vec::new(),
            },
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
                wifi_networks: nets,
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
                wifi_networks: nets,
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
                        wifi_networks: saved,
                    }
                }
                Err(message) => DaemonResponse::Error { message },
            }
        }
    }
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
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let resp = match serde_json::from_str::<DaemonRequest>(line.trim()) {
        Ok(req) => handle_request(req, client, radio, store, paths),
        Err(e) => DaemonResponse::Error {
            message: format!("invalid request json: {e}"),
        },
    };
    let encoded = serde_json::to_string(&resp)
        .unwrap_or_else(|_| "{\"status\":\"error\",\"message\":\"serialization failure\"}".into());
    stream.write_all(encoded.as_bytes())?;
    stream.write_all(b"\n")?;
    stream.flush()
}

/// Client helper used by `ruelle-shell` (and tests) to send a request over the
/// local Unix domain socket.
pub fn send_request<P: AsRef<Path>>(
    socket_path: P,
    req: &DaemonRequest,
) -> std::io::Result<DaemonResponse> {
    let mut stream = UnixStream::connect(socket_path)?;
    let encoded = serde_json::to_string(req)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    stream.write_all(encoded.as_bytes())?;
    stream.write_all(b"\n")?;
    stream.flush()?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    serde_json::from_str(line.trim())
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}
