//! Kobo Wi-Fi radio gating: guarantees the wireless chipset is powered down
//! at boot and torn down immediately after every sync/pairing session.

use crate::sync::{ForceOff, RadioGate};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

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
        self.invoke_output_with_input(action, extra_args, None)
    }

    fn invoke_output_with_input(
        &self,
        action: &str,
        extra_args: &[&str],
        input: Option<&str>,
    ) -> Result<String, String> {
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
        cmd.env("RUELLE_WIFI_PARENT_PID", std::process::id().to_string());
        cmd.stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| {
            format!(
                "failed spawning {} {action}: {e}",
                self.script_path.display()
            )
        })?;
        if let Some(input) = input {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(input.as_bytes());
                let _ = stdin.write_all(b"\n");
            }
        }
        let output = child.wait_with_output().map_err(|e| {
            format!(
                "failed waiting for {} {action}: {e}",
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
        match self.invoke("on") {
            Ok(()) => {
                self.active = true;
                self.power_on_count += 1;
                Ok(())
            }
            Err(err) => {
                // A failed or killed bring-up must never leave the radio on.
                self.active = false;
                let _ = self.invoke("off");
                self.power_off_count += 1;
                Err(err)
            }
        }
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
        let _ = self.power_off();
        Ok(nets)
    }

    fn connect_network(&mut self, ssid: &str, password: &str) -> Result<String, String> {
        // Pass the password on stdin: process arguments are visible in ps.
        let res = self.invoke_output_with_input("connect", &[ssid], Some(password));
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
    fn connect_network_sends_the_password_on_stdin_and_powers_off() {
        let dir = tempdir().unwrap();
        let calls = dir.path().join("calls.log");
        let args = dir.path().join("args.log");
        let pass_file = dir.path().join("pass.txt");
        let script = dir.path().join("wifi-ctl.sh");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\n\
                 echo \"$1\" >> \"{calls}\"\n\
                 echo \"$*\" >> \"{args}\"\n\
                 if [ \"$1\" = connect ]; then\n\
                   pass=\"\"\n\
                   IFS= read -r pass || true\n\
                   printf '%s' \"$pass\" > \"{pass_file}\"\n\
                   echo \"connected:Studio:10.0.0.2\"\n\
                 fi\n\
                 exit 0\n",
                calls = calls.display(),
                args = args.display(),
                pass_file = pass_file.display(),
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let mut gate = KoboWifiGate::new(&script);
        let msg = gate.connect_network("Studio", "s3cr3t-pass").unwrap();
        assert!(msg.contains("Studio"), "{msg}");
        assert!(!gate.is_active());
        let calls: Vec<String> = fs::read_to_string(&calls)
            .unwrap()
            .lines()
            .map(String::from)
            .collect();
        assert_eq!(calls, vec!["connect", "off"]);
        let args = fs::read_to_string(&args).unwrap();
        assert!(
            !args.contains("s3cr3t-pass"),
            "password leaked into arguments: {args}"
        );
        assert!(args.contains("connect Studio"), "{args}");
        assert_eq!(fs::read_to_string(&pass_file).unwrap(), "s3cr3t-pass");
    }

    #[test]
    fn a_failed_connect_still_powers_off_and_keeps_the_password_out_of_errors() {
        let dir = tempdir().unwrap();
        let calls = dir.path().join("calls.log");
        let args = dir.path().join("args.log");
        let script = dir.path().join("wifi-ctl.sh");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\n\
                 echo \"$1\" >> \"{calls}\"\n\
                 echo \"$*\" >> \"{args}\"\n\
                 if [ \"$1\" = connect ]; then\n\
                   IFS= read -r pass || true\n\
                   echo \"wrong password\" >&2\n\
                   exit 1\n\
                 fi\n\
                 exit 0\n",
                calls = calls.display(),
                args = args.display(),
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let mut gate = KoboWifiGate::new(&script);
        let err = gate
            .connect_network("Studio", "never-print-me")
            .unwrap_err();
        assert!(err.contains("wrong password"), "{err}");
        assert!(!err.contains("never-print-me"), "{err}");
        let calls: Vec<String> = fs::read_to_string(&calls)
            .unwrap()
            .lines()
            .map(String::from)
            .collect();
        assert_eq!(calls, vec!["connect", "off"]);
        let args = fs::read_to_string(&args).unwrap();
        assert!(
            !args.contains("never-print-me"),
            "password leaked into arguments: {args}"
        );
    }

    #[test]
    fn a_failed_power_on_always_calls_off() {
        let dir = tempdir().unwrap();
        let calls = dir.path().join("calls.log");
        let script = dir.path().join("wifi-ctl.sh");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\necho \"$1\" >> \"{}\"\n[ \"$1\" = on ] && {{ echo timeout >&2; exit 1; }}\nexit 0\n",
                calls.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let mut gate = KoboWifiGate::new(&script);
        let err = gate.power_on().unwrap_err();
        assert!(err.contains("timeout"), "{err}");
        assert!(!gate.is_active());
        let calls: Vec<String> = fs::read_to_string(&calls)
            .unwrap()
            .lines()
            .map(String::from)
            .collect();
        assert_eq!(calls, vec!["on", "off"]);
    }

    #[test]
    fn a_successful_scan_still_powers_the_radio_off() {
        let dir = tempdir().unwrap();
        let calls = dir.path().join("calls.log");
        let script = dir.path().join("wifi-ctl.sh");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\necho \"$1\" >> \"{}\"\n[ \"$1\" = scan ] && printf 'Studio\\t-50\\t1\\n'\nexit 0\n",
                calls.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let mut gate = KoboWifiGate::new(&script);
        let nets = gate.scan_networks().unwrap();
        assert_eq!(nets.len(), 1);
        assert_eq!(nets[0].ssid, "Studio");
        assert!(!gate.is_active());
        let calls: Vec<String> = fs::read_to_string(&calls)
            .unwrap()
            .lines()
            .map(String::from)
            .collect();
        assert_eq!(calls, vec!["saved", "scan", "off"]);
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
