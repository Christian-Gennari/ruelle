//! In-app Ruelle updates over Wi-Fi (#89).
//!
//! Updating by copying `KoboRoot.tgz` over USB means sharing the storage
//! partition with a computer and restarting the Kobo, and a Kobo that finds
//! damaged storage at boot formats it. An in-app update avoids both: ruelled
//! downloads the release itself, checks it, writes only Ruelle's own files
//! while the Kobo keeps the storage mounted, and Ruelle relaunches without a
//! restart.
//!
//! Trust: the release manifest (`release.json` on the Ruelle website) carries
//! an ed25519 signature over [`signed_statement`] (version, SHA-256 and size),
//! made with Ruelle's update key. ruelled installs a package only when that
//! signature verifies against [`OTA_PUBLIC_KEY_HEX`], the manifest version is
//! newer than the running one, and the downloaded file has exactly the signed
//! size and SHA-256. Network I/O runs only on the reader's explicit request.

use crate::sync::{RadioGate, RadioGuard};
use ruelle_protocol::UpdateInfoDto;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

/// Release manifest served by the Ruelle website.
pub const MANIFEST_URL: &str = "https://ruelle.nostos.page/release.json";

/// Ruelle update key (raw ed25519 public key, hex).
pub const OTA_PUBLIC_KEY_HEX: &str =
    "9d51db0f657ec9f9c12d72a0e352b4e5ff3dc9111553dfe2dfd3c2289af82af7";

/// Largest package ruelled accepts (the 0.3 packages are about 6 MB).
const MAX_PACKAGE_BYTES: u64 = 64 * 1024 * 1024;

/// Free space kept on the storage partition on top of three package sizes
/// (download, unpacked copy, files being replaced).
const UPDATE_SPACE_RESERVE: u64 = 50 * 1024 * 1024;

/// The udev rule is the only file outside Ruelle's folder that a package may
/// carry; it lives on the root filesystem.
const UDEV_RULE: &str = "etc/udev/rules.d/99-ruelle-os.rules";
const DATA_PREFIX: &str = "mnt/onboard/.adds/ruelle/";

#[derive(Debug, Clone, Deserialize)]
pub struct Manifest {
    #[serde(default)]
    pub available: bool,
    pub version: String,
    pub url: String,
    pub size_bytes: u64,
    pub sha256: String,
    #[serde(default)]
    pub ota_signature: String,
}

/// The exact bytes the update key signs for a release.
pub fn signed_statement(version: &str, sha256: &str, size_bytes: u64) -> String {
    format!(
        "ruelle-ota-v1\n{version}\n{}\n{size_bytes}\n",
        sha256.to_ascii_lowercase()
    )
}

fn decode_hex(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

/// Checks the manifest's signature against `public_key` (raw ed25519 bytes).
pub fn verify_manifest(manifest: &Manifest, public_key: &[u8]) -> Result<(), String> {
    let sig = decode_hex(&manifest.ota_signature)
        .filter(|s| s.len() == 64)
        .ok_or("this release has no valid update signature")?;
    if decode_hex(&manifest.sha256).map(|h| h.len()) != Some(32) {
        return Err("this release has no valid checksum".into());
    }
    let statement = signed_statement(&manifest.version, &manifest.sha256, manifest.size_bytes);
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, public_key)
        .verify(statement.as_bytes(), &sig)
        .map_err(|_| "the update signature does not match Ruelle's update key".to_string())
}

fn parse_version(v: &str) -> Option<(u64, u64, u64)> {
    let mut parts = v.trim().trim_start_matches('v').split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// True when `latest` is a strictly newer `x.y.z` version than `current`.
pub fn is_newer(latest: &str, current: &str) -> bool {
    match (parse_version(latest), parse_version(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(60))
        .user_agent(concat!("RuelleOS/", env!("CARGO_PKG_VERSION")))
        .build()
}

fn fetch_manifest(agent: &ureq::Agent, url: &str) -> Result<Manifest, String> {
    agent
        .get(url)
        .call()
        .map_err(|e| format!("could not reach the Ruelle website: {e}"))?
        .into_json::<Manifest>()
        .map_err(|e| format!("the release information is not readable: {e}"))
}

fn info(manifest: &Manifest, current: &str) -> UpdateInfoDto {
    UpdateInfoDto {
        current: current.to_string(),
        latest: manifest.version.clone(),
        available: manifest.available && is_newer(&manifest.version, current),
        size_bytes: manifest.size_bytes,
    }
}

/// Fetches the release manifest and reports whether a newer Ruelle exists.
pub fn check<R: RadioGate>(radio: &mut R, current: &str) -> Result<UpdateInfoDto, String> {
    let _wifi = RadioGuard::acquire(radio).map_err(|e| e.to_string())?;
    let manifest = fetch_manifest(&agent(), MANIFEST_URL)?;
    Ok(info(&manifest, current))
}

/// Downloads, verifies and installs the newest Ruelle. `expected` is the
/// version the reader agreed to install; a different manifest version stops.
pub fn install<R: RadioGate>(
    radio: &mut R,
    data_dir: &Path,
    current: &str,
    expected: &str,
) -> Result<String, String> {
    let public_key = decode_hex(OTA_PUBLIC_KEY_HEX).ok_or("invalid built-in update key")?;
    let package = {
        let _wifi = RadioGuard::acquire(radio).map_err(|e| e.to_string())?;
        let agent = agent();
        let manifest = fetch_manifest(&agent, MANIFEST_URL)?;
        download_verified(&agent, &manifest, &public_key, data_dir, current, expected)?
    };
    let result = apply_package(&package, data_dir, Path::new("/etc"));
    let _ = fs::remove_file(&package);
    let installed = result?;
    Ok(format!("Installed Ruelle {expected} ({installed} files)"))
}

fn update_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("update")
}

/// Verifies the manifest, then downloads the package into Ruelle's update
/// folder, checking its size and SHA-256 as it arrives.
pub fn download_verified(
    agent: &ureq::Agent,
    manifest: &Manifest,
    public_key: &[u8],
    data_dir: &Path,
    current: &str,
    expected: &str,
) -> Result<PathBuf, String> {
    if !manifest.available {
        return Err("no release is available".into());
    }
    if manifest.version != expected {
        return Err(format!(
            "the available version changed to {}; check again",
            manifest.version
        ));
    }
    if !is_newer(&manifest.version, current) {
        return Err(format!("Ruelle {current} is already up to date"));
    }
    if manifest.size_bytes == 0 || manifest.size_bytes > MAX_PACKAGE_BYTES {
        return Err("the release has an unexpected size".into());
    }
    if !manifest.url.starts_with("https://") {
        return Err("the release is not served over HTTPS".into());
    }
    verify_manifest(manifest, public_key)?;

    let dir = update_dir(data_dir);
    fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    if let Some((free, _)) = ruelle_core::disk_space_bytes(&dir) {
        let needed = manifest.size_bytes.saturating_mul(3) + UPDATE_SPACE_RESERVE;
        if free < needed {
            return Err("not enough free space for the update. Manage storage".into());
        }
    }

    let part = dir.join("KoboRoot.tgz.part");
    let final_path = dir.join("KoboRoot.tgz");
    let resp = agent
        .get(&manifest.url)
        .call()
        .map_err(|e| format!("download failed: {e}"))?;
    let mut reader = resp.into_reader().take(manifest.size_bytes + 1);
    let mut file = File::create(&part).map_err(|e| format!("cannot write the download: {e}"))?;
    let mut hasher = Sha256::new();
    let mut total = 0u64;
    let mut buf = [0u8; 32 * 1024];
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("download interrupted: {e}"))?;
        if n == 0 {
            break;
        }
        total += n as u64;
        hasher.update(&buf[..n]);
        file.write_all(&buf[..n])
            .map_err(|e| format!("cannot write the download: {e}"))?;
    }
    file.sync_all()
        .map_err(|e| format!("cannot write the download: {e}"))?;
    drop(file);

    let sha = format!("{:x}", hasher.finalize());
    if total != manifest.size_bytes || !sha.eq_ignore_ascii_case(manifest.sha256.trim()) {
        let _ = fs::remove_file(&part);
        return Err("the download does not match the signed release".into());
    }
    fs::rename(&part, &final_path).map_err(|e| format!("cannot keep the download: {e}"))?;
    Ok(final_path)
}

enum Target {
    Data(PathBuf),
    Etc(PathBuf),
    Skip,
}

/// Maps a package path to where it installs. Anything that is not Ruelle's
/// own folder or its udev rule is refused, so a package can never touch the
/// rest of the Kobo.
fn target_for(path: &str) -> Result<Target, String> {
    let path = path.trim_start_matches("./");
    if path == UDEV_RULE {
        return Ok(Target::Etc(PathBuf::from(
            "udev/rules.d/99-ruelle-os.rules",
        )));
    }
    let rest = path
        .strip_prefix(DATA_PREFIX)
        .ok_or_else(|| format!("the package contains an unexpected file: {path}"))?;
    let rel = PathBuf::from(rest);
    if rel.as_os_str().is_empty() || !rel.components().all(|c| matches!(c, Component::Normal(_))) {
        return Err(format!("the package contains an unsafe path: {path}"));
    }
    // The reader's own state stays as it is.
    if rest == "enabled" || rest.starts_with("logs/") {
        return Ok(Target::Skip);
    }
    Ok(Target::Data(rel))
}

/// Unpacks `package` into a staging folder, checks it, then moves Ruelle's
/// files into `data_dir` and the udev rule under `etc_root`. Nothing is
/// replaced unless the whole package unpacked cleanly. Returns the number of
/// files installed.
pub fn apply_package(package: &Path, data_dir: &Path, etc_root: &Path) -> Result<usize, String> {
    let staging = update_dir(data_dir).join("staged");
    let _ = fs::remove_dir_all(&staging);
    let result = stage_and_install(package, data_dir, etc_root, &staging);
    let _ = fs::remove_dir_all(&staging);
    result
}

fn stage_and_install(
    package: &Path,
    data_dir: &Path,
    etc_root: &Path,
    staging: &Path,
) -> Result<usize, String> {
    let file = File::open(package).map_err(|e| format!("cannot open the update: {e}"))?;
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(file));
    let mut staged: Vec<(PathBuf, Target)> = Vec::new();
    let entries = archive
        .entries()
        .map_err(|e| format!("the update is not a valid package: {e}"))?;
    for entry in entries {
        let mut entry = entry.map_err(|e| format!("the update is not a valid package: {e}"))?;
        let kind = entry.header().entry_type();
        let path = entry
            .path()
            .map_err(|e| format!("the update is not a valid package: {e}"))?
            .to_string_lossy()
            .into_owned();
        if kind.is_dir() {
            continue;
        }
        if !kind.is_file() {
            return Err(format!("the package contains an unexpected entry: {path}"));
        }
        let target = target_for(&path)?;
        let rel = match &target {
            Target::Skip => continue,
            Target::Data(rel) => Path::new("data").join(rel),
            Target::Etc(rel) => Path::new("etc").join(rel),
        };
        let dest = staging.join(&rel);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("cannot unpack the update: {e}"))?;
        }
        let mut out = File::create(&dest).map_err(|e| format!("cannot unpack the update: {e}"))?;
        std::io::copy(&mut entry, &mut out)
            .map_err(|e| format!("cannot unpack the update: {e}"))?;
        out.sync_all()
            .map_err(|e| format!("cannot unpack the update: {e}"))?;
        staged.push((dest, target));
    }

    for required in ["bin/ruelle-shell", "bin/ruelled", "scripts/ruelle-boot.sh"] {
        if !staging.join("data").join(required).is_file() {
            return Err(format!("the update is missing {required}"));
        }
    }

    // Binaries last: an interrupted update then still starts the old ones
    // with the new scripts, which the crash guard can recover from.
    staged.sort_by_key(|(_, t)| match t {
        Target::Data(rel) if rel.starts_with("bin") => 2,
        _ => 1,
    });
    let mut installed = 0usize;
    for (src, target) in staged {
        match target {
            Target::Skip => {}
            Target::Data(rel) => {
                let dest = data_dir.join(&rel);
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent)
                        .map_err(|e| format!("cannot install {}: {e}", rel.display()))?;
                }
                // Same partition as the staging folder: a rename replaces
                // the old file in one step.
                fs::rename(&src, &dest)
                    .map_err(|e| format!("cannot install {}: {e}", rel.display()))?;
                set_mode(&dest, 0o755);
                installed += 1;
            }
            Target::Etc(rel) => {
                let dest = etc_root.join(&rel);
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent)
                        .map_err(|e| format!("cannot install {}: {e}", rel.display()))?;
                }
                let tmp = dest.with_extension("rules.ruelle-new");
                fs::copy(&src, &tmp)
                    .map_err(|e| format!("cannot install {}: {e}", rel.display()))?;
                set_mode(&tmp, 0o644);
                fs::rename(&tmp, &dest)
                    .map_err(|e| format!("cannot install {}: {e}", rel.display()))?;
                installed += 1;
            }
        }
    }
    // SAFETY: sync(2) takes no arguments and cannot fail.
    unsafe { libc::sync() };
    Ok(installed)
}

fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::KeyPair;

    fn keypair() -> ring::signature::Ed25519KeyPair {
        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = ring::signature::Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        ring::signature::Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap()
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn signed_manifest(kp: &ring::signature::Ed25519KeyPair, version: &str) -> Manifest {
        let sha = "ab".repeat(32);
        let size = 1234;
        let sig = kp.sign(signed_statement(version, &sha, size).as_bytes());
        Manifest {
            available: true,
            version: version.into(),
            url: "https://example.invalid/KoboRoot.tgz".into(),
            size_bytes: size,
            sha256: sha,
            ota_signature: hex(sig.as_ref()),
        }
    }

    #[test]
    fn built_in_key_is_a_valid_ed25519_public_key() {
        assert_eq!(decode_hex(OTA_PUBLIC_KEY_HEX).unwrap().len(), 32);
    }

    /// Installs a real `make kobo-package` build into a temp folder:
    /// `RUELLE_PACKAGE=/work/out/ruelle-os/KoboRoot.tgz cargo test -p ruelled
    /// real_kobo_package -- --ignored`
    #[test]
    #[ignore]
    fn installs_a_real_kobo_package() {
        let package = std::env::var("RUELLE_PACKAGE").expect("RUELLE_PACKAGE");
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("ruelle");
        let etc = tmp.path().join("etc");
        fs::create_dir_all(data.join("logs")).unwrap();
        fs::write(data.join("ruelle.db"), b"library").unwrap();
        fs::create_dir_all(&etc).unwrap();
        let copy = tmp.path().join("KoboRoot.tgz");
        fs::copy(&package, &copy).unwrap();
        let n = apply_package(&copy, &data, &etc).unwrap();
        assert!(n >= 8, "installed {n} files");
        for f in [
            "bin/ruelle-shell",
            "bin/ruelled",
            "scripts/ruelle-boot.sh",
            "scripts/usb-gadget.sh",
        ] {
            assert!(data.join(f).is_file(), "{f}");
        }
        assert!(etc.join("udev/rules.d/99-ruelle-os.rules").is_file());
        assert!(!data.join("enabled").exists(), "enabled is not touched");
        assert_eq!(fs::read(data.join("ruelle.db")).unwrap(), b"library");
    }

    #[test]
    fn release_signing_script_output_verifies_with_the_built_in_key() {
        // Made by `kobo/release/sign-ota.sh 9.9.9 <file containing "test\n">`
        // with the real release key: proves openssl's signatures and ruelled
        // agree on the statement bytes.
        let m = Manifest {
            available: true,
            version: "9.9.9".into(),
            url: "https://example.invalid/KoboRoot.tgz".into(),
            size_bytes: 5,
            sha256: "f2ca1bb6c7e907d06dafe4687e579fce76b37e4e93b7605022da52e6ccc26fd2".into(),
            ota_signature: "8ec779eb802d87da2594065eda6c91df029a27232b06ee0b97e28a2fb4657e03\
                            6f9ea55399255de59986917bc6fc5c620f08666c1369b9d4f97141e482f56306"
                .into(),
        };
        let pk = decode_hex(OTA_PUBLIC_KEY_HEX).unwrap();
        assert!(verify_manifest(&m, &pk).is_ok());
    }

    #[test]
    fn signature_binds_version_checksum_and_size() {
        let kp = keypair();
        let pk = kp.public_key().as_ref().to_vec();
        let m = signed_manifest(&kp, "0.3.2");
        assert!(verify_manifest(&m, &pk).is_ok());

        let mut other_version = m.clone();
        other_version.version = "0.9.0".into();
        assert!(verify_manifest(&other_version, &pk).is_err());

        let mut other_sha = m.clone();
        other_sha.sha256 = "cd".repeat(32);
        assert!(verify_manifest(&other_sha, &pk).is_err());

        let mut other_size = m.clone();
        other_size.size_bytes += 1;
        assert!(verify_manifest(&other_size, &pk).is_err());

        let mut unsigned = m.clone();
        unsigned.ota_signature.clear();
        assert!(verify_manifest(&unsigned, &pk).is_err());

        let stranger = keypair();
        assert!(verify_manifest(&m, stranger.public_key().as_ref()).is_err());
    }

    #[test]
    fn only_strictly_newer_versions_are_offered() {
        assert!(is_newer("0.3.2", "0.3.1"));
        assert!(is_newer("0.10.0", "0.9.9"));
        assert!(is_newer("1.0.0", "0.99.99"));
        assert!(!is_newer("0.3.1", "0.3.1"));
        assert!(!is_newer("0.3.0", "0.3.1"));
        assert!(!is_newer("garbage", "0.3.1"));
        assert!(!is_newer("0.3", "0.3.1"));
    }

    #[test]
    fn download_refuses_unsigned_older_or_changed_releases_before_any_network() {
        let kp = keypair();
        let pk = kp.public_key().as_ref().to_vec();
        let dir = tempfile::tempdir().unwrap();
        let agent = agent();

        let m = signed_manifest(&kp, "0.3.2");
        let changed = download_verified(&agent, &m, &pk, dir.path(), "0.3.1", "0.3.3");
        assert!(changed.unwrap_err().contains("changed"));

        let older = download_verified(&agent, &m, &pk, dir.path(), "0.3.2", "0.3.2");
        assert!(older.unwrap_err().contains("up to date"));

        let mut unsigned = m.clone();
        unsigned.ota_signature = "00".repeat(64);
        let bad = download_verified(&agent, &unsigned, &pk, dir.path(), "0.3.1", "0.3.2");
        assert!(bad.unwrap_err().contains("signature"));

        let mut http = m.clone();
        http.url = "http://example.invalid/KoboRoot.tgz".into();
        let plain = download_verified(&agent, &http, &pk, dir.path(), "0.3.1", "0.3.2");
        assert!(plain.unwrap_err().contains("HTTPS"));
    }

    fn build_package(dir: &Path, entries: &[(&str, &[u8])]) -> PathBuf {
        let path = dir.join("KoboRoot.tgz");
        let gz = flate2::write::GzEncoder::new(
            File::create(&path).unwrap(),
            flate2::Compression::fast(),
        );
        let mut builder = tar::Builder::new(gz);
        for (name, data) in entries {
            // Write the name bytes directly so tests can build hostile
            // paths (`..`) that the tar builder itself refuses.
            let mut header = tar::Header::new_gnu();
            header.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
            header.set_size(data.len() as u64);
            header.set_mode(0o755);
            header.set_entry_type(tar::EntryType::Regular);
            header.set_cksum();
            builder.append(&header, *data).unwrap();
        }
        builder.into_inner().unwrap().finish().unwrap();
        path
    }

    const GOOD: &[(&str, &[u8])] = &[
        ("etc/udev/rules.d/99-ruelle-os.rules", b"rule v2"),
        ("mnt/onboard/.adds/ruelle/bin/ruelle-shell", b"shell v2"),
        ("mnt/onboard/.adds/ruelle/bin/ruelled", b"daemon v2"),
        (
            "mnt/onboard/.adds/ruelle/scripts/ruelle-boot.sh",
            b"boot v2",
        ),
        ("mnt/onboard/.adds/ruelle/enabled", b"1"),
        ("mnt/onboard/.adds/ruelle/logs/old.log", b"x"),
    ];

    #[test]
    fn installs_ruelle_files_and_udev_rule_but_keeps_reader_state() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("ruelle");
        let etc = dir.path().join("etc");
        fs::create_dir_all(data.join("bin")).unwrap();
        fs::write(data.join("bin/ruelle-shell"), "shell v1").unwrap();
        fs::write(data.join("ruelle.db"), "library").unwrap();
        let pkg = build_package(dir.path(), GOOD);

        let n = apply_package(&pkg, &data, &etc).unwrap();
        assert_eq!(n, 4);
        assert_eq!(
            fs::read(data.join("bin/ruelle-shell")).unwrap(),
            b"shell v2"
        );
        assert_eq!(fs::read(data.join("bin/ruelled")).unwrap(), b"daemon v2");
        assert_eq!(
            fs::read(data.join("scripts/ruelle-boot.sh")).unwrap(),
            b"boot v2"
        );
        assert_eq!(
            fs::read(etc.join("udev/rules.d/99-ruelle-os.rules")).unwrap(),
            b"rule v2"
        );
        assert_eq!(fs::read(data.join("ruelle.db")).unwrap(), b"library");
        assert!(
            !data.join("enabled").exists(),
            "reader state is not touched"
        );
        assert!(!data.join("logs/old.log").exists());
        assert!(!data.join("update/staged").exists());
    }

    #[test]
    fn refuses_packages_that_reach_outside_ruelle_and_changes_nothing() {
        for bad in [
            "etc/init.d/rcS",
            "mnt/onboard/.kobo/KoboReader.sqlite",
            "mnt/onboard/.adds/ruelle/../../.kobo/x",
            "usr/local/Kobo/nickel",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let data = dir.path().join("ruelle");
            fs::create_dir_all(data.join("bin")).unwrap();
            fs::write(data.join("bin/ruelle-shell"), "shell v1").unwrap();
            let mut entries = GOOD.to_vec();
            entries.push((bad, b"evil"));
            let pkg = build_package(dir.path(), &entries);
            let err = apply_package(&pkg, &data, &dir.path().join("etc")).unwrap_err();
            assert!(
                err.contains("unexpected") || err.contains("unsafe"),
                "{bad}: {err}"
            );
            assert_eq!(
                fs::read(data.join("bin/ruelle-shell")).unwrap(),
                b"shell v1",
                "{bad}: nothing may be replaced"
            );
        }
    }

    #[test]
    fn refuses_a_package_without_ruelle_binaries() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("ruelle");
        let pkg = build_package(
            dir.path(),
            &[("mnt/onboard/.adds/ruelle/scripts/ruelle-boot.sh", b"boot")],
        );
        let err = apply_package(&pkg, &data, &dir.path().join("etc")).unwrap_err();
        assert!(err.contains("missing"), "{err}");
    }
}
