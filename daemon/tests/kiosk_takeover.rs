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
    let ruelle_dir = dir.path().join("ruelle");
    fs::create_dir_all(ruelle_dir.join("scripts")).unwrap();
    fs::create_dir_all(ruelle_dir.join("bin")).unwrap();
    fs::write(
        ruelle_dir.join("scripts/ruelle-boot.sh"),
        "#!/bin/sh\nexit 0\n",
    )
    .unwrap();
    fs::write(ruelle_dir.join("bin/ruelle-shell"), "#!/bin/sh\n").unwrap();
    fs::write(ruelle_dir.join("bin/ruelled"), "#!/bin/sh\n").unwrap();
    let version = dir.path().join("version");
    fs::write(&version, "N365,4.9,00000000-0000-0000-0000-000000000391\n").unwrap();
    let config = dir.path().join("kobo_config.sh");
    fs::write(&config, "PRODUCT=spaBW\n").unwrap();

    let install_script = repo_root().join("kobo/os-pkg/scripts/install-hook.sh");
    let uninstall_script = repo_root().join("kobo/os-pkg/scripts/uninstall.sh");

    // Run twice to verify idempotency
    for _ in 0..2 {
        let st = Command::new("sh")
            .arg(&install_script)
            .env("RUELLE_RCS_PATH", &rcs)
            .env("RUELLE_DIR", &ruelle_dir)
            .env("RUELLE_KOBO_VERSION_FILE", &version)
            .env("RUELLE_KOBO_CONFIG_FILE", &config)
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
        .env("RUELLE_UDEV_RULE", dir.path().join("99-ruelle-os.rules"))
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

// --- Boot supervision tests (loops, hangs, stale processes, dead daemon) ---

use std::os::unix::fs::MetadataExt;
use std::process::Stdio;
use std::thread;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug)]
struct ShellSpec {
    program: &'static str,
    args: &'static [&'static str],
}

impl ShellSpec {
    fn command(self) -> Command {
        let mut cmd = Command::new(self.program);
        for arg in self.args {
            cmd.arg(arg);
        }
        cmd
    }
}

fn test_shells() -> Vec<ShellSpec> {
    let mut shells = vec![ShellSpec {
        program: "/bin/sh",
        args: &[],
    }];
    let busybox_ok = Command::new("busybox")
        .arg("ash")
        .arg("-c")
        .arg(":")
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false);
    if busybox_ok {
        shells.push(ShellSpec {
            program: "busybox",
            args: &["ash"],
        });
    }
    shells
}

fn write_executable(path: &Path, content: &str) {
    fs::write(path, content).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

struct SuperFixture {
    dir: tempfile::TempDir,
    ruelle_dir: PathBuf,
    bin_dir: PathBuf,
    scripts_dir: PathBuf,
    books_dir: PathBuf,
}

impl SuperFixture {
    fn new() -> Self {
        let dir = tempdir().unwrap();
        let ruelle_dir = dir.path().join("ruelle");
        let bin_dir = ruelle_dir.join("bin");
        let scripts_dir = ruelle_dir.join("scripts");
        let books_dir = dir.path().join("Books");
        fs::create_dir_all(&bin_dir).unwrap();
        fs::create_dir_all(&scripts_dir).unwrap();
        fs::create_dir_all(&books_dir).unwrap();
        fs::write(ruelle_dir.join("enabled"), "1\n").unwrap();
        Self {
            dir,
            ruelle_dir,
            bin_dir,
            scripts_dir,
            books_dir,
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn write_bin(&self, name: &str, content: &str) -> PathBuf {
        let path = self.bin_dir.join(name);
        write_executable(&path, content);
        path
    }

    fn write_shell(&self, content: &str) -> PathBuf {
        self.write_bin("ruelle-shell", content)
    }

    fn write_script(&self, name: &str, content: &str) -> PathBuf {
        let path = self.scripts_dir.join(name);
        write_executable(&path, content);
        path
    }

    fn command(&self, shell: ShellSpec) -> Command {
        let mut cmd = shell.command();
        cmd.arg(repo_root().join("kobo/os-pkg/scripts/ruelle-boot.sh"))
            .env("RUELLE_DIR", &self.ruelle_dir)
            .env("RUELLE_BIN_DIR", &self.bin_dir)
            .env("RUELLE_SCRIPTS_DIR", &self.scripts_dir)
            .env("RUELLE_BOOKS_DIR", &self.books_dir)
            .env("RUELLE_SOCKET_PATH", self.path("ruelled.sock"))
            .env("RUELLE_HEARTBEAT_FILE", self.path("heartbeat"))
            .env("RUELLE_NICKEL_FIFO", self.path("nickel-hardware-status"))
            .env("RUELLE_RELAUNCH_FILE", self.path("relaunch"))
            .env("RUELLE_CRASH_PAUSE", "0")
            .env("RUELLE_STARTUP_GRACE", "30")
            .env("RUELLE_WATCHDOG_INTERVAL", "1")
            .env("RUELLE_GOOD_START_SECS", "60")
            .env("RUELLE_LOG_TRIM_INTERVAL", "1");
        cmd
    }
}

fn run_with_timeout(mut cmd: Command, timeout: Duration) -> std::process::ExitStatus {
    cmd.stdout(Stdio::null()).stderr(Stdio::null());
    let mut child = cmd.spawn().expect("run ruelle-boot.sh");
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait().expect("wait ruelle-boot.sh") {
            return status;
        }
        if started.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            panic!("ruelle-boot.sh did not exit within {timeout:?}");
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn prepend_path(cmd: &mut Command, fake_bin: &Path) {
    let base = std::env::var("PATH").unwrap_or_default();
    cmd.env("PATH", format!("{}:{}", fake_bin.display(), base));
}

fn process_is_running(pid: u32) -> bool {
    let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    let rest = stat
        .rsplit_once(')')
        .map(|(_, r)| r.trim_start())
        .unwrap_or("");
    !matches!(
        rest.chars().next(),
        None | Some('Z') | Some('X') | Some('x')
    )
}

fn install_fake_date(fx: &SuperFixture, epoch_file: &Path) -> PathBuf {
    let fake_bin = fx.path("fakebin");
    fs::create_dir_all(&fake_bin).unwrap();
    write_executable(
        &fake_bin.join("date"),
        &format!("#!/bin/sh\ncat \"{}\"\n", epoch_file.display()),
    );
    fake_bin
}

#[test]
fn boot_shell_exit_zero_without_revert_is_counted_and_paused() {
    for shell in test_shells() {
        let fx = SuperFixture::new();
        let runs = fx.path("runs");
        fx.write_shell(&format!(
            "#!/bin/sh\necho run >> \"{}\"\nexit 0\n",
            runs.display()
        ));
        let mut cmd = fx.command(shell);
        cmd.env("RUELLE_CRASH_LIMIT", "2")
            .env("RUELLE_CRASH_WINDOW", "60")
            .env("RUELLE_CRASH_PAUSE", "1");
        let started = Instant::now();
        let status = run_with_timeout(cmd, Duration::from_secs(90));
        assert!(status.success(), "{shell:?}");
        let lines = fs::read_to_string(&runs).unwrap().lines().count();
        assert_eq!(
            lines, 2,
            "{shell:?}: zero-exit loop must hit the crash guard"
        );
        assert!(!fx.ruelle_dir.join("enabled").exists(), "{shell:?}");
        assert!(fx.ruelle_dir.join("crash-revert").exists(), "{shell:?}");
        assert!(
            started.elapsed() >= Duration::from_millis(800),
            "{shell:?}: restart must pause between crashes, took {:?}",
            started.elapsed()
        );
        let log = fs::read_to_string(fx.ruelle_dir.join("logs/shell.log")).unwrap();
        assert!(
            log.contains("exited 0 without clearing enabled"),
            "{shell:?}: {log}"
        );
    }
}

#[test]
fn boot_relaunch_with_missing_shim_restarts_daemon_before_next_shell() {
    for shell in test_shells() {
        let fx = SuperFixture::new();
        let d = fx.dir.path();
        let daemon_log = d.join("daemon.log");
        let daemon_pid = d.join("daemon.pid");
        let sock = d.join("ruelled.sock");
        fx.write_bin(
            "ruelled",
            &format!(
                r#"#!/bin/sh
sock=""
while [ $# -gt 0 ]; do
  case "$1" in
    --socket) sock="$2"; shift 2 ;;
    *) shift ;;
  esac
done
echo start >> "{}"
echo $$ > "{}"
: > "$sock"
exec sleep 1000
"#,
                daemon_log.display(),
                daemon_pid.display()
            ),
        );
        let once = d.join("once");
        let ok = d.join("ok");
        fx.write_shell(&format!(
            r#"#!/bin/sh
if [ ! -f "{once}" ]; then
  : > "{once}"
  exit 4
fi
i=0
while [ ! -s "{pidfile}" ] || [ ! -f "{sock}" ]; do
  sleep 0.05; i=$((i+1))
  [ "$i" -lt 200 ] || exit 91
done
[ -s "{pidfile}" ] || exit 92
pid=$(cat "{pidfile}")
kill -0 "$pid" 2>/dev/null || exit 93
: > "{ok}"
rm -f "{enabled}"
exit 0
"#,
            once = once.display(),
            sock = sock.display(),
            pidfile = daemon_pid.display(),
            ok = ok.display(),
            enabled = fx.ruelle_dir.join("enabled").display()
        ));
        let status = run_with_timeout(fx.command(shell), Duration::from_secs(90));
        assert!(status.success(), "{shell:?}");
        assert!(
            ok.exists(),
            "{shell:?}: second shell did not see a running daemon and socket"
        );
        let starts = fs::read_to_string(&daemon_log).unwrap().lines().count();
        assert_eq!(
            starts, 2,
            "{shell:?}: daemon must be restarted after missing shim"
        );
        assert!(!fx.ruelle_dir.join("crash-log").exists(), "{shell:?}");
        assert!(!fx.ruelle_dir.join("crash-revert").exists(), "{shell:?}");
    }
}

#[test]
fn boot_relaunch_loop_is_bounded_without_counting_as_crash() {
    for shell in test_shells() {
        let fx = SuperFixture::new();
        fs::copy(
            repo_root().join("kobo/os-pkg/scripts/ruelle-boot.sh"),
            fx.scripts_dir.join("ruelle-boot.sh"),
        )
        .unwrap();
        let runs = fx.path("runs");
        fx.write_shell(&format!(
            "#!/bin/sh\necho run >> \"{}\"\nexit 4\n",
            runs.display()
        ));
        let mut cmd = fx.command(shell);
        cmd.env("RUELLE_RELAUNCH_LIMIT", "2");
        let status = run_with_timeout(cmd, Duration::from_secs(90));
        assert!(status.success(), "{shell:?}");
        let lines = fs::read_to_string(&runs).unwrap().lines().count();
        assert_eq!(lines, 3, "{shell:?}: relaunch loop must stop at the limit");
        assert!(!fx.ruelle_dir.join("enabled").exists(), "{shell:?}");
        assert!(fx.ruelle_dir.join("crash-revert").exists(), "{shell:?}");
        assert!(
            !fx.ruelle_dir.join("crash-log").exists(),
            "{shell:?}: a relaunch is not a crash"
        );
    }
}

#[test]
fn boot_early_shell_exit_stops_watchdog_and_good_start_sleepers() {
    for shell in test_shells() {
        let fx = SuperFixture::new();
        fs::copy(
            repo_root().join("kobo/os-pkg/scripts/boot-count.sh"),
            fx.scripts_dir.join("boot-count.sh"),
        )
        .unwrap();
        let disk = fx.path("disk");
        let mut content = boot_count_disk();
        content[307..312].copy_from_slice(&BOOT_COUNT_ROWS[3]);
        fs::write(&disk, content).unwrap();
        fx.write_shell("#!/bin/sh\nexit 42\n");

        let fake_bin = fx.path("fakebin");
        fs::create_dir_all(&fake_bin).unwrap();
        let long_sleeps = fx.path("long-sleeps");
        write_executable(
            &fake_bin.join("sleep"),
            &format!(
                r#"#!/bin/sh
case "${{1:-}}" in
  ''|*[!0-9]*) ;;
  *)
    if [ "$1" -ge 20 ]; then echo "$$" >> "{}"; fi
    ;;
esac
exec /bin/sleep "$@"
"#,
                long_sleeps.display()
            ),
        );
        let mut cmd = fx.command(shell);
        prepend_path(&mut cmd, &fake_bin);
        cmd.env("RUELLE_GOOD_START_SECS", "30")
            .env("RUELLE_WATCHDOG_INTERVAL", "30")
            .env("RUELLE_STARTUP_GRACE", "30")
            .env("RUELLE_CRASH_LIMIT", "1")
            .env("RUELLE_BOOT_COUNT_DEV", &disk);
        let status = run_with_timeout(cmd, Duration::from_secs(90));
        assert!(status.success(), "{shell:?}");
        if let Ok(text) = fs::read_to_string(&long_sleeps) {
            for line in text.lines() {
                let pid: u32 = line.trim().parse().unwrap();
                assert!(
                    !process_is_running(pid),
                    "{shell:?}: stray background sleep {pid} survived the shim"
                );
            }
        }
        let count = run_boot_count(&disk, "show").stdout;
        assert_eq!(
            String::from_utf8_lossy(&count).trim(),
            "3",
            "{shell:?}: an early exit must not reset the boot count"
        );
    }
}

#[test]
fn boot_cleanup_bounds_daemon_term_wait_then_sigkills() {
    for shell in test_shells() {
        let fx = SuperFixture::new();
        let ready = fx.path("daemon.ready");
        let pidfile = fx.path("daemon.pid");
        fx.write_bin(
            "ruelled",
            &format!(
                r#"#!/bin/sh
trap '' TERM
echo $$ > "{}"
: > "{}"
exec sleep 1000
"#,
                pidfile.display(),
                ready.display()
            ),
        );
        fx.write_shell(&format!(
            r#"#!/bin/sh
i=0
while [ ! -f "{ready}" ] && [ "$i" -lt 100 ]; do sleep 0.05; i=$((i+1)); done
rm -f "{enabled}"
exit 0
"#,
            ready = ready.display(),
            enabled = fx.ruelle_dir.join("enabled").display()
        ));
        let mut cmd = fx.command(shell);
        cmd.env("RUELLE_DAEMON_STOP_TIMEOUT", "1");
        let started = Instant::now();
        let status = run_with_timeout(cmd, Duration::from_secs(90));
        let elapsed = started.elapsed();
        assert!(status.success(), "{shell:?}");
        assert!(
            elapsed >= Duration::from_millis(800),
            "{shell:?}: cleanup did not wait for TERM before killing: {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_secs(8),
            "{shell:?}: cleanup hung on a daemon that ignores TERM: {elapsed:?}"
        );
        let pid: u32 = fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(
            !process_is_running(pid),
            "{shell:?}: TERM-ignoring daemon {pid} survived SIGKILL"
        );
    }
}

#[test]
fn boot_restarts_crashed_daemon_with_wifi_off_and_usable_socket() {
    for shell in test_shells() {
        let fx = SuperFixture::new();
        let d = fx.dir.path();
        let wifi_log = d.join("wifi.log");
        fx.write_script(
            "wifi-ctl.sh",
            &format!("#!/bin/sh\necho \"$1\" >> \"{}\"\n", wifi_log.display()),
        );
        let daemon_log = d.join("daemon.log");
        let daemon_count = d.join("daemon.count");
        let die = d.join("die");
        let ok = d.join("ok");
        let wifi_count = d.join("wifi-count");
        fx.write_bin(
            "ruelled",
            &format!(
                r#"#!/bin/sh
sock=""
while [ $# -gt 0 ]; do
  case "$1" in
    --socket) sock="$2"; shift 2 ;;
    *) shift ;;
  esac
done
n=0
[ -f "{count}" ] && n=$(cat "{count}")
n=$((n + 1))
echo "$n" > "{count}"
echo "start $n" >> "{daemon_log}"
echo $$ > "{d}/daemon.$n.pid"
: > "$sock"
if [ "$n" -eq 1 ]; then
  while [ ! -f "{die}" ]; do sleep 0.05; done
  exit 7
fi
exec sleep 1000
"#,
                count = daemon_count.display(),
                daemon_log = daemon_log.display(),
                d = d.display(),
                die = die.display()
            ),
        );
        fx.write_shell(&format!(
            r#"#!/bin/sh
i=0
while [ ! -f "{d}/daemon.1.pid" ] && [ "$i" -lt 100 ]; do sleep 0.05; i=$((i+1)); done
[ -f "{d}/daemon.1.pid" ] || exit 80
: > "{die}"
i=0
while [ ! -f "{d}/daemon.2.pid" ] && [ "$i" -lt 300 ]; do sleep 0.05; i=$((i+1)); done
[ -f "{d}/daemon.2.pid" ] || exit 81
[ -f "{sock}" ] || exit 82
pid=$(cat "{d}/daemon.2.pid")
kill -0 "$pid" 2>/dev/null || exit 83
sleep 0.5
grep -c '^off$' "{wifi_log}" > "{wifi_count}"
: > "{ok}"
rm -f "{enabled}"
exit 0
"#,
            d = d.display(),
            die = die.display(),
            sock = d.join("ruelled.sock").display(),
            wifi_log = wifi_log.display(),
            wifi_count = wifi_count.display(),
            ok = ok.display(),
            enabled = fx.ruelle_dir.join("enabled").display()
        ));
        let mut cmd = fx.command(shell);
        cmd.env("RUELLE_DAEMON_RESTART_PAUSE", "1");
        let status = run_with_timeout(cmd, Duration::from_secs(90));
        assert!(status.success(), "{shell:?}");
        assert!(
            ok.exists(),
            "{shell:?}: shell did not see a restarted daemon and socket"
        );
        let starts = fs::read_to_string(&daemon_log).unwrap().lines().count();
        assert_eq!(starts, 2, "{shell:?}: daemon must restart exactly once");
        assert_eq!(
            fs::read_to_string(&wifi_count).unwrap().trim(),
            "2",
            "{shell:?}: Wi-Fi must be off at boot and after the daemon died, not while healthy"
        );
        let log = fs::read_to_string(fx.ruelle_dir.join("logs/shell.log")).unwrap();
        assert!(
            log.contains("ruelled exited with status 7"),
            "{shell:?}: {log}"
        );
        assert!(log.contains("restarting ruelled in 1s"), "{shell:?}: {log}");
        let pid2: u32 = fs::read_to_string(d.join("daemon.2.pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(
            !process_is_running(pid2),
            "{shell:?}: second daemon {pid2} still running"
        );
    }
}

#[test]
fn boot_keeps_the_reader_open_while_ruelled_crashes_again_and_again() {
    for shell in test_shells() {
        let fx = SuperFixture::new();
        let daemon_log = fx.path("daemon.log");
        let survived = fx.path("survived");
        fx.write_bin(
            "ruelled",
            &format!(
                "#!/bin/sh\necho start >> \"{}\"\nexit 1\n",
                daemon_log.display()
            ),
        );
        fx.write_shell(&format!(
            r#"#!/bin/sh
i=0
while [ "$i" -lt 200 ]; do
  [ "$(grep -c start "{log}" 2>/dev/null || true)" -ge 8 ] 2>/dev/null && break
  sleep 0.05; i=$((i+1))
done
[ "$i" -lt 200 ] || exit 90
: > "{survived}"
rm -f "{enabled}"
exit 0
"#,
            log = daemon_log.display(),
            survived = survived.display(),
            enabled = fx.ruelle_dir.join("enabled").display()
        ));
        let mut cmd = fx.command(shell);
        cmd.env("RUELLE_DAEMON_RESTART_PAUSE", "0");
        let status = run_with_timeout(cmd, Duration::from_secs(90));
        assert!(status.success(), "{shell:?}");
        assert!(survived.exists(), "{shell:?}: the shell was stopped");
        assert!(!fx.ruelle_dir.join("crash-revert").exists(), "{shell:?}");
        assert!(!fx.ruelle_dir.join("crash-log").exists(), "{shell:?}");
        let starts = fs::read_to_string(&daemon_log).unwrap().lines().count();
        thread::sleep(Duration::from_millis(300));
        assert_eq!(
            fs::read_to_string(&daemon_log).unwrap().lines().count(),
            starts,
            "{shell:?}: ruelled still restarts after the shim ended"
        );
    }
}

#[test]
fn boot_counts_crashes_from_before_a_restart_of_the_kobo() {
    // Two crashes a moment ago, older than any uptime the guard can assume.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    for shell in test_shells() {
        let fx = SuperFixture::new();
        let window = 1_000_000_000u64;
        fs::write(
            fx.ruelle_dir.join("crash-log"),
            format!("{}\n{}\n", now - 900_000_000, now - 800_000_000),
        )
        .unwrap();
        let runs = fx.path("runs");
        fx.write_shell(&format!(
            "#!/bin/sh\necho run >> \"{}\"\nexit 42\n",
            runs.display()
        ));
        let mut cmd = fx.command(shell);
        cmd.env("RUELLE_CRASH_LIMIT", "3")
            .env("RUELLE_CRASH_WINDOW", window.to_string());
        assert!(run_with_timeout(cmd, Duration::from_secs(90)).success());
        assert_eq!(
            fs::read_to_string(&runs).unwrap().lines().count(),
            1,
            "{shell:?}: earlier crashes were forgotten"
        );
    }
}

#[test]
fn boot_stops_everything_when_it_is_terminated() {
    for shell in test_shells() {
        let fx = SuperFixture::new();
        for name in ["ruelled", "ruelle-shell"] {
            let pidfile = fx.path(&format!("{name}.pid"));
            fx.write_bin(
                name,
                &format!(
                    "#!/bin/sh\necho $$ > \"{}\"\nexec sleep 1000\n",
                    pidfile.display()
                ),
            );
        }
        let mut child = fx
            .command(shell)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let started = Instant::now();
        let pids: Vec<u32> = ["ruelled.pid", "ruelle-shell.pid"]
            .iter()
            .map(|name| loop {
                if let Some(pid) = fs::read_to_string(fx.path(name))
                    .ok()
                    .and_then(|t| t.trim().parse().ok())
                {
                    break pid;
                }
                assert!(started.elapsed() < Duration::from_secs(10), "{shell:?}");
                thread::sleep(Duration::from_millis(20));
            })
            .collect();
        let killed = Command::new("/bin/sh")
            .args(["-c", &format!("kill {}", child.id())])
            .status()
            .unwrap();
        assert!(killed.success());
        while child.try_wait().unwrap().is_none() {
            if started.elapsed() > Duration::from_secs(15) {
                let _ = child.kill();
                panic!("{shell:?}: the shim ignores TERM");
            }
            thread::sleep(Duration::from_millis(20));
        }
        for pid in pids {
            assert!(!process_is_running(pid), "{shell:?}: {pid} still runs");
        }
    }
}

#[test]
fn boot_does_not_restart_daemon_during_clean_handoff() {
    for shell in test_shells() {
        let fx = SuperFixture::new();
        let daemon_log = fx.path("daemon.log");
        let pidfile = fx.path("daemon.pid");
        let ready = fx.path("ready");
        fx.write_bin(
            "ruelled",
            &format!(
                r#"#!/bin/sh
echo start >> "{}"
echo $$ > "{}"
: > "{}"
exec sleep 1000
"#,
                daemon_log.display(),
                pidfile.display(),
                ready.display()
            ),
        );
        fx.write_shell(&format!(
            r#"#!/bin/sh
i=0
while [ ! -f "{ready}" ] && [ "$i" -lt 100 ]; do sleep 0.05; i=$((i+1)); done
rm -f "{enabled}"
exit 0
"#,
            ready = ready.display(),
            enabled = fx.ruelle_dir.join("enabled").display()
        ));
        let status = run_with_timeout(fx.command(shell), Duration::from_secs(90));
        assert!(status.success(), "{shell:?}");
        let starts = fs::read_to_string(&daemon_log).unwrap().lines().count();
        assert_eq!(
            starts, 1,
            "{shell:?}: intentional cleanup must not restart ruelled"
        );
        let pid: u32 = fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(!process_is_running(pid), "{shell:?}: daemon still running");
        assert!(!fx.ruelle_dir.join("crash-log").exists(), "{shell:?}");
        assert!(!fx.ruelle_dir.join("crash-revert").exists(), "{shell:?}");
    }
}

#[test]
fn boot_syncs_crash_log_before_the_limit_is_reached() {
    for shell in test_shells() {
        let fx = SuperFixture::new();
        let once = fx.path("once");
        fx.write_shell(&format!(
            r#"#!/bin/sh
if [ ! -f "{once}" ]; then
  : > "{once}"
  exit 42
fi
rm -f "{enabled}"
exit 0
"#,
            once = once.display(),
            enabled = fx.ruelle_dir.join("enabled").display()
        ));
        let fake_bin = fx.path("fakebin");
        fs::create_dir_all(&fake_bin).unwrap();
        let sync_log = fx.path("sync.log");
        write_executable(
            &fake_bin.join("sync"),
            &format!("#!/bin/sh\necho \"$*\" >> \"{}\"\n", sync_log.display()),
        );
        let mut cmd = fx.command(shell);
        prepend_path(&mut cmd, &fake_bin);
        cmd.env("RUELLE_CRASH_LIMIT", "5")
            .env("RUELLE_CRASH_WINDOW", "600");
        let status = run_with_timeout(cmd, Duration::from_secs(90));
        assert!(status.success(), "{shell:?}");
        let log = fs::read_to_string(&sync_log).unwrap_or_default();
        let calls: Vec<&str> = log.lines().collect();
        assert_eq!(
            calls.len(),
            1,
            "{shell:?}: only the crash-log write must be synced, got {calls:?}"
        );
        assert!(
            calls[0].contains("crash-log"),
            "{shell:?}: crash-log was not synced before the limit: {calls:?}"
        );
        assert!(!fx.ruelle_dir.join("crash-revert").exists(), "{shell:?}");
    }
}

#[test]
fn boot_trims_logs_in_place_and_keeps_newest_part() {
    for shell in test_shells() {
        let fx = SuperFixture::new();
        let logs_dir = fx.ruelle_dir.join("logs");
        fs::create_dir_all(&logs_dir).unwrap();
        let shell_log = logs_dir.join("shell.log");
        fs::write(&shell_log, "").unwrap();
        let inode_before = fs::metadata(&shell_log).unwrap().ino();
        fx.write_script(
            "wifi-ctl.sh",
            r#"#!/bin/sh
i=0
while [ $i -lt 200 ]; do
  echo "wifi $1 line $i xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"
  i=$((i+1))
done
"#,
        );
        fx.write_bin(
            "ruelled",
            r#"#!/bin/sh
i=0
while [ $i -lt 200 ]; do
  echo "daemon line $i xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"
  i=$((i+1))
done
exec sleep 1000
"#,
        );
        fx.write_shell(&format!(
            r#"#!/bin/sh
i=0
while [ $i -lt 500 ]; do
  echo "shell line $i xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"
  i=$((i+1))
done
echo "NEWEST-MARKER"
sleep 0.3
rm -f "{enabled}"
exit 0
"#,
            enabled = fx.ruelle_dir.join("enabled").display()
        ));
        let mut cmd = fx.command(shell);
        cmd.env("RUELLE_LOG_MAX_BYTES", "4096")
            .env("RUELLE_LOG_TRIM_INTERVAL", "1")
            .env("RUELLE_WATCHDOG_INTERVAL", "1");
        let status = run_with_timeout(cmd, Duration::from_secs(90));
        assert!(status.success(), "{shell:?}");
        for name in ["shell.log", "ruelled.log", "wifi.log"] {
            let path = logs_dir.join(name);
            let len = fs::metadata(&path).unwrap().len();
            assert!(
                len > 0 && len <= 4096,
                "{shell:?} {name}: log must stay under the limit, size {len}"
            );
        }
        assert_eq!(
            fs::metadata(&shell_log).unwrap().ino(),
            inode_before,
            "{shell:?}: log must be truncated in place, not renamed"
        );
        let text = fs::read_to_string(&shell_log).unwrap();
        assert!(
            text.contains("NEWEST-MARKER"),
            "{shell:?}: newest log part was lost: {text:?}"
        );
    }
}

#[test]
fn boot_crash_window_is_immune_to_clock_jumps() {
    for shell in test_shells() {
        for direction in [-1i64, 1i64] {
            let fx = SuperFixture::new();
            let epoch = fx.path("epoch");
            fs::write(&epoch, "1700000000").unwrap();
            let fake_bin = install_fake_date(&fx, &epoch);
            let runs = fx.path("runs");
            fx.write_shell(&format!(
                r#"#!/bin/sh
n=0
[ -f "{runs}" ] && n=$(cat "{runs}")
n=$((n + 1))
echo "$n" > "{runs}"
echo $((1700000000 + n * {direction} * 1000000)) > "{epoch}"
exit 42
"#,
                runs = runs.display(),
                epoch = epoch.display()
            ));
            let mut cmd = fx.command(shell);
            prepend_path(&mut cmd, &fake_bin);
            cmd.env("RUELLE_CRASH_LIMIT", "3")
                .env("RUELLE_CRASH_WINDOW", "600");
            let status = run_with_timeout(cmd, Duration::from_secs(90));
            assert!(status.success(), "{shell:?} direction {direction}");
            assert_eq!(
                fs::read_to_string(&runs).unwrap().trim(),
                "3",
                "{shell:?} direction {direction}: clock jump broke the crash window"
            );
            assert!(!fx.ruelle_dir.join("enabled").exists(), "{shell:?}");
            assert!(fx.ruelle_dir.join("crash-revert").exists(), "{shell:?}");
        }
    }
}

#[test]
fn boot_watchdog_does_not_kill_healthy_shell_on_clock_jump() {
    for shell in test_shells() {
        let fx = SuperFixture::new();
        let epoch = fx.path("epoch");
        fs::write(&epoch, "1700000000").unwrap();
        let fake_bin = install_fake_date(&fx, &epoch);
        let survived = fx.path("survived");
        fx.write_shell(&format!(
            r#"#!/bin/sh
echo $(( $(date +%s) + 120 )) > "$RUELLE_HEARTBEAT_FILE"
sleep 0.3
echo 1701000000 > "{epoch}"
sleep 2.2
: > "{survived}"
rm -f "{enabled}"
exit 0
"#,
            epoch = epoch.display(),
            survived = survived.display(),
            enabled = fx.ruelle_dir.join("enabled").display()
        ));
        let mut cmd = fx.command(shell);
        prepend_path(&mut cmd, &fake_bin);
        let status = run_with_timeout(cmd, Duration::from_secs(90));
        assert!(status.success(), "{shell:?}");
        assert!(
            survived.exists(),
            "{shell:?}: watchdog killed a healthy shell after a clock jump"
        );
        assert!(!fx.ruelle_dir.join("crash-revert").exists(), "{shell:?}");
        let log = fs::read_to_string(fx.ruelle_dir.join("logs/shell.log")).unwrap();
        assert!(!log.contains("watchdog"), "{shell:?}: {log}");
        assert!(log.contains("exited with status 0"), "{shell:?}: {log}");
    }
}

#[test]
fn boot_crash_guard_counts_in_memory_when_crash_log_cannot_be_written() {
    for shell in test_shells() {
        for variant in ["crash-log-is-dir", "crash-log-tmp-is-dir"] {
            let fx = SuperFixture::new();
            let runs = fx.path("runs");
            fx.write_shell(&format!(
                "#!/bin/sh\necho run >> \"{}\"\nexit 42\n",
                runs.display()
            ));
            if variant == "crash-log-is-dir" {
                fs::create_dir_all(fx.ruelle_dir.join("crash-log")).unwrap();
            } else {
                fs::create_dir_all(fx.ruelle_dir.join("crash-log.tmp")).unwrap();
            }
            let mut cmd = fx.command(shell);
            cmd.env("RUELLE_CRASH_LIMIT", "2")
                .env("RUELLE_CRASH_WINDOW", "60");
            let status = run_with_timeout(cmd, Duration::from_secs(90));
            assert!(status.success(), "{shell:?} {variant}");
            assert_eq!(
                fs::read_to_string(&runs).unwrap().lines().count(),
                2,
                "{shell:?} {variant}: in-memory crash count must reach the limit"
            );
            assert!(
                !fx.ruelle_dir.join("enabled").exists(),
                "{shell:?} {variant}"
            );
            assert!(
                fx.ruelle_dir.join("crash-revert").exists(),
                "{shell:?} {variant}: revert marker written even after crash-log failure"
            );
        }
    }
}

#[test]
fn boot_shim_rolls_back_a_crashing_update_to_the_previous_version() {
    for shell in test_shells() {
        let fx = SuperFixture::new();
        let d = fx.dir.path();
        let runs = d.join("runs.log");
        let etc = d.join("etc");
        fs::create_dir_all(etc.join("udev/rules.d")).unwrap();
        fs::write(etc.join("udev/rules.d/99-ruelle-os.rules"), "rule v2").unwrap();

        let shim = repo_root().join("kobo/os-pkg/scripts/ruelle-boot.sh");
        fs::copy(&shim, fx.scripts_dir.join("ruelle-boot.sh")).unwrap();
        fs::set_permissions(
            fx.scripts_dir.join("ruelle-boot.sh"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();

        let rollback = fx.ruelle_dir.join("update/rollback");
        fs::create_dir_all(rollback.join("data/bin")).unwrap();
        fs::create_dir_all(rollback.join("etc/udev/rules.d")).unwrap();
        write_executable(
            &rollback.join("data/bin/ruelle-shell"),
            &format!(
                "#!/bin/sh\necho old >> \"{}\"\nrm -f \"$RUELLE_DIR/enabled\"\nexit 0\n",
                runs.display()
            ),
        );
        fs::write(
            rollback.join("etc/udev/rules.d/99-ruelle-os.rules"),
            "rule v1",
        )
        .unwrap();
        fs::write(
            rollback.join("files"),
            "data/bin/ruelle-shell\netc/udev/rules.d/99-ruelle-os.rules\ndata/scripts/added.sh\n",
        )
        .unwrap();
        fs::write(rollback.join("installed"), "1\n").unwrap();

        fx.write_shell(&format!(
            "#!/bin/sh\necho new >> \"{}\"\nexit 42\n",
            runs.display()
        ));
        fs::create_dir_all(fx.ruelle_dir.join("scripts")).unwrap();
        fs::write(fx.ruelle_dir.join("scripts/added.sh"), "new file\n").unwrap();
        fs::write(fx.ruelle_dir.join("ruelle.db"), "notes and places\n").unwrap();

        let mut cmd = fx.command(shell);
        cmd.env("RUELLE_CRASH_LIMIT", "2")
            .env("RUELLE_CRASH_WINDOW", "600")
            .env("RUELLE_CRASH_PAUSE", "0")
            .env("RUELLE_ETC_DIR", &etc);
        let status = run_with_timeout(cmd, Duration::from_secs(90));
        assert!(status.success(), "{shell:?}");
        assert_eq!(
            fs::read_to_string(&runs).unwrap(),
            "new\nnew\nold\n",
            "{shell:?}: the previous version must start after the rollback"
        );
        assert_eq!(
            fs::read_to_string(etc.join("udev/rules.d/99-ruelle-os.rules")).unwrap(),
            "rule v1",
            "{shell:?}"
        );
        assert!(
            !fx.ruelle_dir.join("scripts/added.sh").exists(),
            "{shell:?}: files added by the new version must be removed"
        );
        assert_eq!(
            fs::read_to_string(fx.ruelle_dir.join("ruelle.db")).unwrap(),
            "notes and places\n",
            "{shell:?}: reader data must stay"
        );
        assert!(!rollback.exists(), "{shell:?}: rollback leftovers");
        assert!(!fx.ruelle_dir.join("enabled").exists(), "{shell:?}");
        assert!(!fx.ruelle_dir.join("crash-revert").exists(), "{shell:?}");
        assert!(!fx.ruelle_dir.join("crash-log").exists(), "{shell:?}");
        let log = fs::read_to_string(fx.ruelle_dir.join("logs/shell.log")).unwrap();
        assert!(
            log.contains("rolled back the last update after 2 failed starts"),
            "{shell:?}: {log}"
        );
        assert!(
            log.contains("starting the previous Ruelle after update rollback"),
            "{shell:?}: {log}"
        );
    }
}

#[test]
fn boot_shim_commits_a_pending_update_after_the_new_shell_starts_well() {
    let fx = SuperFixture::new();
    let d = fx.dir.path();
    let runs = d.join("runs.log");
    let shim = repo_root().join("kobo/os-pkg/scripts/ruelle-boot.sh");
    fs::copy(&shim, fx.scripts_dir.join("ruelle-boot.sh")).unwrap();
    fs::set_permissions(
        fx.scripts_dir.join("ruelle-boot.sh"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();

    let rollback = fx.ruelle_dir.join("update/rollback");
    fs::create_dir_all(rollback.join("data/bin")).unwrap();
    write_executable(
        &rollback.join("data/bin/ruelle-shell"),
        &format!(
            "#!/bin/sh\necho old >> \"{}\"\nrm -f \"$RUELLE_DIR/enabled\"\nexit 0\n",
            runs.display()
        ),
    );
    fs::write(rollback.join("files"), "data/bin/ruelle-shell\n").unwrap();
    fs::write(rollback.join("installed"), "1\n").unwrap();

    fx.write_shell(&format!(
        "#!/bin/sh\nsleep 6\necho new > \"{}\"\nrm -f \"$RUELLE_DIR/enabled\"\nexit 0\n",
        runs.display()
    ));

    let shell = ShellSpec {
        program: "/bin/sh",
        args: &[],
    };
    let mut cmd = fx.command(shell);
    cmd.env("RUELLE_GOOD_START_SECS", "1")
        .env("RUELLE_WATCHDOG_INTERVAL", "1")
        .env("RUELLE_STARTUP_GRACE", "30");
    let status = run_with_timeout(cmd, Duration::from_secs(90));
    assert!(status.success());
    assert_eq!(fs::read_to_string(&runs).unwrap(), "new\n");
    assert!(
        !rollback.exists(),
        "a healthy new shell must remove the update backup"
    );
    assert!(
        fs::read_to_string(fx.ruelle_dir.join("bin/ruelle-shell"))
            .unwrap()
            .contains("sleep 6"),
        "the new shell must not be rolled back"
    );
    assert!(!fx.ruelle_dir.join("enabled").exists());
    assert!(!fx.ruelle_dir.join("crash-revert").exists());
}
