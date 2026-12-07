//! `ruelled` — Ruelle OS background daemon (sole owner of network I/O,
//! Nostos sync, Wi-Fi radio gating, and USB mass storage handoff).

use ruelle_core::store::RuelleStore;
use ruelle_protocol::SyncReason;
use ruelled::ipc::serve_one;
use ruelled::sync::{DaemonPaths, NoopRadioGate, SyncClient};
use std::fs;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    let mut data_dir = PathBuf::from("/mnt/onboard/.adds/ruelle");
    let mut books_dir = PathBuf::from("/mnt/onboard/Books");
    let mut socket_path = PathBuf::from("/tmp/ruelled.sock");
    let mut sync_once = false;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--version" => {
                println!("ruelled {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "--data-dir" if i + 1 < args.len() => {
                data_dir = PathBuf::from(&args[i + 1]);
                i += 2;
            }
            "--books-dir" if i + 1 < args.len() => {
                books_dir = PathBuf::from(&args[i + 1]);
                i += 2;
            }
            "--socket" if i + 1 < args.len() => {
                socket_path = PathBuf::from(&args[i + 1]);
                i += 2;
            }
            "--sync-once" => {
                sync_once = true;
                i += 1;
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }

    let paths = DaemonPaths {
        data_dir,
        books_dir,
    };
    let store = RuelleStore::open(paths.db_path()).map_err(|e| e.to_string())?;
    let client = SyncClient::new(paths.clone());
    let mut radio = NoopRadioGate;

    if sync_once {
        let summary = client
            .sync_all(&mut radio, &store, SyncReason::Manual)
            .map_err(|e| e.to_string())?;
        println!("{}", serde_json::to_string_pretty(&summary).unwrap());
        return Ok(());
    }

    if socket_path.exists() {
        let _ = fs::remove_file(&socket_path);
    }
    let listener = UnixListener::bind(&socket_path)
        .map_err(|e| format!("bind {}: {e}", socket_path.display()))?;
    loop {
        if let Err(e) = serve_one(&listener, &client, &mut radio, &store, &paths) {
            eprintln!("ruelled ipc error: {e}");
        }
    }
}
