//! Kobo Wi-Fi radio gating: guarantees the wireless chipset is powered down
//! at boot and torn down immediately after every sync/pairing session.

use crate::sync::RadioGate;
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
        if !self.script_path.is_file() {
            return Err(format!(
                "wifi control script missing at {}",
                self.script_path.display()
            ));
        }
        let output = Command::new("/bin/sh")
            .arg(&self.script_path)
            .arg(action)
            .output()
            .map_err(|e| {
                format!(
                    "failed spawning {} {action}: {e}",
                    self.script_path.display()
                )
            })?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stdout = String::from_utf8_lossy(&output.stdout);
            return Err(format!(
                "wifi-ctl {action} failed (status {}): {}{}",
                output.status,
                stdout.trim(),
                if stderr.trim().is_empty() {
                    String::new()
                } else {
                    format!(" | {}", stderr.trim())
                }
            ));
        }
        Ok(())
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
}
