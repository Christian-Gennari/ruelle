//! End-to-end tests exercising the actual POSIX shell kiosk boot shim
//! (`kobo/os-pkg/scripts/ruelle-boot.sh`) and idempotent rcS hook installer
//! (`kobo/os-pkg/scripts/install-hook.sh`) in an isolated temp directory.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::tempdir;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace root")
        .to_path_buf()
}

#[test]
fn boot_shim_auto_reverts_to_nickel_after_three_crashes_and_powers_off_wifi() {
    let dir = tempdir().unwrap();
    let ruelle_dir = dir.path().join("ruelle");
    let bin_dir = ruelle_dir.join("bin");
    let scripts_dir = ruelle_dir.join("scripts");
    let books_dir = dir.path().join("Books");
    fs::create_dir_all(&bin_dir).unwrap();
    fs::create_dir_all(&scripts_dir).unwrap();
    fs::create_dir_all(&books_dir).unwrap();

    // Enable takeover
    fs::write(ruelle_dir.join("enabled"), "1\n").unwrap();

    // Stub wifi-ctl.sh recording every call
    let wifi_log = dir.path().join("wifi-calls.log");
    let wifi_script = scripts_dir.join("wifi-ctl.sh");
    fs::write(
        &wifi_script,
        format!("#!/bin/sh\necho \"$1\" >> \"{}\"\n", wifi_log.display()),
    )
    .unwrap();
    fs::set_permissions(&wifi_script, fs::Permissions::from_mode(0o755)).unwrap();

    // Stub ruelle-shell that crashes immediately (exit 42)
    let shell_bin = bin_dir.join("ruelle-shell");
    fs::write(&shell_bin, "#!/bin/sh\nexit 42\n").unwrap();
    fs::set_permissions(&shell_bin, fs::Permissions::from_mode(0o755)).unwrap();

    let boot_script = repo_root().join("kobo/os-pkg/scripts/ruelle-boot.sh");
    let status = Command::new("sh")
        .arg(&boot_script)
        .env("RUELLE_DIR", &ruelle_dir)
        .env("RUELLE_BIN_DIR", &bin_dir)
        .env("RUELLE_SCRIPTS_DIR", &scripts_dir)
        .env("RUELLE_BOOKS_DIR", &books_dir)
        .env("RUELLE_SOCKET_PATH", dir.path().join("ruelled.sock"))
        .env("RUELLE_CRASH_LIMIT", "3")
        .env("RUELLE_CRASH_WINDOW", "30")
        .status()
        .expect("run ruelle-boot.sh");

    assert!(
        status.success(),
        "boot shim must exit 0 so rcS proceeds to Nickel"
    );
    assert!(
        !ruelle_dir.join("enabled").exists(),
        "enabled must be removed on crash-loop"
    );
    assert!(
        ruelle_dir.join("crash-revert").exists(),
        "crash-revert marker must exist"
    );

    let wifi_calls: Vec<String> = fs::read_to_string(&wifi_log)
        .unwrap()
        .lines()
        .map(String::from)
        .collect();
    assert!(
        wifi_calls.iter().all(|c| c == "off") && wifi_calls.len() >= 2,
        "expected wifi off at boot and teardown, got {wifi_calls:?}"
    );
}

#[test]
fn boot_shim_exits_immediately_when_disabled_or_reverted() {
    let dir = tempdir().unwrap();
    let ruelle_dir = dir.path().join("ruelle");
    let bin_dir = ruelle_dir.join("bin");
    fs::create_dir_all(&bin_dir).unwrap();

    // Marker file if ruelle-shell were mistakenly launched
    let ran_marker = dir.path().join("shell-ran");
    let shell_bin = bin_dir.join("ruelle-shell");
    fs::write(
        &shell_bin,
        format!("#!/bin/sh\ntouch \"{}\"\n", ran_marker.display()),
    )
    .unwrap();
    fs::set_permissions(&shell_bin, fs::Permissions::from_mode(0o755)).unwrap();

    // Create both enabled and revert -> revert wins and cleans up both
    fs::write(ruelle_dir.join("enabled"), "1\n").unwrap();
    fs::write(ruelle_dir.join("revert"), "requested\n").unwrap();

    let boot_script = repo_root().join("kobo/os-pkg/scripts/ruelle-boot.sh");
    let status = Command::new("sh")
        .arg(&boot_script)
        .env("RUELLE_DIR", &ruelle_dir)
        .env("RUELLE_BIN_DIR", &bin_dir)
        .status()
        .expect("run ruelle-boot.sh");

    assert!(status.success());
    assert!(
        !ran_marker.exists(),
        "ruelle-shell must not start when revert marker is present"
    );
    assert!(!ruelle_dir.join("enabled").exists());
    assert!(!ruelle_dir.join("revert").exists());
}

#[test]
fn install_hook_inserts_before_nickel_once_and_uninstall_restores_stock_rcs() {
    let dir = tempdir().unwrap();
    let rcs = dir.path().join("rcS");
    let stock_rcs = "#!/bin/sh\nmount -a\n/usr/local/Kobo/nickel -platform kobo &\n";
    fs::write(&rcs, stock_rcs).unwrap();
    fs::set_permissions(&rcs, fs::Permissions::from_mode(0o755)).unwrap();

    let install_script = repo_root().join("kobo/os-pkg/scripts/install-hook.sh");
    let uninstall_script = repo_root().join("kobo/os-pkg/scripts/uninstall.sh");

    // Run twice to verify idempotency
    for _ in 0..2 {
        let st = Command::new("sh")
            .arg(&install_script)
            .env("RUELLE_RCS_PATH", &rcs)
            .status()
            .unwrap();
        assert!(st.success());
    }

    let patched = fs::read_to_string(&rcs).unwrap();
    assert_eq!(patched.matches("ruelle-boot.sh").count(), 2); // -x check && exec on 1 line
    let hook_pos = patched.find("ruelle-boot.sh").unwrap();
    let nickel_pos = patched.find("/usr/local/Kobo/nickel").unwrap();
    assert!(
        hook_pos < nickel_pos,
        "Ruelle hook must execute before stock Nickel"
    );
    assert!(dir.path().join("rcS.ruelle.bak").exists());

    // Uninstall restores stock rcS byte-for-byte
    let st = Command::new("sh")
        .arg(&uninstall_script)
        .env("RUELLE_DIR", dir.path().join("ruelle"))
        .env("RUELLE_RCS_PATH", &rcs)
        .status()
        .unwrap();
    assert!(st.success());
    assert_eq!(fs::read_to_string(&rcs).unwrap(), stock_rcs);
    assert!(!dir.path().join("rcS.ruelle.bak").exists());
}

#[test]
fn boot_shim_restarts_device_when_shell_requests_restart() {
    let dir = tempdir().unwrap();
    let ruelle_dir = dir.path().join("ruelle");
    let bin_dir = ruelle_dir.join("bin");
    let scripts_dir = ruelle_dir.join("scripts");
    let books_dir = dir.path().join("Books");
    fs::create_dir_all(&bin_dir).unwrap();
    fs::create_dir_all(&scripts_dir).unwrap();
    fs::create_dir_all(&books_dir).unwrap();
    fs::write(ruelle_dir.join("enabled"), "1\n").unwrap();

    let wifi_log = dir.path().join("wifi-calls.log");
    let wifi_script = scripts_dir.join("wifi-ctl.sh");
    fs::write(
        &wifi_script,
        format!("#!/bin/sh\necho \"$1\" >> \"{}\"\n", wifi_log.display()),
    )
    .unwrap();
    fs::set_permissions(&wifi_script, fs::Permissions::from_mode(0o755)).unwrap();

    // Shell asks for a restart (exit 3), e.g. a KoboRoot.tgz update arrived over USB.
    let shell_bin = bin_dir.join("ruelle-shell");
    fs::write(&shell_bin, "#!/bin/sh\nexit 3\n").unwrap();
    fs::set_permissions(&shell_bin, fs::Permissions::from_mode(0o755)).unwrap();

    // Stub restart command (never reboot the test host).
    let reboot_log = dir.path().join("reboot.log");
    let reboot_stub = dir.path().join("fake-reboot.sh");
    fs::write(
        &reboot_stub,
        format!("#!/bin/sh\necho reboot >> \"{}\"\n", reboot_log.display()),
    )
    .unwrap();
    fs::set_permissions(&reboot_stub, fs::Permissions::from_mode(0o755)).unwrap();

    let boot_script = repo_root().join("kobo/os-pkg/scripts/ruelle-boot.sh");
    let status = Command::new("sh")
        .arg(&boot_script)
        .env("RUELLE_DIR", &ruelle_dir)
        .env("RUELLE_BIN_DIR", &bin_dir)
        .env("RUELLE_SCRIPTS_DIR", &scripts_dir)
        .env("RUELLE_BOOKS_DIR", &books_dir)
        .env("RUELLE_SOCKET_PATH", dir.path().join("ruelled.sock"))
        .env("RUELLE_REBOOT_CMD", &reboot_stub)
        .status()
        .expect("run ruelle-boot.sh");

    assert!(status.success());
    assert_eq!(
        fs::read_to_string(&reboot_log).unwrap().lines().count(),
        1,
        "restart must be requested exactly once"
    );
    assert!(
        ruelle_dir.join("enabled").exists(),
        "a restart must keep Ruelle enabled"
    );
    assert!(
        !ruelle_dir.join("crash-log").exists(),
        "a restart is not a crash"
    );
    let wifi_calls = fs::read_to_string(&wifi_log).unwrap();
    assert!(
        wifi_calls.lines().all(|c| c == "off"),
        "Wi-Fi must be off before restart, got {wifi_calls:?}"
    );
}

/// After an in-app update the shell exits 4: the shim must start the new
/// shim from storage (which runs the new shell) without restarting the Kobo.
#[test]
fn boot_shim_relaunches_new_files_after_an_in_app_update() {
    let dir = tempdir().unwrap();
    let ruelle_dir = dir.path().join("ruelle");
    let bin_dir = ruelle_dir.join("bin");
    let scripts_dir = ruelle_dir.join("scripts");
    fs::create_dir_all(&bin_dir).unwrap();
    fs::create_dir_all(&scripts_dir).unwrap();
    fs::create_dir_all(dir.path().join("Books")).unwrap();
    fs::write(ruelle_dir.join("enabled"), "1\n").unwrap();
    // The "installed" shim is the real one; the relaunched run finds a new
    // shell that records itself and returns to Nickel.
    fs::copy(
        repo_root().join("kobo/os-pkg/scripts/ruelle-boot.sh"),
        scripts_dir.join("ruelle-boot.sh"),
    )
    .unwrap();
    let runs = dir.path().join("runs.log");
    let shell_bin = bin_dir.join("ruelle-shell");
    fs::write(
        &shell_bin,
        format!(
            "#!/bin/sh\nif [ -f \"{runs}\" ]; then echo new >> \"{runs}\"; rm -f \"$RUELLE_DIR/enabled\"; exit 0; fi\necho old >> \"{runs}\"\nexit 4\n",
            runs = runs.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&shell_bin, fs::Permissions::from_mode(0o755)).unwrap();
    let reboot_log = dir.path().join("reboot.log");
    let reboot_stub = dir.path().join("fake-reboot.sh");
    fs::write(
        &reboot_stub,
        format!("#!/bin/sh\necho reboot >> \"{}\"\n", reboot_log.display()),
    )
    .unwrap();
    fs::set_permissions(&reboot_stub, fs::Permissions::from_mode(0o755)).unwrap();

    let status = Command::new("sh")
        .arg(repo_root().join("kobo/os-pkg/scripts/ruelle-boot.sh"))
        .env("RUELLE_DIR", &ruelle_dir)
        .env("RUELLE_BIN_DIR", &bin_dir)
        .env("RUELLE_SCRIPTS_DIR", &scripts_dir)
        .env("RUELLE_BOOKS_DIR", dir.path().join("Books"))
        .env("RUELLE_SOCKET_PATH", dir.path().join("ruelled.sock"))
        .env("RUELLE_REBOOT_CMD", &reboot_stub)
        .status()
        .expect("run ruelle-boot.sh");

    assert!(status.success());
    assert_eq!(fs::read_to_string(&runs).unwrap(), "old\nnew\n");
    assert!(
        !reboot_log.exists(),
        "an in-app update never restarts the Kobo"
    );
    assert!(
        !ruelle_dir.join("crash-log").exists(),
        "a relaunch is not a crash"
    );
}

fn shim_fixture(shell_script: &str) -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
    let dir = tempdir().unwrap();
    let ruelle_dir = dir.path().join("ruelle");
    let bin_dir = ruelle_dir.join("bin");
    let scripts_dir = ruelle_dir.join("scripts");
    fs::create_dir_all(&bin_dir).unwrap();
    fs::create_dir_all(&scripts_dir).unwrap();
    fs::create_dir_all(dir.path().join("Books")).unwrap();
    fs::write(ruelle_dir.join("enabled"), "1\n").unwrap();
    let shell_bin = bin_dir.join("ruelle-shell");
    fs::write(&shell_bin, shell_script).unwrap();
    fs::set_permissions(&shell_bin, fs::Permissions::from_mode(0o755)).unwrap();
    let heartbeat = dir.path().join("heartbeat");
    (dir, ruelle_dir, bin_dir, heartbeat)
}

fn run_shim(
    dir: &Path,
    ruelle_dir: &Path,
    bin_dir: &Path,
    heartbeat: &Path,
) -> std::process::ExitStatus {
    Command::new("sh")
        .arg(repo_root().join("kobo/os-pkg/scripts/ruelle-boot.sh"))
        .env("RUELLE_DIR", ruelle_dir)
        .env("RUELLE_BIN_DIR", bin_dir)
        .env("RUELLE_SCRIPTS_DIR", ruelle_dir.join("scripts"))
        .env("RUELLE_BOOKS_DIR", dir.join("Books"))
        .env("RUELLE_SOCKET_PATH", dir.join("ruelled.sock"))
        .env("RUELLE_HEARTBEAT_FILE", heartbeat)
        .env("RUELLE_NICKEL_FIFO", dir.join("nickel-hardware-status"))
        .env("RUELLE_RELAUNCH_FILE", dir.join("relaunch"))
        .env("RUELLE_STARTUP_GRACE", "1")
        .env("RUELLE_WATCHDOG_INTERVAL", "1")
        .status()
        .expect("run ruelle-boot.sh")
}

/// A shell that hangs before its first frame (the "stuck on the loading
/// dots" state) must be killed and, after three hangs, Nickel must boot.
#[test]
fn boot_watchdog_kills_hung_shell_and_reverts_to_nickel() {
    let (dir, ruelle_dir, bin_dir, heartbeat) = shim_fixture("#!/bin/sh\nexec sleep 1000\n");
    let started = std::time::Instant::now();
    let status = run_shim(dir.path(), &ruelle_dir, &bin_dir, &heartbeat);
    assert!(status.success());
    assert!(
        !ruelle_dir.join("enabled").exists(),
        "hung shell must revert to Nickel"
    );
    assert!(ruelle_dir.join("crash-revert").exists());
    assert!(started.elapsed() < std::time::Duration::from_secs(60));
    let log = fs::read_to_string(ruelle_dir.join("logs/shell.log")).unwrap();
    assert_eq!(
        log.matches("watchdog: ruelle-shell unresponsive").count(),
        3,
        "{log}"
    );
}

/// A shell that keeps its heartbeat promise is left alone.
#[test]
fn boot_watchdog_leaves_a_responsive_shell_running() {
    let script = "#!/bin/sh\nfor i in 1 2 3 4 5 6; do echo $(( $(date +%s) + 3 )) > \"$RUELLE_HEARTBEAT_FILE\"; sleep 1; done\nrm -f \"$RUELLE_DIR/enabled\"\nexit 0\n";
    let (dir, ruelle_dir, bin_dir, heartbeat) = shim_fixture(script);
    let status = run_shim(dir.path(), &ruelle_dir, &bin_dir, &heartbeat);
    assert!(status.success());
    assert!(
        !ruelle_dir.join("crash-revert").exists(),
        "responsive shell must not be killed"
    );
    let log = fs::read_to_string(ruelle_dir.join("logs/shell.log")).unwrap();
    assert!(!log.contains("watchdog"), "{log}");
    assert!(log.contains("exited with status 0"), "{log}");
}

/// Run the shim with a shell that asks for a restart, a stub restart command
/// and `RUELLE_SEAL_CMD` in place of the read-only remount of /mnt/onboard.
/// Returns the temp dir and the ordered event log ("seal", "reboot").
fn run_restart_with_seal(seal: &str) -> (tempfile::TempDir, String) {
    let dir = tempdir().unwrap();
    let ruelle_dir = dir.path().join("ruelle");
    let bin_dir = ruelle_dir.join("bin");
    let scripts_dir = ruelle_dir.join("scripts");
    let books_dir = dir.path().join("Books");
    fs::create_dir_all(&bin_dir).unwrap();
    fs::create_dir_all(&scripts_dir).unwrap();
    fs::create_dir_all(&books_dir).unwrap();
    fs::write(ruelle_dir.join("enabled"), "1\n").unwrap();
    let shell_bin = bin_dir.join("ruelle-shell");
    fs::write(&shell_bin, "#!/bin/sh\nexit 3\n").unwrap();
    fs::set_permissions(&shell_bin, fs::Permissions::from_mode(0o755)).unwrap();
    let events = dir.path().join("events.log");
    let reboot_stub = dir.path().join("fake-reboot.sh");
    fs::write(
        &reboot_stub,
        format!("#!/bin/sh\necho reboot >> \"{}\"\n", events.display()),
    )
    .unwrap();
    fs::set_permissions(&reboot_stub, fs::Permissions::from_mode(0o755)).unwrap();
    let status = Command::new("sh")
        .arg(repo_root().join("kobo/os-pkg/scripts/ruelle-boot.sh"))
        .env("RUELLE_DIR", &ruelle_dir)
        .env("RUELLE_BIN_DIR", &bin_dir)
        .env("RUELLE_SCRIPTS_DIR", &scripts_dir)
        .env("RUELLE_BOOKS_DIR", &books_dir)
        .env("RUELLE_SOCKET_PATH", dir.path().join("ruelled.sock"))
        .env("RUELLE_REBOOT_CMD", &reboot_stub)
        .env(
            "RUELLE_SEAL_CMD",
            format!("echo seal >> \"{}\"; {seal}", events.display()),
        )
        .status()
        .expect("run ruelle-boot.sh");
    assert!(status.success());
    let log = fs::read_to_string(&events).unwrap_or_default();
    (dir, log)
}

#[test]
fn boot_shim_seals_storage_before_a_forced_restart() {
    let (_dir, log) = run_restart_with_seal("true");
    assert_eq!(log.lines().collect::<Vec<_>>(), ["seal", "reboot"]);
}

#[test]
fn boot_shim_never_force_restarts_while_storage_is_busy() {
    // A writer still holds /mnt/onboard: a forced restart could leave a dirty
    // FAT, and the Kobo formats damaged storage at boot. Hand off to Nickel.
    let (dir, log) = run_restart_with_seal("exit 1");
    assert_eq!(log.lines().collect::<Vec<_>>(), ["seal"], "no restart");
    let ruelle_dir = dir.path().join("ruelle");
    assert!(ruelle_dir.join("enabled").exists(), "Ruelle stays enabled");
    let shell_log = fs::read_to_string(ruelle_dir.join("logs/shell.log")).unwrap();
    assert!(shell_log.contains("restart skipped"), "{shell_log}");
}

/// udev writes USB plug events that nothing reads while Ruelle runs. Nickel
/// must start with an empty pipe, not with those old events.
#[test]
fn boot_shim_drops_old_usb_events_before_nickel_starts() {
    let (dir, ruelle_dir, bin_dir, heartbeat) =
        shim_fixture("#!/bin/sh\nrm -f \"$RUELLE_DIR/enabled\"\nexit 0\n");
    let fifo = dir.path().join("nickel-hardware-status");
    assert!(Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap()
        .success());
    let mut writers: Vec<_> = ["add", "remove", "add"]
        .iter()
        .map(|event| {
            Command::new("sh")
                .arg("-c")
                .arg("echo usb plug \"$2\" >> \"$1\"")
                .args(["sh", fifo.to_str().unwrap(), event])
                .spawn()
                .unwrap()
        })
        .collect();

    assert!(run_shim(dir.path(), &ruelle_dir, &bin_dir, &heartbeat).success());

    for writer in &mut writers {
        assert!(writer.try_wait().unwrap().is_some(), "writer still waits");
    }
    let left = Command::new("sh")
        .arg("-c")
        .arg("test -p \"$1\" && exec 3<>\"$1\" && timeout 1 cat <&3")
        .args(["sh", fifo.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(left.status.code(), Some(124), "the pipe must exist");
    assert_eq!(String::from_utf8_lossy(&left.stdout), "");
}

/// A development deploy ends ruelle-shell on purpose: not a crash.
#[test]
fn boot_shim_relaunches_after_a_deploy() {
    let script = "#!/bin/sh\nif [ -f \"$RUELLE_DIR/second\" ]; then rm -f \"$RUELLE_DIR/enabled\"; exit 0; fi\ntouch \"$RUELLE_DIR/second\" \"$RUELLE_RELAUNCH_FILE\"\nkill -TERM $$\n";
    let (dir, ruelle_dir, bin_dir, heartbeat) = shim_fixture(script);
    let shim = repo_root().join("kobo/os-pkg/scripts/ruelle-boot.sh");
    fs::copy(shim, ruelle_dir.join("scripts/ruelle-boot.sh")).unwrap();

    assert!(run_shim(dir.path(), &ruelle_dir, &bin_dir, &heartbeat).success());

    assert!(ruelle_dir.join("second").exists());
    assert!(!dir.path().join("relaunch").exists());
    assert!(!ruelle_dir.join("crash-log").exists());
    let log = fs::read_to_string(ruelle_dir.join("logs/shell.log")).unwrap();
    assert!(log.contains("relaunching after an update"), "{log}");
}

/// The (check bytes, count) rows of the Kobo's own `pickel-mtk`.
const BOOT_COUNT_ROWS: [[u8; 5]; 5] = [
    [0x8d, 0xef, 0x02, 0xd2, 0],
    [0x1b, 0xdf, 0x05, 0xa5, 1],
    [0xa1, 0x8e, 0x0c, 0x3c, 2],
    [0x37, 0xbe, 0x0b, 0x4b, 3],
    [0x50, 0x52, 0x4f, 0x44, 4],
];

fn boot_count_disk() -> Vec<u8> {
    let mut disk: Vec<u8> = (0..4096u32).map(|i| (i % 251) as u8).collect();
    disk[307..312].fill(0);
    disk[510] = 0x55;
    disk[511] = 0xaa;
    disk
}

/// What `pickel should-factory-reset` does at every start.
fn pickel_start(path: &Path) -> bool {
    let mut disk = fs::read(path).unwrap();
    let count = BOOT_COUNT_ROWS.iter().position(|r| disk[307..312] == *r);
    let next = match count {
        Some(4) | None => 0,
        Some(n) => n + 1,
    };
    disk[307..312].copy_from_slice(&BOOT_COUNT_ROWS[next]);
    fs::write(path, disk).unwrap();
    count == Some(4)
}

fn run_boot_count(disk: &Path, action: &str) -> std::process::Output {
    Command::new("sh")
        .arg(repo_root().join("kobo/os-pkg/scripts/boot-count.sh"))
        .arg(action)
        .env("RUELLE_BOOT_COUNT_DEV", disk)
        .output()
        .unwrap()
}

#[test]
fn boot_count_reset_prevents_the_factory_reset_screen() {
    let dir = tempdir().unwrap();
    let disk = dir.path().join("disk");

    fs::write(&disk, boot_count_disk()).unwrap();
    let starts: Vec<bool> = (0..6).map(|_| pickel_start(&disk)).collect();
    assert_eq!(starts, [false, false, false, false, false, true]);

    for skipped in 1..=5 {
        fs::write(&disk, boot_count_disk()).unwrap();
        (0..skipped).for_each(|_| assert!(!pickel_start(&disk)));
        let mut expected = fs::read(&disk).unwrap();
        assert!(run_boot_count(&disk, "reset").status.success());
        expected[307..312].copy_from_slice(&BOOT_COUNT_ROWS[0]);
        assert_eq!(
            fs::read(&disk).unwrap(),
            expected,
            "only the counter may change"
        );
        (0..4).for_each(|_| assert!(!pickel_start(&disk)));
    }
}

#[test]
fn boot_count_reset_leaves_an_unknown_sector_alone() {
    let dir = tempdir().unwrap();
    let disk = dir.path().join("disk");
    let mut no_signature = boot_count_disk();
    no_signature[307..312].copy_from_slice(&BOOT_COUNT_ROWS[4]);
    no_signature[510] = 0;
    let mut wrong_pair = boot_count_disk();
    wrong_pair[307..312].copy_from_slice(&[0x1b, 0xdf, 0x05, 0xa5, 3]);

    for before in [no_signature, wrong_pair, boot_count_disk(), Vec::new()] {
        fs::write(&disk, &before).unwrap();
        assert!(!run_boot_count(&disk, "reset").status.success());
        assert_eq!(fs::read(&disk).unwrap(), before);
    }
}

#[test]
fn boot_shim_resets_the_boot_count_only_when_the_shell_keeps_running() {
    for (shell, expected) in [("sleep 3", "0"), ("exit 42", "3")] {
        let dir = tempdir().unwrap();
        let ruelle_dir = dir.path().join("ruelle");
        let bin_dir = ruelle_dir.join("bin");
        let scripts_dir = ruelle_dir.join("scripts");
        fs::create_dir_all(&bin_dir).unwrap();
        fs::create_dir_all(&scripts_dir).unwrap();
        fs::write(ruelle_dir.join("enabled"), "1\n").unwrap();
        fs::copy(
            repo_root().join("kobo/os-pkg/scripts/boot-count.sh"),
            scripts_dir.join("boot-count.sh"),
        )
        .unwrap();
        let shell_bin = bin_dir.join("ruelle-shell");
        fs::write(
            &shell_bin,
            format!(
                "#!/bin/sh\n{shell}\ntouch \"{}\"\n",
                ruelle_dir.join("revert").display()
            ),
        )
        .unwrap();
        fs::set_permissions(&shell_bin, fs::Permissions::from_mode(0o755)).unwrap();
        let disk = dir.path().join("disk");
        let mut content = boot_count_disk();
        content[307..312].copy_from_slice(&BOOT_COUNT_ROWS[3]);
        fs::write(&disk, content).unwrap();

        let status = Command::new("sh")
            .arg(repo_root().join("kobo/os-pkg/scripts/ruelle-boot.sh"))
            .env("RUELLE_DIR", &ruelle_dir)
            .env("RUELLE_BIN_DIR", &bin_dir)
            .env("RUELLE_SCRIPTS_DIR", &scripts_dir)
            .env("RUELLE_BOOKS_DIR", dir.path().join("Books"))
            .env("RUELLE_SOCKET_PATH", dir.path().join("ruelled.sock"))
            .env("RUELLE_GOOD_START_SECS", "1")
            .env("RUELLE_BOOT_COUNT_DEV", &disk)
            .status()
            .unwrap();
        assert!(status.success());
        let count = run_boot_count(&disk, "show").stdout;
        assert_eq!(String::from_utf8_lossy(&count).trim(), expected, "{shell}");
    }
}
