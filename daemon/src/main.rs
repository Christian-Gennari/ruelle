//! `ruelled` — Ruelle OS background daemon (sole owner of network I/O,
//! Nostos sync, Wi-Fi radio gating, and USB mass storage handoff).

use ruelle_core::store::RuelleStore;
use ruelle_protocol::SyncReason;
use ruelled::ipc::serve_loop;
use ruelled::sync::{DaemonPaths, ForceOff, NoopRadioGate, RadioGate, SyncClient};
use ruelled::wifi::KoboWifiGate;
use std::fs;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::sync::Arc;

enum ActiveRadio {
    Kobo(KoboWifiGate),
    Noop(NoopRadioGate),
}

impl RadioGate for ActiveRadio {
    fn power_on(&mut self) -> Result<(), String> {
        match self {
            Self::Kobo(g) => g.power_on(),
            Self::Noop(g) => g.power_on(),
        }
    }

    fn power_off(&mut self) -> Result<(), String> {
        match self {
            Self::Kobo(g) => g.power_off(),
            Self::Noop(g) => g.power_off(),
        }
    }

    fn force_off_handle(&self) -> ForceOff {
        match self {
            Self::Kobo(g) => g.force_off_handle(),
            Self::Noop(g) => g.force_off_handle(),
        }
    }

    fn saved_networks(&self) -> Result<Vec<ruelle_protocol::WifiNetworkDto>, String> {
        match self {
            Self::Kobo(g) => g.saved_networks(),
            Self::Noop(g) => g.saved_networks(),
        }
    }

    fn scan_networks(&mut self) -> Result<Vec<ruelle_protocol::WifiNetworkDto>, String> {
        match self {
            Self::Kobo(g) => g.scan_networks(),
            Self::Noop(g) => g.scan_networks(),
        }
    }

    fn connect_network(&mut self, ssid: &str, password: &str) -> Result<String, String> {
        match self {
            Self::Kobo(g) => g.connect_network(ssid, password),
            Self::Noop(g) => g.connect_network(ssid, password),
        }
    }
}

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    let mut data_dir = PathBuf::from("/mnt/onboard/.adds/ruelle");
    let mut books_dir = PathBuf::from("/mnt/onboard/Books");
    let mut socket_path = PathBuf::from("/tmp/ruelled.sock");
    let mut wifi_script = PathBuf::from(KoboWifiGate::DEFAULT_SCRIPT);
    let mut disable_wifi_gate = false;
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
            "--wifi-script" if i + 1 < args.len() => {
                wifi_script = PathBuf::from(&args[i + 1]);
                i += 2;
            }
            "--no-wifi-gate" => {
                disable_wifi_gate = true;
                i += 1;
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
    // Finish or undo an interrupted in-app update before any binary or store
    // is used.
    if let Err(e) =
        ruelled::update::recover_interrupted_update(&paths.data_dir, std::path::Path::new("/etc"))
    {
        eprintln!("ruelled: update recovery failed: {e}");
    }
    let store = RuelleStore::open(paths.db_path()).map_err(|e| e.to_string())?;
    let client = Arc::new(SyncClient::new(paths.clone()));

    let mut radio = if !disable_wifi_gate && wifi_script.is_file() {
        let mut gate = KoboWifiGate::new(&wifi_script);
        // Enforce strict zero-radio-at-boot invariant
        if let Err(e) = gate.ensure_off_at_boot() {
            eprintln!("ruelled: boot wifi-off warning: {e}");
        }
        ActiveRadio::Kobo(gate)
    } else {
        ActiveRadio::Noop(NoopRadioGate)
    };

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
    serve_loop(listener, client, radio, store, paths);
    Ok(())
}
