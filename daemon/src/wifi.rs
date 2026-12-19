//! Kobo Wi-Fi radio gating: guarantees the wireless chipset is powered down
//! at boot and torn down immediately after every sync/pairing session.

use crate::sync::{ForceOff, RadioGate};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Controls the Kobo Wi-Fi radio through a single platform script
/// (`/mnt/onboard/.adds/ruelle/scripts/wifi-ctl.sh`) that supports Mark 6–11
/// SoC families (i.MX6, Allwinner B300, MediaTek MT8113T).
#[derive(Debug, Clone)]
pub struct KoboWifiGate {
    script_path: PathBuf,
    active: bool,
    power_on_count: usize,
    power_off_count: usize,
}

impl KoboWifiGate {
    pub const DEFAULT_SCRIPT: &'static str = "/mnt/onboard/.adds/ruelle/scripts/wifi-ctl.sh";

    pub fn new<P: AsRef<Path>>(script_path: P) -> Self {
        Self {
            script_path: script_path.as_ref().to_path_buf(),
            active: false,
            power_on_count: 0,
            power_off_count: 0,
        }
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn stats(&self) -> (usize, usize) {
        (self.power_on_count, self.power_off_count)
    }

    /// Enforce strict radio-off at daemon boot before any user interaction.
    pub fn ensure_off_at_boot(&mut self) -> Result<(), String> {
        self.invoke("off")?;
        self.active = false;
        self.power_off_count += 1;
        Ok(())
    }

    fn invoke(&self, action: &str) -> Result<(), String> {
        let _ = self.invoke_output(action, &[])?;
        Ok(())
    }

    fn invoke_output(&self, action: &str, extra_args: &[&str]) -> Result<String, String> {
        if !self.script_path.is_file() {
            return Err(format!(
                "wifi control script missing at {}",
                self.script_path.display()
            ));
        }
        let mut cmd = Command::new("/bin/sh");
        cmd.arg(&self.script_path).arg(action);
        for arg in extra_args {
            cmd.arg(arg);
        }
        let output = cmd.output().map_err(|e| {
            format!(
                "failed spawning {} {action}: {e}",
                self.script_path.display()
            )
        })?;
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            eprintln!(
                "ruelled: wifi-ctl {action} failed ({}): stdout={:?} stderr={:?}",
                output.status,
                stdout.trim(),
                stderr.trim()
            );
            // Lead with the script's own reason (last stderr line) so the
            // shell's one-line toast shows something actionable.
            let last_line = |s: &str| {
                s.lines()
                    .map(str::trim)
                    .rfind(|l| !l.is_empty())
                    .map(str::to_string)
            };
            let reason = last_line(&stderr)
                .or_else(|| last_line(&stdout))
                .unwrap_or_else(|| "no details".into());
            return Err(format!("Wi-Fi {action} failed: {reason}"));
        }
        Ok(stdout)
    }
}

impl RadioGate for KoboWifiGate {
    fn power_on(&mut self) -> Result<(), String> {
        if self.active {
            return Ok(());
        }
        self.invoke("on")?;
        self.active = true;
        self.power_on_count += 1;
        Ok(())
    }

    fn power_off(&mut self) -> Result<(), String> {
        let res = self.invoke("off");
        self.active = false;
        self.power_off_count += 1;
        res
    }

    fn force_off_handle(&self) -> ForceOff {
        let gate = Self::new(&self.script_path);
        Box::new(move || gate.invoke("force-off"))
    }

    fn saved_networks(&self) -> Result<Vec<ruelle_protocol::WifiNetworkDto>, String> {
        let out = self.invoke_output("saved", &[])?;
        Ok(out
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|ssid| ruelle_protocol::WifiNetworkDto {
                ssid: ssid.to_string(),
                signal: 0,
                secured: true,
                saved: true,
            })
            .collect())
    }

    fn scan_networks(&mut self) -> Result<Vec<ruelle_protocol::WifiNetworkDto>, String> {
        let saved: std::collections::HashSet<String> = self
            .saved_networks()
            .unwrap_or_default()
            .into_iter()
            .map(|n| n.ssid)
            .collect();
        let out = match self.invoke_output("scan", &[]) {
            Ok(out) => out,
            Err(e) => {
                let _ = self.power_off();
                return Err(e);
            }
        };
        self.active = false;
        let mut nets = Vec::new();
        for line in out.lines() {
            let mut parts = line.split('\t');
            let Some(ssid) = parts.next().map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            let signal = parts
                .next()
                .and_then(|s| s.trim().parse::<i32>().ok())
                .unwrap_or(-70);
            let secured = parts.next().map(|s| s.trim() != "0").unwrap_or(true);
            nets.push(ruelle_protocol::WifiNetworkDto {
                saved: saved.contains(ssid),
                ssid: ssid.to_string(),
                signal,
                secured,
            });
        }
        Ok(nets)
    }

    fn connect_network(&mut self, ssid: &str, password: &str) -> Result<String, String> {
        let res = self.invoke_output("connect", &[ssid, password]);
        // Always power radio right back off after testing Wi-Fi credentials (Rule 3)
        let _ = self.power_off();
        let out = res?;
        let line = out.trim();
        if let Some(rest) = line.strip_prefix("connected:") {
            let mut parts = rest.rsplitn(2, ':');
            let ip = parts.next().unwrap_or("ok");
            let net = parts.next().unwrap_or(ssid);
            Ok(format!("Connected to {net} ({ip}) · Wi-Fi turned off"))
        } else {
            Ok(format!("Saved & verified {ssid} · Wi-Fi turned off"))
        }
    }
}

impl Drop for KoboWifiGate {
    fn drop(&mut self) {
        if self.active {
            let _ = self.invoke("off");
            self.active = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use tempfile::tempdir;

    #[test]
    fn enforces_boot_off_and_tracks_on_off_transitions() {
        let dir = tempdir().unwrap();
        let log = dir.path().join("wifi.log");
        let script = dir.path().join("wifi-ctl.sh");
        fs::write(
            &script,
            format!("#!/bin/sh\necho \"$1\" >> \"{}\"\n", log.display()),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

        {
            let mut gate = KoboWifiGate::new(&script);
            gate.ensure_off_at_boot().unwrap();
            assert!(!gate.is_active());

            gate.power_on().unwrap();
            assert!(gate.is_active());
            // Idempotent when already active
            gate.power_on().unwrap();
            assert_eq!(gate.stats(), (1, 1));

            gate.power_off().unwrap();
            assert!(!gate.is_active());
            assert_eq!(gate.stats(), (1, 2));

            // Turn on and let Drop enforce power-off
            gate.power_on().unwrap();
            assert!(gate.is_active());
        }

        let lines: Vec<String> = fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(String::from)
            .collect();
        assert_eq!(lines, vec!["off", "on", "off", "on", "off"]);
    }

    #[test]
    fn surfaces_error_when_wifi_script_fails_without_marking_active() {
        let dir = tempdir().unwrap();
        let script = dir.path().join("wifi-ctl.sh");
        fs::write(&script, "#!/bin/sh\necho 'no dhcp lease' >&2\nexit 1\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

        let mut gate = KoboWifiGate::new(&script);
        let err = gate.power_on().unwrap_err();
        assert!(err.contains("no dhcp lease"));
        assert!(!gate.is_active());
    }

    #[test]
    fn a_failed_scan_still_powers_the_radio_off() {
        let dir = tempdir().unwrap();
        let log = dir.path().join("wifi.log");
        let script = dir.path().join("wifi-ctl.sh");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\necho \"$1\" >> \"{}\"\n[ \"$1\" = scan ] && exit 1\nexit 0\n",
                log.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let mut gate = KoboWifiGate::new(&script);
        assert!(gate.scan_networks().is_err());
        let lines: Vec<String> = fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(String::from)
            .collect();
        assert_eq!(lines, vec!["saved", "scan", "off"]);
        assert!(!gate.is_active());
    }

    #[test]
    fn force_off_works_while_the_gate_is_in_use() {
        let dir = tempdir().unwrap();
        let log = dir.path().join("wifi.log");
        let script = dir.path().join("wifi-ctl.sh");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\n[ \"$1\" = on ] && sleep 2\necho \"$1\" >> \"{}\"\n",
                log.display()
            ),
        )
        .unwrap();
        let mut gate = KoboWifiGate::new(&script);
        let force_off = gate.force_off_handle();
        let worker = std::thread::spawn(move || {
            gate.power_on().unwrap();
            gate
        });
        std::thread::sleep(std::time::Duration::from_millis(300));
        force_off().unwrap();
        assert_eq!(fs::read_to_string(&log).unwrap(), "force-off\n");
        drop(worker.join().unwrap());
    }
}
