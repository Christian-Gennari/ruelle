//! `usb-gadget.sh` must never share the storage partition with a computer
//! while the Kobo still has it mounted: both sides writing one FAT damages it,
//! and a Kobo that finds damaged storage at boot formats it.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

fn script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("kobo/os-pkg/scripts/usb-gadget.sh")
}

fn stub(dir: &Path, name: &str, body: &str) {
    let p = dir.join(name);
    fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
    fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
}

/// Runs `usb-gadget.sh unmount` with a fake /proc/mounts and stub commands.
/// `umount` succeeds without changing the mounts file, as a missing or
/// misbehaving tool would. Returns (success, stderr, gadget_touched).
fn run_unmount(mounts: &str) -> (bool, String, bool) {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    fs::create_dir_all(&bin).unwrap();
    let marker = dir.path().join("gadget-touched");
    stub(&bin, "umount", "exit 0");
    stub(&bin, "sync", "exit 0");
    stub(&bin, "insmod", &format!("touch {}", marker.display()));
    let drivers = dir.path().join("drivers/test/usb/gadget");
    fs::create_dir_all(&drivers).unwrap();
    fs::write(drivers.join("g_mass_storage.ko"), "").unwrap();
    let mounts_file = dir.path().join("mounts");
    fs::write(&mounts_file, mounts).unwrap();

    let out = Command::new("sh")
        .arg(script())
        .arg("unmount")
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .env("RUELLE_ONBOARD_MOUNT", "/mnt/onboard")
        .env("RUELLE_ONBOARD_DEV", "/dev/mmcblk0p12")
        .env("RUELLE_PROC_MOUNTS", &mounts_file)
        .env("RUELLE_DRIVERS_DIR", dir.path().join("drivers"))
        .env("PLATFORM", "test")
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        marker.exists(),
    )
}

#[test]
fn refuses_to_share_storage_that_is_still_mounted_after_umount() {
    let (ok, stderr, touched) = run_unmount("/dev/mmcblk0p12 /mnt/onboard vfat rw,noatime 0 0\n");
    assert!(!ok, "must fail while /mnt/onboard is still mounted");
    assert!(stderr.contains("still mounted"), "stderr: {stderr}");
    assert!(!touched, "the USB gadget must not be bound");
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
