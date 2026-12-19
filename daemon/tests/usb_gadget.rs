//! `usb-gadget.sh` must never share the storage partition with a computer
//! while the Kobo still has it mounted: both sides writing one FAT damages it,
//! and a Kobo that finds damaged storage at boot formats it. It must also
//! always detach the gadget and remount the storage, or report failure.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("kobo/os-pkg/scripts/usb-gadget.sh")
}

fn write_executable(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

struct Fixture {
    _dir: tempfile::TempDir,
    bin: PathBuf,
    mount: String,
    mounts: PathBuf,
    online: PathBuf,
    gadget_root: PathBuf,
    udc_root: PathBuf,
    drivers: PathBuf,
    calls: PathBuf,
}

impl Fixture {
    fn new(mounts: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let bin = root.join("bin");
        let mount_point = root.join("mnt/onboard");
        let mount = mount_point.to_string_lossy().into_owned();
        let mounts = mounts.replace("/mnt/onboard", &mount);
        let mounts_file = root.join("mounts");
        let online = root.join("usb-online");
        let gadget_root = root.join("usb_gadget");
        let udc_root = root.join("udc");
        let drivers = root.join("drivers");
        let calls = root.join("calls.log");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(&gadget_root).unwrap();
        fs::create_dir_all(udc_root.join("udc0")).unwrap();
        fs::create_dir_all(drivers.join("test")).unwrap();
        fs::write(&mounts_file, mounts).unwrap();
        fs::write(&online, "1").unwrap();
        fs::write(udc_root.join("udc0/state"), "configured").unwrap();
        write_executable(&bin.join("sync"), "#!/bin/sh\nexit 0\n");
        write_executable(&bin.join("usleep"), "#!/bin/sh\nexit 0\n");
        write_executable(&bin.join("sleep"), "#!/bin/sh\nexit 0\n");
        write_executable(&bin.join("lsmod"), "#!/bin/sh\nexit 0\n");
        write_executable(
            &bin.join("rmmod"),
            &format!(
                "#!/bin/sh\necho \"rmmod $*\" >> \"{}\"\nexit 0\n",
                calls.display()
            ),
        );
        write_executable(
            &bin.join("fuser"),
            &format!(
                "#!/bin/sh\necho \"fuser $*\" >> \"{}\"\nexit 0\n",
                calls.display()
            ),
        );
        write_executable(
            &bin.join("insmod"),
            &format!(
                "#!/bin/sh\necho \"insmod $*\" >> \"{}\"\nexit 0\n",
                calls.display()
            ),
        );
        write_executable(
            &bin.join("rmdir"),
            "#!/bin/sh\nfor d in \"$@\"; do [ -e \"$d\" ] && rm -rf \"$d\"; done\nexit 0\n",
        );
        write_executable(
            &bin.join("mkdir"),
            "#!/bin/sh\n/usr/bin/mkdir \"$@\" || exit $?\nfor a in \"$@\"; do\n  case \"$a\" in\n    */functions/mass_storage.0) /usr/bin/mkdir -p \"$a/lun.0\" ;;\n  esac\ndone\nexit 0\n",
        );
        let mf = mounts_file.display();
        let cl = calls.display();
        let mp = mount.as_str();
        write_executable(
            &bin.join("umount"),
            &format!(
                r#"#!/bin/sh
echo "umount $*" >> "{cl}"
awk -v mp="$1" '$2 != mp' "{mf}" > "{mf}.new" && mv "{mf}.new" "{mf}"
exit 0
"#
            ),
        );
        write_executable(
            &bin.join("mount"),
            &format!(
                r#"#!/bin/sh
echo "mount $*" >> "{cl}"
echo "/dev/mmcblk0p12 {mp} vfat rw,noatime,nodiratime 0 0" >> "{mf}"
exit 0
"#
            ),
        );
        Self {
            _dir: dir,
            bin,
            mount,
            mounts: mounts_file,
            online,
            gadget_root,
            udc_root,
            drivers,
            calls,
        }
    }

    fn stub(&self, name: &str, body: &str) {
        write_executable(&self.bin.join(name), body);
    }

    fn set_ko(&self) {
        let d = self.drivers.join("test/usb/gadget");
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("g_mass_storage.ko"), "").unwrap();
    }

    fn command(&self, action: &str) -> Command {
        let mut cmd = Command::new("timeout");
        cmd.arg("10")
            .arg("sh")
            .arg(script())
            .arg(action)
            .env("PATH", format!("{}:/usr/bin:/bin", self.bin.display()))
            .env("RUELLE_ONBOARD_MOUNT", &self.mount)
            .env("RUELLE_ONBOARD_DEV", "/dev/mmcblk0p12")
            .env("RUELLE_PROC_MOUNTS", &self.mounts)
            .env("RUELLE_DRIVERS_DIR", &self.drivers)
            .env("RUELLE_USB_GADGET_ROOT", &self.gadget_root)
            .env("RUELLE_UDC_ROOT", &self.udc_root)
            .env("RUELLE_USB_ONLINE", &self.online)
            .env("RUELLE_USB_ENUM_TIMEOUT", "0")
            .env("PLATFORM", "test")
            .env_remove("RUELLE_USB_PARENT_PID");
        cmd
    }

    fn run(&self, action: &str) -> Output {
        self.command(action).output().unwrap()
    }

    fn calls(&self) -> String {
        fs::read_to_string(&self.calls).unwrap_or_default()
    }

    fn mounts(&self) -> String {
        fs::read_to_string(&self.mounts).unwrap()
    }

    fn gadget_gone(&self) -> bool {
        !self.gadget_root.join("ruelle_ums").exists()
    }

    fn mounted_rw(&self) -> bool {
        self.mounts()
            .lines()
            .any(|l| l.contains(&format!(" {} ", self.mount)) && l.contains(" rw,"))
    }

    fn mounted_any(&self) -> bool {
        self.mounts()
            .lines()
            .any(|l| l.contains(&format!(" {} ", self.mount)))
    }
}

fn run_unmount(mounts: &str) -> (bool, String, bool) {
    let fx = Fixture::new(mounts);
    fx.set_ko();
    let out = fx.run("unmount");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        fx.calls().contains("insmod"),
    )
}

#[test]
fn refuses_to_share_storage_that_is_still_mounted_after_umount() {
    let fx = Fixture::new("/dev/mmcblk0p12 /mnt/onboard vfat rw,noatime 0 0\n");
    fx.set_ko();
    fx.stub("umount", "#!/bin/sh\nexit 0\n");
    let out = fx.run("unmount");
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("still mounted"), "stderr: {stderr}");
    assert!(
        !fx.calls().contains("insmod"),
        "the USB gadget must not be bound"
    );
}

#[test]
fn refuses_when_the_partition_is_mounted_elsewhere() {
    let (ok, _, touched) = run_unmount("/dev/mmcblk0p12 /mnt/other vfat rw 0 0\n");
    assert!(!ok);
    assert!(!touched);
}

#[test]
fn shares_storage_once_it_is_unmounted() {
    let (ok, stderr, touched) = run_unmount("/dev/root / ext4 rw 0 0\n");
    assert!(ok, "stderr: {stderr}");
    assert!(touched, "the USB gadget is bound");
}

#[test]
fn session_busy_unmount_keeps_storage_mounted_and_does_not_bind_gadget() {
    let fx = Fixture::new("/dev/mmcblk0p12 /mnt/onboard vfat rw,noatime 0 0\n");
    fx.stub("umount", "#!/bin/sh\nexit 1\n");
    let out = fx.run("session");
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("storage is busy"), "stderr: {stderr}");
    assert!(fx.mounted_any());
    assert!(fx.gadget_gone());
    assert!(
        !fx.calls().contains("mount "),
        "must not remount over existing"
    );
    assert!(!fx.calls().contains("insmod"));
}

#[test]
fn process_using_a_file_reports_the_blocker_and_keeps_the_mount() {
    let fx = Fixture::new("/dev/mmcblk0p12 /mnt/onboard vfat rw,noatime 0 0\n");
    fx.stub("umount", "#!/bin/sh\nexit 1\n");
    let out = fx.run("session");
    assert!(!out.status.success());
    assert!(
        fx.calls().contains(&format!("fuser -m {}", fx.mount)),
        "{}",
        fx.calls()
    );
    assert!(fx.mounted_any());
    assert!(fx.gadget_gone());
}

#[test]
fn a_gadget_that_cannot_be_detached_is_not_mounted_again() {
    let fx = Fixture::new("/dev/mmcblk0p12 /mnt/onboard vfat rw,noatime 0 0\n");
    fx.stub("lsmod", "#!/bin/sh\necho 'g_file_storage 1234 0'\n");
    fx.stub("rmmod", "#!/bin/sh\nexit 1\n");
    let out = fx.run("session");
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("cannot detach") || stderr.contains("cannot unload"),
        "stderr: {stderr}"
    );
    assert!(
        !fx.mounted_any(),
        "storage must stay unmounted while the gadget is bound: {}",
        fx.mounts()
    );
}

#[test]
fn remount_action_reports_failure() {
    let fx = Fixture::new("/dev/root / ext4 rw 0 0\n");
    fx.stub("mount", "#!/bin/sh\nexit 1\n");
    let out = fx.run("remount");
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("failed to remount"), "stderr: {stderr}");
    assert!(!fx.mounted_any());
}

#[test]
fn quick_unplug_before_the_host_connects_remounts_and_cleans_gadget() {
    let fx = Fixture::new("/dev/mmcblk0p12 /mnt/onboard vfat rw,noatime 0 0\n");
    fs::write(fx.udc_root.join("udc0/state"), "not attached").unwrap();
    fs::write(&fx.online, "0").unwrap();
    let out = fx.run("session");
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("cable disconnected"), "stderr: {stderr}");
    assert!(fx.gadget_gone(), "gadget left bound");
    assert!(fx.mounted_rw(), "mounts: {}", fx.mounts());
    assert!(fx.calls().contains("mount "), "{}", fx.calls());
}

#[test]
fn charger_only_port_never_connecting_gives_up_and_remounts() {
    let fx = Fixture::new("/dev/mmcblk0p12 /mnt/onboard vfat rw,noatime 0 0\n");
    fs::write(fx.udc_root.join("udc0/state"), "not attached").unwrap();
    fs::write(&fx.online, "1").unwrap();
    let out = fx.run("session");
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("computer did not connect"),
        "stderr: {stderr}"
    );
    assert!(fx.gadget_gone(), "gadget left bound");
    assert!(fx.mounted_rw(), "mounts: {}", fx.mounts());
}

#[test]
fn host_eject_clears_the_lun_and_remounts() {
    let fx = Fixture::new("/dev/mmcblk0p12 /mnt/onboard vfat rw,noatime 0 0\n");
    let lun = fx
        .gadget_root
        .join("ruelle_ums/functions/mass_storage.0/lun.0/file");
    // The host sends SCSI eject after enumeration: the LUN file becomes empty.
    fx.stub(
        "sleep",
        &format!("#!/bin/sh\n: > \"{}\"\nexit 0\n", lun.display()),
    );
    let out = fx.run("session");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(fx.gadget_gone());
    assert!(fx.mounted_rw(), "mounts: {}", fx.mounts());
}

#[test]
fn cable_unplugged_without_eject_remounts() {
    let fx = Fixture::new("/dev/mmcblk0p12 /mnt/onboard vfat rw,noatime 0 0\n");
    let online = fx.online.clone();
    fx.stub(
        "sleep",
        &format!("#!/bin/sh\necho 0 > \"{}\"\nexit 0\n", online.display()),
    );
    let out = fx.run("session");
    assert!(out.status.success());
    assert!(fx.gadget_gone());
    assert!(fx.mounted_rw(), "mounts: {}", fx.mounts());
}

#[test]
fn remount_failure_is_reported_and_session_fails() {
    let fx = Fixture::new("/dev/mmcblk0p12 /mnt/onboard vfat rw,noatime 0 0\n");
    fs::write(&fx.online, "0").unwrap();
    fx.stub(
        "mount",
        &format!(
            "#!/bin/sh\necho \"mount $*\" >> \"{}\"\nexit 1\n",
            fx.calls.display()
        ),
    );
    let out = fx.run("session");
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("failed to remount"), "stderr: {stderr}");
    assert!(fx.gadget_gone());
    assert!(!fx.mounted_any(), "mounts: {}", fx.mounts());
}

#[test]
fn remount_falls_back_to_plain_mount_after_vfat_options_fail() {
    let fx = Fixture::new("/dev/mmcblk0p12 /mnt/onboard vfat rw,noatime 0 0\n");
    fs::write(&fx.online, "0").unwrap();
    let mf = fx.mounts.display();
    let cl = fx.calls.display();
    let mp = fx.mount.as_str();
    fx.stub(
        "mount",
        &format!(
            r#"#!/bin/sh
echo "mount $*" >> "{cl}"
case "$*" in *-t\ vfat*) exit 1 ;; esac
echo "/dev/mmcblk0p12 {mp} vfat rw,noatime,nodiratime 0 0" >> "{mf}"
exit 0
"#
        ),
    );
    let out = fx.run("session");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(fx.mounted_rw(), "mounts: {}", fx.mounts());
    assert_eq!(fx.mounts().matches(&format!(" {} ", fx.mount)).count(), 1);
}

#[test]
fn read_only_remount_is_retried_to_rw() {
    let fx = Fixture::new("/dev/mmcblk0p12 /mnt/onboard vfat rw,noatime 0 0\n");
    fs::write(&fx.online, "0").unwrap();
    let mf = fx.mounts.display();
    let cl = fx.calls.display();
    let mp = fx.mount.as_str();
    fx.stub(
        "mount",
        &format!(
            r#"#!/bin/sh
echo "mount $*" >> "{cl}"
awk -v mp="{mp}" '$2 != mp' "{mf}" > "{mf}.new" && mv "{mf}.new" "{mf}"
case "$*" in
  *remount,rw*) echo "/dev/mmcblk0p12 {mp} vfat rw,noatime 0 0" >> "{mf}" ;;
  *) echo "/dev/mmcblk0p12 {mp} vfat ro,noatime 0 0" >> "{mf}" ;;
esac
exit 0
"#
        ),
    );
    let out = fx.run("session");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(fx.mounted_rw(), "mounts: {}", fx.mounts());
    assert!(fx.calls().contains("remount,rw"), "{}", fx.calls());
    assert!(fx.gadget_gone());
}

#[test]
fn read_only_remount_that_stays_ro_is_reported_as_failure() {
    let fx = Fixture::new("/dev/mmcblk0p12 /mnt/onboard vfat rw,noatime 0 0\n");
    fs::write(&fx.online, "0").unwrap();
    let mf = fx.mounts.display();
    let cl = fx.calls.display();
    let mp = fx.mount.as_str();
    fx.stub(
        "mount",
        &format!(
            r#"#!/bin/sh
echo "mount $*" >> "{cl}"
if [ ! -f "{mf}.ro" ]; then
  echo "/dev/mmcblk0p12 {mp} vfat ro,noatime 0 0" >> "{mf}"
  : > "{mf}.ro"
fi
exit 0
"#
        ),
    );
    let out = fx.run("session");
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("read-only"), "stderr: {stderr}");
    assert!(fx.gadget_gone());
}

#[test]
fn crash_of_the_caller_in_the_middle_unbinds_and_remounts() {
    let fx = Fixture::new("/dev/mmcblk0p12 /mnt/onboard vfat rw,noatime 0 0\n");
    fs::write(&fx.online, "1").unwrap();
    let mut helper = Command::new("sh")
        .arg("-c")
        .arg("sleep 30")
        .spawn()
        .unwrap();
    let dead_pid = helper.id();
    helper.kill().unwrap();
    let _ = helper.wait();
    let out = fx
        .command("session")
        .env("RUELLE_USB_PARENT_PID", dead_pid.to_string())
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("parent process exited"), "stderr: {stderr}");
    assert!(fx.gadget_gone(), "gadget left bound");
    assert!(fx.mounted_rw(), "mounts: {}", fx.mounts());
}

#[test]
fn legacy_module_load_failure_reports_and_remounts() {
    let fx = Fixture::new("/dev/mmcblk0p12 /mnt/onboard vfat rw,noatime 0 0\n");
    fx.set_ko();
    fx.stub("insmod", "#!/bin/sh\necho failed >&2\nexit 1\n");
    let out = fx.run("session");
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("cannot load"), "stderr: {stderr}");
    assert!(fx.mounted_rw(), "mounts: {}", fx.mounts());
}

#[test]
fn twenty_usb_sessions_leave_no_gadget_and_restore_the_mount() {
    let fx = Fixture::new("/dev/mmcblk0p12 /mnt/onboard vfat rw,noatime 0 0\n");
    let online = fx.online.clone();
    // First wait disconnects; later sessions start with the cable already gone.
    fx.stub(
        "sleep",
        &format!("#!/bin/sh\necho 0 > \"{}\"\nexit 0\n", online.display()),
    );
    for trip in 0..20 {
        let out = fx.run("session");
        assert!(
            out.status.success(),
            "trip {trip}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(fx.gadget_gone(), "trip {trip}: gadget left bound");
        assert!(fx.mounted_rw(), "trip {trip}: mounts: {}", fx.mounts());
        assert_eq!(
            fx.mounts().matches(&format!(" {} ", fx.mount)).count(),
            1,
            "trip {trip}: duplicate mount"
        );
    }
    let calls = fx.calls();
    assert_eq!(calls.matches(&format!("umount {}", fx.mount)).count(), 20);
    assert!(calls.contains("mount "), "{calls}");
}
