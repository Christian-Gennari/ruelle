//! Lifecycle checks for the Kobo package: archive layout, install hook and
//! model guard, uninstall, upgrades, and repeated Nickel handoffs.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf()
}

fn os_pkg_script(name: &str) -> PathBuf {
    repo_root().join("kobo/os-pkg/scripts").join(name)
}

fn write_executable(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn copy_dir(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if from.is_dir() {
            copy_dir(&from, &to);
        } else {
            fs::copy(&from, &to).unwrap();
        }
    }
}

/// Fake repo with the real os-pkg scripts and dummy ARM binaries for
/// `build-os-pkg.sh`. Returns the temp dir and the build script path.
fn fake_repo() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    copy_dir(&repo_root().join("kobo/os-pkg"), &repo.join("kobo/os-pkg"));
    let release = repo.join("target/armv7-unknown-linux-musleabihf/release");
    fs::create_dir_all(&release).unwrap();
    for bin in ["ruelle-shell", "ruelled", "ruelle-hil-tool"] {
        write_executable(&release.join(bin), "#!/bin/sh\nexit 0\n");
    }
    copy_dir(
        &repo_root().join("kobo/dictionary"),
        &repo.join("kobo/dictionary"),
    );
    fs::create_dir_all(repo.join("out/dictionary")).unwrap();
    fs::write(repo.join("out/dictionary/en.dict.sqlite"), "dictionary\n").unwrap();
    let script = repo.join("kobo/os-pkg/build-os-pkg.sh");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    (dir, script)
}

#[test]
fn package_archive_has_only_expected_paths_modes_and_owners() {
    let (dir, script) = fake_repo();
    let out = dir.path().join("out");
    let built = Command::new("bash")
        .arg(&script)
        .arg(&out)
        .output()
        .unwrap();
    assert!(
        built.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&built.stderr)
    );
    let package = out.join("KoboRoot.tgz");
    assert!(package.is_file());

    let check = Command::new("bash")
        .arg(&script)
        .arg("--check")
        .arg(&package)
        .output()
        .unwrap();
    assert!(check.status.success());

    let listing = Command::new("tar")
        .args(["--numeric-owner", "--full-time", "-tvzf"])
        .arg(&package)
        .output()
        .unwrap();
    assert!(listing.status.success());
    let text = String::from_utf8_lossy(&listing.stdout);
    let mut actual = BTreeMap::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        assert!(fields.len() >= 6, "unexpected tar line: {line}");
        actual.insert(
            fields[fields.len() - 1].to_string(),
            (fields[0].to_string(), fields[1].to_string()),
        );
    }
    let expected: &[(&str, &str)] = &[
        ("etc/", "d"),
        ("etc/udev/", "d"),
        ("etc/udev/rules.d/", "d"),
        ("etc/udev/rules.d/99-ruelle-os.rules", "f"),
        ("mnt/", "d"),
        ("mnt/onboard/", "d"),
        ("mnt/onboard/.adds/", "d"),
        ("mnt/onboard/.adds/ruelle/", "d"),
        ("mnt/onboard/.adds/ruelle/bin/", "d"),
        ("mnt/onboard/.adds/ruelle/bin/ruelle-shell", "f"),
        ("mnt/onboard/.adds/ruelle/bin/ruelled", "f"),
        ("mnt/onboard/.adds/ruelle/bin/ruelle-hil-tool", "f"),
        ("mnt/onboard/.adds/ruelle/enabled", "f"),
        ("mnt/onboard/.adds/ruelle/logs/", "d"),
        ("mnt/onboard/.adds/ruelle/scripts/", "d"),
        ("mnt/onboard/.adds/ruelle/scripts/boot-count.sh", "f"),
        ("mnt/onboard/.adds/ruelle/scripts/install-hook.sh", "f"),
        ("mnt/onboard/.adds/ruelle/scripts/ruelle-boot.sh", "f"),
        ("mnt/onboard/.adds/ruelle/scripts/uninstall.sh", "f"),
        ("mnt/onboard/.adds/ruelle/scripts/usb-gadget.sh", "f"),
        ("mnt/onboard/.adds/ruelle/scripts/wifi-ctl.sh", "f"),
        ("mnt/onboard/.adds/ruelle/share/", "d"),
        ("mnt/onboard/.adds/ruelle/share/en.dict.LICENSE.txt", "f"),
        ("mnt/onboard/.adds/ruelle/share/en.dict.sqlite", "f"),
    ];
    assert_eq!(actual.len(), expected.len(), "{text}");
    for (name, kind) in expected {
        let (mode, owner) = actual
            .get(*name)
            .unwrap_or_else(|| panic!("missing {name} in archive"));
        assert_eq!(owner, "0/0", "{name}");
        let want_mode = match *kind {
            "d" => "drwxr-xr-x",
            "f" if *name == "etc/udev/rules.d/99-ruelle-os.rules"
                || *name == "mnt/onboard/.adds/ruelle/enabled"
                || name.contains("/share/") =>
            {
                "-rw-r--r--"
            }
            _ => "-rwxr-xr-x",
        };
        assert_eq!(mode, want_mode, "{name}");
    }

    // A tampered archive (extra file or wrong mode) must fail --check.
    let unpacked = dir.path().join("unpacked");
    fs::create_dir_all(&unpacked).unwrap();
    let ok = Command::new("tar")
        .arg("xzf")
        .arg(&package)
        .arg("-C")
        .arg(&unpacked)
        .status()
        .unwrap();
    assert!(ok.success());
    fs::write(unpacked.join("mnt/onboard/.adds/ruelle/evil"), b"x").unwrap();
    let tampered = dir.path().join("tampered.tgz");
    let ok = Command::new("tar")
        .args(["--owner=0", "--group=0", "--numeric-owner", "-czf"])
        .arg(&tampered)
        .arg("-C")
        .arg(&unpacked)
        .args(["etc", "mnt"])
        .status()
        .unwrap();
    assert!(ok.success());
    let rejected = Command::new("bash")
        .arg(&script)
        .arg("--check")
        .arg(&tampered)
        .output()
        .unwrap();
    assert!(!rejected.status.success());
    assert!(
        String::from_utf8_lossy(&rejected.stderr).contains("do not match"),
        "stderr: {}",
        String::from_utf8_lossy(&rejected.stderr)
    );

    // A missing build output is rejected too.
    fs::remove_file(
        dir.path()
            .join("repo/target/armv7-unknown-linux-musleabihf/release/ruelled"),
    )
    .unwrap();
    let missing = Command::new("bash")
        .arg(&script)
        .arg(out.join("second"))
        .output()
        .unwrap();
    assert!(!missing.status.success());
    assert!(
        String::from_utf8_lossy(&missing.stderr).contains("missing"),
        "stderr: {}",
        String::from_utf8_lossy(&missing.stderr)
    );
}

struct HookFixture {
    dir: tempfile::TempDir,
    rcs: PathBuf,
    stock_rcs: String,
    backup: PathBuf,
    ruelle_dir: PathBuf,
    version: PathBuf,
    config: PathBuf,
    boot_script: PathBuf,
}

impl HookFixture {
    fn new(supported: bool, stock_rcs: Option<&str>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let rcs = root.join("rcS");
        let stock_rcs = stock_rcs
            .unwrap_or("#!/bin/sh\nmount -a\n/usr/local/Kobo/nickel -platform kobo &\n")
            .to_string();
        fs::write(&rcs, &stock_rcs).unwrap();
        fs::set_permissions(&rcs, fs::Permissions::from_mode(0o755)).unwrap();
        let ruelle_dir = root.join("ruelle");
        let boot_script = ruelle_dir.join("scripts/ruelle-boot.sh");
        fs::create_dir_all(ruelle_dir.join("scripts")).unwrap();
        fs::create_dir_all(ruelle_dir.join("bin")).unwrap();
        write_executable(&boot_script, "#!/bin/sh\nexit 0\n");
        write_executable(&ruelle_dir.join("bin/ruelle-shell"), "#!/bin/sh\n");
        write_executable(&ruelle_dir.join("bin/ruelled"), "#!/bin/sh\n");
        let version = root.join("version");
        let config = root.join("kobo_config.sh");
        if supported {
            fs::write(&version, "N365,4.9,00000000-0000-0000-0000-000000000391\n").unwrap();
        } else {
            fs::write(&version, "N428,4.38,00000000-0000-0000-0000-000000000386\n").unwrap();
        }
        fs::write(
            &config,
            if supported {
                "PRODUCT=spaBW\n"
            } else {
                "PRODUCT=goldfinch\n"
            },
        )
        .unwrap();
        let backup = PathBuf::from(format!("{}.ruelle.bak", rcs.display()));
        Self {
            dir,
            rcs,
            stock_rcs,
            backup,
            ruelle_dir,
            version,
            config,
            boot_script,
        }
    }

    fn install_command(&self) -> Command {
        let mut cmd = Command::new("sh");
        cmd.arg(os_pkg_script("install-hook.sh"))
            .env("RUELLE_RCS_PATH", &self.rcs)
            .env("RUELLE_DIR", &self.ruelle_dir)
            .env("RUELLE_KOBO_VERSION_FILE", &self.version)
            .env("RUELLE_KOBO_CONFIG_FILE", &self.config);
        cmd
    }

    fn install(&self) -> std::process::Output {
        self.install_command().output().unwrap()
    }

    fn uninstall(&self) -> std::process::Output {
        Command::new("sh")
            .arg(os_pkg_script("uninstall.sh"))
            .env("RUELLE_DIR", &self.ruelle_dir)
            .env("RUELLE_RCS_PATH", &self.rcs)
            .env(
                "RUELLE_UDEV_RULE",
                self.dir.path().join("99-ruelle-os.rules"),
            )
            .output()
            .unwrap()
    }
}

#[test]
fn install_hook_keeps_nickel_on_unsupported_models_and_partial_packages() {
    let fx = HookFixture::new(false, None);
    let out = fx.install();
    assert!(out.status.success());
    assert_eq!(fs::read_to_string(&fx.rcs).unwrap(), fx.stock_rcs);
    assert!(!fx.backup.exists());

    // Missing model information is unknown too.
    let fx = HookFixture::new(true, None);
    fs::remove_file(&fx.version).unwrap();
    fs::remove_file(&fx.config).unwrap();
    assert!(fx.install().status.success());
    assert_eq!(fs::read_to_string(&fx.rcs).unwrap(), fx.stock_rcs);
    assert!(!fx.backup.exists());

    // An unsupported codename with no version file stays in Nickel.
    let fx = HookFixture::new(true, None);
    fs::remove_file(&fx.version).unwrap();
    fs::write(&fx.config, "PRODUCT=goldfinch\n").unwrap();
    assert!(fx.install().status.success());
    assert_eq!(fs::read_to_string(&fx.rcs).unwrap(), fx.stock_rcs);

    // A supported codename alone is enough to install.
    fs::write(&fx.config, "PRODUCT=spaBW\n").unwrap();
    assert!(fx.install().status.success());
    assert!(fs::read_to_string(&fx.rcs)
        .unwrap()
        .contains("ruelle-boot.sh"));

    // An older release hooked every model. Upgrading on an unsupported model
    // removes that hook line so stock Nickel starts.
    let fx = HookFixture::new(false, None);
    let old_hook = "# Ruelle OS kiosk takeover hook (reversible via /mnt/onboard/.adds/ruelle/enabled)\n[ -x /mnt/onboard/.adds/ruelle/scripts/ruelle-boot.sh ] && /mnt/onboard/.adds/ruelle/scripts/ruelle-boot.sh\n";
    fs::write(&fx.rcs, format!("{}{}", fx.stock_rcs, old_hook)).unwrap();
    assert!(fx.install().status.success());
    assert_eq!(fs::read_to_string(&fx.rcs).unwrap(), fx.stock_rcs);

    // When the model cannot be read (onboard not mounted yet), an installed
    // hook stays.
    let fx = HookFixture::new(true, None);
    assert!(fx.install().status.success());
    let hooked = fs::read_to_string(&fx.rcs).unwrap();
    assert!(hooked.contains("ruelle-boot.sh"));
    fs::remove_file(&fx.version).unwrap();
    fs::write(&fx.config, "#!/bin/sh\necho $PCB\n").unwrap();
    assert!(fx.install().status.success());
    assert_eq!(fs::read_to_string(&fx.rcs).unwrap(), hooked);

    // Partial extractions: missing, truncated or incomplete files leave Nickel.
    for damage in ["missing-boot", "truncated-boot", "missing-daemon"] {
        let fx = HookFixture::new(true, None);
        match damage {
            "missing-boot" => fs::remove_file(&fx.boot_script).unwrap(),
            "truncated-boot" => {
                fs::write(&fx.boot_script, "#!/bin/sh\nif then\n").unwrap();
            }
            "missing-daemon" => fs::remove_file(fx.ruelle_dir.join("bin/ruelled")).unwrap(),
            _ => {}
        }
        assert!(fx.install().status.success(), "{damage}");
        assert_eq!(
            fs::read_to_string(&fx.rcs).unwrap(),
            fx.stock_rcs,
            "{damage}"
        );
        assert!(!fx.backup.exists(), "{damage}");
    }
}

#[test]
fn an_installed_hook_with_a_truncated_or_missing_shim_still_starts_nickel() {
    let dir = tempfile::tempdir().unwrap();
    let nickel_log = dir.path().join("nickel.log");
    let stock = format!(
        "#!/bin/sh\necho /usr/local/Kobo/nickel >> \"{}\"\n",
        nickel_log.display()
    );
    let fx = HookFixture::new(true, Some(&stock));
    assert!(fx.install().status.success());
    assert!(fs::read_to_string(&fx.rcs)
        .unwrap()
        .contains("ruelle-boot.sh"));

    // Truncated shim: the guarded hook line must not abort rcS or stop Nickel.
    fs::write(&fx.boot_script, "#!/bin/sh\nif then\n").unwrap();
    let out = Command::new("sh").arg(&fx.rcs).output().unwrap();
    assert!(
        out.status.success(),
        "rcS failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(fs::read_to_string(&nickel_log).unwrap().lines().count(), 1);

    // Missing shim: the -x guard skips the hook and Nickel still starts.
    fs::remove_file(&fx.boot_script).unwrap();
    let out = Command::new("sh").arg(&fx.rcs).output().unwrap();
    assert!(out.status.success());
    assert_eq!(fs::read_to_string(&nickel_log).unwrap().lines().count(), 2);
}

#[test]
fn upgrade_replaces_an_old_hook_line_and_keeps_the_stock_backup() {
    let fx = HookFixture::new(true, None);
    assert!(fx.install().status.success());
    // Simulate the older release hook line, without the safe fallback.
    let old = fs::read_to_string(&fx.rcs)
        .unwrap()
        .replace("|| true\n", "\n");
    fs::write(&fx.rcs, old).unwrap();
    assert!(fx.install().status.success());
    let patched = fs::read_to_string(&fx.rcs).unwrap();
    assert_eq!(patched.matches("ruelle-boot.sh").count(), 2);
    assert!(patched.contains("|| true"), "{patched}");
    assert_eq!(fs::read_to_string(&fx.backup).unwrap(), fx.stock_rcs);
    assert!(fx.uninstall().status.success());
    assert_eq!(fs::read_to_string(&fx.rcs).unwrap(), fx.stock_rcs);
}

#[test]
fn install_hook_repairs_a_truncated_backup_and_refuses_a_partial_rcs_write() {
    let fx = HookFixture::new(true, None);
    fs::write(&fx.backup, "# truncated backup\n").unwrap();
    assert!(fx.install().status.success());
    assert_eq!(fs::read_to_string(&fx.backup).unwrap(), fx.stock_rcs);
    let patched = fs::read_to_string(&fx.rcs).unwrap();
    assert_eq!(patched.matches("ruelle-boot.sh").count(), 2);
    assert!(fx.uninstall().status.success());
    assert_eq!(fs::read_to_string(&fx.rcs).unwrap(), fx.stock_rcs);
    assert!(fx.uninstall().status.success());
    assert_eq!(fs::read_to_string(&fx.rcs).unwrap(), fx.stock_rcs);

    // A writer that reports success but leaves a truncated rcS must be caught.
    let fx = HookFixture::new(true, None);
    let fake_bin = fx.dir.path().join("fakebin");
    fs::create_dir_all(&fake_bin).unwrap();
    let real_awk = String::from_utf8_lossy(
        &Command::new("sh")
            .args(["-c", "command -v awk"])
            .output()
            .unwrap()
            .stdout,
    )
    .trim()
    .to_string();
    write_executable(
        &fake_bin.join("awk"),
        &format!(
            "#!/bin/sh\ncase \"$*\" in *hook=*) printf '#!/bin/sh\\n# broken\\n'; exit 0 ;; esac\nexec \"{real_awk}\" \"$@\"\n"
        ),
    );
    let out = fx
        .install_command()
        .env("PATH", format!("{}:/usr/bin:/bin", fake_bin.display()))
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert_eq!(fs::read_to_string(&fx.rcs).unwrap(), fx.stock_rcs);
    assert!(!fx.backup.exists());
    let leftovers: Vec<_> = fs::read_dir(fx.dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(".ruelle.tmp"))
        .collect();
    assert!(leftovers.is_empty(), "temp files left: {leftovers:?}");

    // A failed backup copy also leaves rcS unchanged.
    let fx = HookFixture::new(true, None);
    let fake_bin = fx.dir.path().join("fakebin");
    fs::create_dir_all(&fake_bin).unwrap();
    write_executable(&fake_bin.join("cp"), "#!/bin/sh\nexit 1\n");
    let out = fx
        .install_command()
        .env("PATH", format!("{}:/usr/bin:/bin", fake_bin.display()))
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert_eq!(fs::read_to_string(&fx.rcs).unwrap(), fx.stock_rcs);
    assert!(!fx.backup.exists());
}

#[test]
fn concurrent_install_hook_runs_leave_one_valid_hook_and_backup() {
    let fx = HookFixture::new(true, None);
    let mut children: Vec<_> = (0..2)
        .map(|_| {
            fx.install_command()
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap()
        })
        .collect();
    for child in &mut children {
        assert!(child.wait().unwrap().success());
    }
    let patched = fs::read_to_string(&fx.rcs).unwrap();
    assert_eq!(patched.matches("ruelle-boot.sh").count(), 2);
    assert_eq!(
        patched.matches("# Ruelle OS kiosk takeover hook").count(),
        1
    );
    assert_eq!(fs::read_to_string(&fx.backup).unwrap(), fx.stock_rcs);
    assert!(fx.uninstall().status.success());
    assert_eq!(fs::read_to_string(&fx.rcs).unwrap(), fx.stock_rcs);
}

#[test]
fn uninstall_removes_only_ruelle_takeover_files_and_is_idempotent() {
    let fx = HookFixture::new(true, None);
    assert!(fx.install().status.success());
    fs::write(fx.ruelle_dir.join("enabled"), "1\n").unwrap();
    fs::write(fx.ruelle_dir.join("revert"), "requested\n").unwrap();
    fs::write(fx.ruelle_dir.join("crash-log"), "1\n").unwrap();
    fs::write(fx.ruelle_dir.join("crash-revert"), "x\n").unwrap();
    fs::write(fx.ruelle_dir.join("ruelle.db"), "notes and places\n").unwrap();
    fs::write(fx.dir.path().join("Ruelle-Highlights.md"), "highlight\n").unwrap();
    fs::create_dir_all(fx.dir.path().join("Books")).unwrap();
    fs::write(fx.dir.path().join("Books/book.epub"), "book\n").unwrap();
    fs::create_dir_all(fx.dir.path().join(".adds/other")).unwrap();
    fs::write(fx.dir.path().join(".adds/other/keep.txt"), "keep\n").unwrap();
    let udev = fx.dir.path().join("99-ruelle-os.rules");
    let other_rule = fx.dir.path().join("98-other.rules");
    fs::write(&udev, "ruelle rule\n").unwrap();
    fs::write(&other_rule, "other rule\n").unwrap();

    for _ in 0..2 {
        let out = fx.uninstall();
        assert!(
            out.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(fs::read_to_string(&fx.rcs).unwrap(), fx.stock_rcs);
        assert!(!fx.backup.exists());
        assert!(!udev.exists());
        assert!(other_rule.exists());
        for marker in ["enabled", "revert", "crash-log", "crash-revert"] {
            assert!(!fx.ruelle_dir.join(marker).exists(), "{marker}");
        }
        assert_eq!(
            fs::read_to_string(fx.ruelle_dir.join("ruelle.db")).unwrap(),
            "notes and places\n"
        );
        assert_eq!(
            fs::read_to_string(fx.dir.path().join("Ruelle-Highlights.md")).unwrap(),
            "highlight\n"
        );
        assert_eq!(
            fs::read_to_string(fx.dir.path().join("Books/book.epub")).unwrap(),
            "book\n"
        );
        assert_eq!(
            fs::read_to_string(fx.dir.path().join(".adds/other/keep.txt")).unwrap(),
            "keep\n"
        );
        // The installed scripts and binaries stay in .adds/ruelle.
        assert!(fx.boot_script.is_file());
        assert!(fx.ruelle_dir.join("bin/ruelle-shell").is_file());
    }
}

#[test]
fn uninstall_with_a_damaged_rcs_backup_keeps_rcs_intact_and_starts_nickel() {
    let fx = HookFixture::new(true, None);
    assert!(fx.install().status.success());
    let patched = fs::read_to_string(&fx.rcs).unwrap();
    fs::write(&fx.backup, "#!/bin/sh\nif then\n").unwrap();
    fs::write(fx.ruelle_dir.join("enabled"), "1\n").unwrap();
    let out = fx.uninstall();
    assert!(out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("damaged"), "stderr: {stderr}");
    assert_eq!(fs::read_to_string(&fx.rcs).unwrap(), patched);
    assert!(!fx.ruelle_dir.join("enabled").exists());
    // Without enabled the hook exits immediately, so Nickel starts.
    assert!(Command::new("sh")
        .arg(os_pkg_script("ruelle-boot.sh"))
        .env("RUELLE_DIR", &fx.ruelle_dir)
        .env("RUELLE_BIN_DIR", fx.ruelle_dir.join("bin"))
        .env("RUELLE_SCRIPTS_DIR", fx.ruelle_dir.join("scripts"))
        .status()
        .unwrap()
        .success());
}

#[test]
fn upgrading_the_v010_layout_keeps_books_notes_and_logs() {
    let (dir, script) = fake_repo();
    let out = dir.path().join("out");
    assert!(Command::new("bash")
        .arg(&script)
        .arg(&out)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success());
    let package = out.join("KoboRoot.tgz");

    let old = dir.path().join("old");
    let data = old.join("ruelle");
    let etc = old.join("etc");
    fs::create_dir_all(data.join("bin")).unwrap();
    fs::create_dir_all(data.join("scripts")).unwrap();
    fs::create_dir_all(data.join("fonts")).unwrap();
    fs::create_dir_all(data.join("logs")).unwrap();
    fs::write(data.join("bin/ruelle-shell"), "old shell\n").unwrap();
    fs::write(data.join("bin/ruelled"), "old daemon\n").unwrap();
    fs::write(data.join("bin/ruelle-hil-tool"), "old tool\n").unwrap();
    for s in [
        "install-hook.sh",
        "ruelle-boot.sh",
        "wifi-ctl.sh",
        "usb-gadget.sh",
        "uninstall.sh",
    ] {
        fs::write(data.join("scripts").join(s), "old script\n").unwrap();
    }
    fs::write(data.join("fonts/old.ttf"), "old font\n").unwrap();
    fs::write(data.join("enabled"), "legacy-enabled\n").unwrap();
    fs::write(data.join("logs/old.log"), "old log\n").unwrap();
    fs::write(data.join("ruelle.db"), "notes\n").unwrap();
    fs::write(data.join("wpa_supplicant.conf"), "network={}\n").unwrap();
    fs::create_dir_all(etc.join("udev/rules.d")).unwrap();
    fs::write(etc.join("udev/rules.d/99-ruelle-os.rules"), "old rule\n").unwrap();

    let installed = ruelled::update::apply_package(&package, &data, &etc).unwrap();
    assert!(installed >= 9, "installed {installed}");
    assert!(data.join("scripts/boot-count.sh").is_file());
    assert_eq!(
        fs::read(data.join("bin/ruelle-shell")).unwrap(),
        b"#!/bin/sh\nexit 0\n"
    );
    assert_eq!(
        fs::read(data.join("enabled")).unwrap(),
        b"legacy-enabled\n",
        "reader state files are not replaced"
    );
    assert_eq!(fs::read(data.join("logs/old.log")).unwrap(), b"old log\n");
    assert_eq!(fs::read(data.join("ruelle.db")).unwrap(), b"notes\n");
    assert_eq!(
        fs::read(data.join("wpa_supplicant.conf")).unwrap(),
        b"network={}\n"
    );
    assert_eq!(
        fs::read(etc.join("udev/rules.d/99-ruelle-os.rules")).unwrap(),
        fs::read(repo_root().join("kobo/os-pkg/99-ruelle-os.rules")).unwrap()
    );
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

fn run_boot_shim_with_timeout(mut cmd: Command) -> std::process::ExitStatus {
    cmd.stdout(Stdio::null()).stderr(Stdio::null());
    let mut child = cmd.spawn().unwrap();
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if started.elapsed() > Duration::from_secs(15) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("ruelle-boot.sh did not exit");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn twenty_round_trips_between_nickel_and_ruelle_leave_no_leftovers() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let ruelle = root.join("ruelle");
    let bin = ruelle.join("bin");
    let scripts = ruelle.join("scripts");
    let fake_bin = root.join("fakebin");
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(&scripts).unwrap();
    fs::create_dir_all(&fake_bin).unwrap();
    fs::create_dir_all(root.join("sysfs")).unwrap();
    fs::write(root.join("sysfs/light"), "7\n").unwrap();
    fs::write(root.join("sysfs/governor"), "ondemand\n").unwrap();
    fs::write(root.join("sysfs/gadget"), "none\n").unwrap();

    let wifi_log = root.join("wifi.log");
    let wifi_state = root.join("wifi.state");
    write_executable(
        &scripts.join("wifi-ctl.sh"),
        &format!(
            r#"#!/bin/sh
echo "$1" >> "{}"
case "$1" in
  on) echo on > "{}" ;;
  off|force-off) echo off > "{}" ;;
esac
"#,
            wifi_log.display(),
            wifi_state.display(),
            wifi_state.display()
        ),
    );
    let runs = root.join("runs.log");
    let count = root.join("count");
    let shell_pid = root.join("shell.pid");
    let daemon_pid = root.join("daemon.pid");
    let socket = root.join("ruelled.sock");
    let heartbeat = root.join("heartbeat");
    let nickel_fifo = root.join("nickel-hardware-status");
    let relaunch = root.join("relaunch");
    let mount_log = root.join("mount.log");

    write_executable(
        &bin.join("ruelle-shell"),
        &format!(
            r#"#!/bin/sh
echo "$$" > "{}"
echo run >> "{}"
"$RUELLE_DIR/scripts/wifi-ctl.sh" on
n=0
[ -f "{}" ] && n=$(cat "{}")
n=$((n + 1))
echo "$n" > "{}"
if [ $((n % 2)) -eq 0 ]; then
  echo requested > "$RUELLE_DIR/revert"
  rm -f "$RUELLE_DIR/enabled"
else
  rm -f "$RUELLE_DIR/enabled"
fi
exit 0
"#,
            shell_pid.display(),
            runs.display(),
            count.display(),
            count.display(),
            count.display()
        ),
    );
    write_executable(
        &bin.join("ruelled"),
        &format!(
            r#"#!/bin/sh
sock=""
while [ $# -gt 0 ]; do
  case "$1" in
    --socket) sock="$2"; shift 2 ;;
    *) shift ;;
  esac
done
echo "$$" > "{}"
: > "$sock"
exec sleep 1000
"#,
            daemon_pid.display()
        ),
    );
    // Short sleeps in the supervisor's stop loop return at once.
    write_executable(
        &fake_bin.join("sleep"),
        "#!/bin/sh\ncase \"${1:-}\" in 0.*) exit 0 ;; esac\nexec /bin/sleep \"$@\"\n",
    );
    write_executable(&fake_bin.join("sync"), "#!/bin/sh\nexit 0\n");
    write_executable(&fake_bin.join("killall"), "#!/bin/sh\nexit 0\n");
    write_executable(
        &fake_bin.join("mount"),
        &format!(
            "#!/bin/sh\necho mount >> \"{}\"\nexit 1\n",
            mount_log.display()
        ),
    );
    write_executable(
        &fake_bin.join("umount"),
        &format!(
            "#!/bin/sh\necho umount >> \"{}\"\nexit 1\n",
            mount_log.display()
        ),
    );

    for trip in 0..20 {
        fs::write(ruelle.join("enabled"), "1\n").unwrap();
        let mut cmd = Command::new("sh");
        cmd.arg(repo_root().join("kobo/os-pkg/scripts/ruelle-boot.sh"))
            .env("PATH", format!("{}:/usr/bin:/bin", fake_bin.display()))
            .env("RUELLE_DIR", &ruelle)
            .env("RUELLE_BIN_DIR", &bin)
            .env("RUELLE_SCRIPTS_DIR", &scripts)
            .env("RUELLE_BOOKS_DIR", root.join("Books"))
            .env("RUELLE_SOCKET_PATH", &socket)
            .env("RUELLE_HEARTBEAT_FILE", &heartbeat)
            .env("RUELLE_NICKEL_FIFO", &nickel_fifo)
            .env("RUELLE_RELAUNCH_FILE", &relaunch)
            .env("RUELLE_CRASH_PAUSE", "0")
            .env("RUELLE_WATCHDOG_INTERVAL", "1")
            .env("RUELLE_GOOD_START_SECS", "60")
            .env("RUELLE_STARTUP_GRACE", "30");
        let status = run_boot_shim_with_timeout(cmd);
        assert!(status.success(), "trip {trip}");
        let shell = fs::read_to_string(&shell_pid).unwrap();
        let daemon = fs::read_to_string(&daemon_pid).unwrap();
        assert!(
            !process_is_running(shell.trim().parse().unwrap()),
            "trip {trip}: shell process left"
        );
        assert!(
            !process_is_running(daemon.trim().parse().unwrap()),
            "trip {trip}: daemon process left"
        );
        assert!(!socket.exists(), "trip {trip}: stale socket");
        assert!(!ruelle.join("enabled").exists(), "trip {trip}: enabled");
        assert!(
            !ruelle.join("revert").exists(),
            "trip {trip}: revert marker"
        );
        assert_eq!(
            fs::read_to_string(&wifi_state).unwrap().trim(),
            "off",
            "trip {trip}: Wi-Fi left on"
        );
        let last_wifi = fs::read_to_string(&wifi_log)
            .unwrap()
            .lines()
            .last()
            .map(str::to_string)
            .unwrap_or_default();
        assert_eq!(last_wifi, "off", "trip {trip}");
        assert_eq!(fs::read_to_string(root.join("sysfs/light")).unwrap(), "7\n");
        assert_eq!(
            fs::read_to_string(root.join("sysfs/governor")).unwrap(),
            "ondemand\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("sysfs/gadget")).unwrap(),
            "none\n"
        );
        assert!(
            !mount_log.exists(),
            "trip {trip}: mounts touched: {:?}",
            fs::read_to_string(&mount_log).unwrap_or_default()
        );
        assert!(!ruelle.join("crash-revert").exists(), "trip {trip}");
    }
    assert_eq!(fs::read_to_string(&runs).unwrap().lines().count(), 20);
    assert_eq!(fs::read_to_string(&count).unwrap().trim(), "20");
}
