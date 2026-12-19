//! Runs the real `wifi-ctl.sh` with fake Kobo commands and sysfs paths:
//! every exit path must end with Wi-Fi off, no wpa_supplicant or DHCP client
//! left, and the password must never appear in logs or process arguments.

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf()
}

fn script() -> PathBuf {
    repo_root().join("kobo/os-pkg/scripts/wifi-ctl.sh")
}

struct WifiFixture {
    dir: tempfile::TempDir,
    bin: PathBuf,
    state: PathBuf,
    calls: PathBuf,
    busy_pid: PathBuf,
    wpa_conf: PathBuf,
    merged_conf: PathBuf,
}

fn write_executable(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

impl WifiFixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let bin = root.join("bin");
        let state = root.join("state");
        let calls = root.join("calls.log");
        let busy_pid = root.join("busy.pid");
        let wpa_conf = root.join("wpa_supplicant.conf");
        let merged_conf = root.join("merged-wpa.conf");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(root.join("drivers/test")).unwrap();
        fs::create_dir_all(root.join("sys/net/wlan0")).unwrap();
        fs::create_dir_all(root.join("sys/rfkill")).unwrap();
        fs::write(root.join("proc-modules"), "").unwrap();

        let st = state.display();
        let cl = calls.display();
        write_executable(&bin.join("sync"), "#!/bin/sh\nexit 0\n");
        write_executable(&bin.join("sleep"), "#!/bin/sh\nexit 0\n");
        write_executable(&bin.join("usleep"), "#!/bin/sh\nexit 0\n");
        write_executable(&bin.join("insmod"), "#!/bin/sh\nexit 0\n");
        write_executable(&bin.join("rmmod"), "#!/bin/sh\nexit 0\n");
        write_executable(&bin.join("lsmod"), "#!/bin/sh\nexit 0\n");
        write_executable(&bin.join("iw"), "#!/bin/sh\nexit 0\n");
        write_executable(&bin.join("ip"), "#!/bin/sh\nexit 0\n");
        write_executable(&bin.join("dmesg"), "#!/bin/sh\nexit 0\n");
        write_executable(
            &bin.join("ifconfig"),
            &format!(
                r#"#!/bin/sh
STATE="{st}"
CALLS="{cl}"
iface="$1"
cmd="${{2:-}}"
echo "ifconfig $*" >> "$CALLS"
case "$cmd" in
  up) echo up > "$STATE/iface_up" ;;
  down) rm -f "$STATE/iface_up" ;;
  "")
    out=""
    [ -f "$STATE/iface_up" ] && out="$out UP"
    if [ -s "$STATE/ip" ]; then
      out="$out inet addr:$(cat "$STATE/ip") Bcast:10.0.0.255 Mask:255.255.255.0"
    fi
    [ -n "$out" ] && echo "$iface $out"
    ;;
esac
exit 0
"#
            ),
        );
        write_executable(
            &bin.join("wpa_supplicant"),
            &format!(
                "#!/bin/sh\necho \"wpa_supplicant $*\" >> \"{cl}\"\ntouch \"{st}/wpa.state\"\nexit 0\n"
            ),
        );
        write_executable(
            &bin.join("wpa_cli"),
            &format!(
                r#"#!/bin/sh
STATE="{st}"
CALLS="{cl}"
cmd=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    -i) shift 2 ;;
    *) cmd="$1"; shift; break ;;
  esac
done
echo "wpa_cli $cmd $*" >> "$CALLS"
case "$cmd" in
  ping) exit 0 ;;
  terminate) rm -f "$STATE/wpa.state"; exit 0 ;;
  status)
    s="$(cat "$STATE/wpa_state" 2>/dev/null || echo "${{FAKE_WPA_STATE:-COMPLETED}}")"
    echo "wpa_state=$s"
    if [ "$s" = "COMPLETED" ]; then echo "ssid=${{FAKE_SSID:-TestNet}}"; fi
    ;;
  list_networks)
    printf 'id\tssid\n0\t%s\n' "${{FAKE_SSID:-TestNet}}"
    ;;
  scan_results)
    if [ -f "$STATE/wpa_visible" ]; then
      printf 'bssid\tfreq\tsignal\tflags\tssid\n00:00:00:00:00:00\t2412\t-50\t[WPA2]\t%s\n' "$(cat "$STATE/wpa_visible")"
    fi
    ;;
esac
exit 0
"#
            ),
        );
        write_executable(
            &bin.join("udhcpc"),
            &format!(
                r#"#!/bin/sh
STATE="{st}"
CALLS="{cl}"
echo "udhcpc $*" >> "$CALLS"
touch "$STATE/dhcp.state"
if [ -n "${{FAKE_DHCP_IP:-}}" ]; then
  echo "$FAKE_DHCP_IP" > "$STATE/ip"
fi
exit 0
"#
            ),
        );
        write_executable(
            &bin.join("killall"),
            &format!(
                r#"#!/bin/sh
STATE="{st}"
CALLS="{cl}"
name=""
for a in "$@"; do name="$a"; done
echo "killall $*" >> "$CALLS"
case "$name" in
  wpa_supplicant) rm -f "$STATE/wpa.state" ;;
  udhcpc|dhcpcd) rm -f "$STATE/dhcp.state" ;;
esac
exit 0
"#
            ),
        );
        write_executable(
            &bin.join("pidof"),
            &format!(
                r#"#!/bin/sh
STATE="{st}"
case "$1" in
  wpa_supplicant) [ -f "$STATE/wpa.state" ] ;;
  udhcpc|dhcpcd) [ -f "$STATE/dhcp.state" ] ;;
  *) false ;;
esac
"#
            ),
        );
        Self {
            dir,
            bin,
            state,
            calls,
            busy_pid,
            wpa_conf,
            merged_conf,
        }
    }

    fn command(&self, action: &str) -> Command {
        let root = self.dir.path();
        let mut cmd = Command::new("timeout");
        cmd.arg("10")
            .arg("sh")
            .arg(script())
            .arg(action)
            .env("PATH", format!("{}:/usr/bin:/bin", self.bin.display()))
            .env("PLATFORM", "test")
            .env("INTERFACE", "wlan0")
            .env("RUELLE_WPA_CONF", &self.wpa_conf)
            .env("RUELLE_STOCK_WPA_CONF", root.join("stock-wpa.conf"))
            .env("RUELLE_WPA_MERGED_CONF", &self.merged_conf)
            .env("RUELLE_WMT_DBG", root.join("wmt_dbg"))
            .env("RUELLE_WMT_WIFI", root.join("wmt_wifi"))
            .env("RUELLE_WIFI_BUSY_PID_FILE", &self.busy_pid)
            .env("RUELLE_WIFI_STUCK_FILE", root.join("stuck"))
            .env("RUELLE_WIFI_FAULT_LOG", root.join("fault.log"))
            .env("RUELLE_DRIVERS_DIR", root.join("drivers"))
            .env("RUELLE_PROC_MODULES", root.join("proc-modules"))
            .env("RUELLE_SYS_NET_DIR", root.join("sys/net"))
            .env("RUELLE_RFKILL_DIR", root.join("sys/rfkill"))
            .env("RUELLE_WPA_CTRL_DIR", root.join("wpa_ctrl"))
            .env("RUELLE_DHCPCD_BIN", root.join("no-dhcpcd"))
            .env("RUELLE_KOBO_CONF", root.join("kobo.conf"))
            .env_remove("RUELLE_WIFI_PARENT_PID");
        cmd
    }

    fn run_with_stdin(&self, mut cmd: Command, input: Option<&str>) -> Output {
        cmd.stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        let mut child = cmd
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        if let Some(input) = input {
            let mut stdin = child.stdin.take().unwrap();
            stdin.write_all(input.as_bytes()).unwrap();
            stdin.write_all(b"\n").unwrap();
        }
        child.wait_with_output().unwrap()
    }

    fn calls(&self) -> String {
        fs::read_to_string(&self.calls).unwrap_or_default()
    }

    fn clients_gone(&self, out: &Output) -> bool {
        let states = [
            self.state.join("wpa.state").exists(),
            self.state.join("dhcp.state").exists(),
            self.busy_pid.exists(),
        ];
        if states.iter().any(|x| *x) {
            eprintln!(
                "client state remains: wpa={} dhcp={} busy={}",
                states[0], states[1], states[2]
            );
            return false;
        }
        let calls = self.calls();
        let stderr = String::from_utf8_lossy(&out.stderr);
        if !calls.contains("ifconfig wlan0 down") {
            eprintln!("no ifconfig down in calls:\n{calls}\nstderr: {stderr}");
            return false;
        }
        true
    }
}

#[test]
fn wrong_password_turns_wifi_off_without_logging_the_password() {
    let fx = WifiFixture::new();
    let mut cmd = fx.command("connect");
    cmd.arg("TestNet")
        .env("FAKE_WPA_STATE", "SCANNING")
        .env("FAKE_SSID", "TestNet");
    let out = fx.run_with_stdin(cmd, Some("SuperSecret!23"));
    assert!(!out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("Could not connect"), "stderr: {stderr}");
    assert!(!stdout.contains("SuperSecret!23"), "{stdout}");
    assert!(!stderr.contains("SuperSecret!23"), "{stderr}");
    assert!(fx.clients_gone(&out), "stdout: {stdout} stderr: {stderr}");
    let calls = fx.calls();
    assert!(
        !calls.contains("SuperSecret!23"),
        "password in process arguments/logs:\n{calls}"
    );
    assert!(calls.contains("killall wpa_supplicant"), "{calls}");
    assert!(!fx.busy_pid.exists());
    let conf = fs::read_to_string(&fx.wpa_conf).unwrap();
    assert!(conf.contains("psk=\"SuperSecret!23\""), "{conf}");
    let mode = fs::metadata(&fx.wpa_conf).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "saved Wi-Fi config must be private");
    let merged_mode = fs::metadata(&fx.merged_conf).unwrap().permissions().mode() & 0o777;
    assert_eq!(merged_mode, 0o600, "merged Wi-Fi config must be private");
}

#[test]
fn no_dhcp_lease_turns_wifi_off_and_removes_the_dhcp_client() {
    let fx = WifiFixture::new();
    let mut cmd = fx.command("connect");
    cmd.arg("TestNet")
        .env("FAKE_WPA_STATE", "COMPLETED")
        .env("FAKE_SSID", "TestNet");
    let out = fx.run_with_stdin(cmd, Some("AnotherPass!9"));
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("dhcp lease failed"), "stderr: {stderr}");
    assert!(!stderr.contains("AnotherPass!9"));
    assert!(fx.clients_gone(&out), "stderr: {stderr}");
    let calls = fx.calls();
    assert!(
        !calls.contains("AnotherPass!9"),
        "password in arguments/logs:\n{calls}"
    );
    assert!(calls.contains("killall udhcpc"), "{calls}");
}

#[test]
fn bringup_timeout_turns_wifi_off_and_removes_the_supplicant() {
    let fx = WifiFixture::new();
    let mut cmd = fx.command("on");
    cmd.env("FAKE_WPA_STATE", "SCANNING");
    let out = fx.run_with_stdin(cmd, None);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("Wi-Fi did not connect"), "stderr: {stderr}");
    assert!(fx.clients_gone(&out), "stderr: {stderr}");
    let calls = fx.calls();
    assert!(calls.contains("killall wpa_supplicant"), "{calls}");
}

#[test]
fn killed_caller_mid_connect_turns_wifi_off_and_removes_clients() {
    let fx = WifiFixture::new();
    // A parent that has already died: /proc/<pid> is gone and reparented
    // processes would notice on their next wait-loop check.
    let mut helper = Command::new("sh")
        .arg("-c")
        .arg("sleep 30")
        .spawn()
        .unwrap();
    let dead_pid = helper.id();
    helper.kill().unwrap();
    let _ = helper.wait();

    let mut cmd = fx.command("connect");
    cmd.arg("TestNet")
        .env("FAKE_WPA_STATE", "COMPLETED")
        .env("FAKE_SSID", "TestNet")
        .env("RUELLE_WIFI_PARENT_PID", dead_pid.to_string());
    let out = fx.run_with_stdin(cmd, Some("ParentDied!7"));
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.contains("ParentDied!7"),
        "password in stderr: {stderr}"
    );
    assert!(fx.clients_gone(&out), "stderr: {stderr}");
    let calls = fx.calls();
    assert!(
        !calls.contains("ParentDied!7"),
        "password in arguments/logs:\n{calls}"
    );
    assert!(calls.contains("killall wpa_supplicant"), "{calls}");
}
