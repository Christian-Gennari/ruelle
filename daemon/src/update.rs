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
    download_verified_with_free_space(
        agent, manifest, public_key, data_dir, current, expected, None,
    )
}

fn download_verified_with_free_space(
    agent: &ureq::Agent,
    manifest: &Manifest,
    public_key: &[u8],
    data_dir: &Path,
    current: &str,
    expected: &str,
    fixed_free_space: Option<u64>,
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
    let free = fixed_free_space.or_else(|| ruelle_core::disk_space_bytes(&dir).map(|(f, _)| f));
    if let Some(free) = free {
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
    receive_download(resp.into_reader(), &part, &final_path, manifest)
}

fn receive_download<R: Read>(
    reader: R,
    part: &Path,
    final_path: &Path,
    manifest: &Manifest,
) -> Result<PathBuf, String> {
    let _ = fs::remove_file(part);
    let mut file = File::create(part).map_err(|e| format!("cannot write the download: {e}"))?;
    let mut hasher = Sha256::new();
    let total = match copy_download(reader.take(manifest.size_bytes + 1), &mut file, &mut hasher) {
        Ok(total) => total,
        Err(e) => {
            drop(file);
            let _ = fs::remove_file(part);
            return Err(e);
        }
    };
    if let Err(e) = file.sync_all() {
        drop(file);
        let _ = fs::remove_file(part);
        return Err(format!("cannot write the download: {e}"));
    }
    drop(file);

    let sha = format!("{:x}", hasher.finalize());
    if total != manifest.size_bytes || !sha.eq_ignore_ascii_case(manifest.sha256.trim()) {
        let _ = fs::remove_file(part);
        return Err("the download does not match the signed release".into());
    }
    fs::rename(part, final_path).map_err(|e| {
        let _ = fs::remove_file(part);
        format!("cannot keep the download: {e}")
    })?;
    Ok(final_path.to_path_buf())
}

fn copy_download<R: Read>(
    mut reader: R,
    file: &mut File,
    hasher: &mut Sha256,
) -> Result<u64, String> {
    let mut total = 0u64;
    let mut buf = [0u8; 32 * 1024];
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|_| "download interrupted".to_string())?;
        if n == 0 {
            break;
        }
        total += n as u64;
        hasher.update(&buf[..n]);
        file.write_all(&buf[..n])
            .map_err(|_| "cannot write the download".to_string())?;
    }
    Ok(total)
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

fn rollback_dir(data_dir: &Path) -> PathBuf {
    update_dir(data_dir).join("rollback")
}

fn restore_file(backup: &Path, live: &Path, mode: u32) -> Result<(), String> {
    if let Some(parent) = live.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot restore {}: {e}", live.display()))?;
    }
    let name = live
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    let tmp = live.with_file_name(format!(".{name}.ruelle-restore"));
    let _ = fs::remove_file(&tmp);
    fs::copy(backup, &tmp).map_err(|e| format!("cannot restore {}: {e}", live.display()))?;
    set_mode(&tmp, mode);
    fs::rename(&tmp, live).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("cannot restore {}: {e}", live.display())
    })
}

/// Undoes a half-finished update after power loss and removes stale download
/// fragments. The old files are copied back into place while the rollback
/// folder stays until every file is restored.
pub fn recover_interrupted_update(data_dir: &Path, etc_root: &Path) -> Result<(), String> {
    let _ = fs::remove_file(update_dir(data_dir).join("KoboRoot.tgz.part"));
    let rollback = rollback_dir(data_dir);
    if !rollback.exists() {
        return Ok(());
    }
    if !rollback.is_dir() {
        let _ = fs::remove_file(&rollback);
        return Ok(());
    }
    if !rollback.join("prepared").is_file() {
        let _ = fs::remove_dir_all(&rollback);
        return Ok(());
    }
    let manifest = fs::read_to_string(rollback.join("manifest"))
        .map_err(|e| format!("cannot read the update rollback list: {e}"))?;
    let entries: Vec<String> = serde_json::from_str(&manifest)
        .map_err(|e| format!("cannot read the update rollback list: {e}"))?;
    for entry in entries {
        let Some((kind, rel)) = entry.split_once('/') else {
            continue;
        };
        let (live, mode) = match kind {
            "data" => (data_dir.join(rel), 0o755),
            "etc" => (etc_root.join(rel), 0o644),
            _ => continue,
        };
        let backup = rollback.join(kind).join(rel);
        if backup.is_file() {
            restore_file(&backup, &live, mode)?;
        } else {
            match fs::remove_file(&live) {
                Ok(()) => {}
                Err(e)
                    if e.kind() == std::io::ErrorKind::NotFound
                        || e.raw_os_error() == Some(libc::ENOTDIR) => {}
                Err(e) => return Err(format!("cannot remove {}: {e}", live.display())),
            }
        }
    }
    discard_rollback(&rollback).map_err(|e| format!("cannot finish update rollback: {e}"))?;
    // SAFETY: sync(2) takes no arguments and cannot fail.
    unsafe { libc::sync() };
    Ok(())
}

/// Ends a transaction whose live files are complete. Each step is on disk
/// before the next: the live files, then the missing marker, then the missing
/// backups. A marker next to a half-deleted backup would make the next start
/// delete live files. A backup that stays behind is harmless without a marker.
fn discard_rollback(dir: &Path) -> std::io::Result<()> {
    // SAFETY: sync(2) takes no arguments and cannot fail.
    unsafe { libc::sync() };
    fs::remove_file(dir.join("prepared"))?;
    unsafe { libc::sync() };
    if let Err(e) = fs::remove_dir_all(dir) {
        eprintln!("ruelled: update backup not removed: {e}");
    }
    Ok(())
}

struct UpdateTxn<'a> {
    data_dir: &'a Path,
    etc_root: &'a Path,
    dir: PathBuf,
    entries: Vec<String>,
    prepared: bool,
    committed: bool,
}

impl<'a> UpdateTxn<'a> {
    fn prepare(
        plan: &[(PathBuf, Target)],
        data_dir: &'a Path,
        etc_root: &'a Path,
    ) -> Result<Self, String> {
        let dir = rollback_dir(data_dir);
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).map_err(|e| format!("cannot prepare update backup: {e}"))?;
        let mut txn = Self {
            data_dir,
            etc_root,
            dir,
            entries: Vec::new(),
            prepared: false,
            committed: false,
        };
        for (_, target) in plan {
            let (kind, rel, live) = match target {
                Target::Skip => continue,
                Target::Data(rel) => ("data", rel, data_dir.join(rel)),
                Target::Etc(rel) => ("etc", rel, etc_root.join(rel)),
            };
            if live.exists() {
                let backup = txn.dir.join(kind).join(rel);
                if let Some(parent) = backup.parent() {
                    fs::create_dir_all(parent)
                        .map_err(|e| format!("cannot prepare update backup: {e}"))?;
                }
                fs::copy(&live, &backup)
                    .map_err(|e| format!("cannot back up {}: {e}", live.display()))?;
                let file = File::open(&backup)
                    .map_err(|e| format!("cannot back up {}: {e}", live.display()))?;
                file.sync_all()
                    .map_err(|e| format!("cannot back up {}: {e}", live.display()))?;
            }
            txn.entries
                .push(format!("{kind}/{}", rel.to_string_lossy()));
        }
        let manifest = serde_json::to_vec(&txn.entries)
            .map_err(|e| format!("cannot write update backup list: {e}"))?;
        let manifest_path = txn.dir.join("manifest");
        fs::write(&manifest_path, manifest)
            .map_err(|e| format!("cannot write update backup list: {e}"))?;
        File::open(&manifest_path)
            .and_then(|f| f.sync_all())
            .map_err(|e| format!("cannot write update backup list: {e}"))?;
        let marker = txn.dir.join("prepared");
        fs::write(&marker, b"1\n").map_err(|e| format!("cannot write update backup list: {e}"))?;
        File::open(&marker)
            .and_then(|f| f.sync_all())
            .map_err(|e| format!("cannot write update backup list: {e}"))?;
        if let Ok(d) = File::open(&txn.dir) {
            let _ = d.sync_all();
        }
        txn.prepared = true;
        Ok(txn)
    }

    fn commit(mut self) -> Result<(), String> {
        self.committed = true;
        discard_rollback(&self.dir)
            .map_err(|e| format!("cannot finish the update: {e}"))
            .inspect_err(|_| self.committed = false)
    }
}

impl Drop for UpdateTxn<'_> {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        if self.prepared {
            let _ = recover_interrupted_update(self.data_dir, self.etc_root);
        } else {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

/// Unpacks `package` into a staging folder, checks it, then moves Ruelle's
/// files into `data_dir` and the udev rule under `etc_root`. Nothing is
/// replaced unless the whole package unpacked cleanly. Returns the number of
/// files installed.
pub fn apply_package(package: &Path, data_dir: &Path, etc_root: &Path) -> Result<usize, String> {
    apply_package_inner(package, data_dir, etc_root, None)
}

fn apply_package_inner(
    package: &Path,
    data_dir: &Path,
    etc_root: &Path,
    power_loss_after: Option<usize>,
) -> Result<usize, String> {
    recover_interrupted_update(data_dir, etc_root)?;
    let staging = update_dir(data_dir).join("staged");
    let _ = fs::remove_dir_all(&staging);
    let result = stage_and_install(package, data_dir, etc_root, &staging, power_loss_after);
    let _ = fs::remove_dir_all(&staging);
    result
}

fn stage_and_install(
    package: &Path,
    data_dir: &Path,
    etc_root: &Path,
    staging: &Path,
    power_loss_after: Option<usize>,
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
    let mut txn = Some(UpdateTxn::prepare(&staged, data_dir, etc_root)?);
    let mut installed = 0usize;
    for (src, target) in staged {
        if let Some(limit) = power_loss_after {
            if installed >= limit {
                if let Some(txn) = txn.take() {
                    std::mem::forget(txn);
                }
                return Err("simulated power loss".into());
            }
        }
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
                fs::copy(&src, &tmp).map_err(|e| {
                    let _ = fs::remove_file(&tmp);
                    format!("cannot install {}: {e}", rel.display())
                })?;
                set_mode(&tmp, 0o644);
                fs::rename(&tmp, &dest).map_err(|e| {
                    let _ = fs::remove_file(&tmp);
                    format!("cannot install {}: {e}", rel.display())
                })?;
                installed += 1;
            }
        }
    }
    if let Some(limit) = power_loss_after {
        if installed >= limit {
            if let Some(txn) = txn.take() {
                std::mem::forget(txn);
            }
            return Err("simulated power loss".into());
        }
    }
    if let Some(txn) = txn.take() {
        txn.commit()?;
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

    #[test]
    fn not_enough_space_refuses_the_update_before_any_network() {
        let kp = keypair();
        let pk = kp.public_key().as_ref().to_vec();
        let dir = tempfile::tempdir().unwrap();
        let m = signed_manifest(&kp, "0.3.2");
        let err = download_verified_with_free_space(
            &agent(),
            &m,
            &pk,
            dir.path(),
            "0.3.1",
            "0.3.2",
            Some(0),
        )
        .unwrap_err();
        assert!(err.contains("not enough free space"), "{err}");
        assert!(!update_dir(dir.path()).join("KoboRoot.tgz.part").exists());
        assert!(!update_dir(dir.path()).join("KoboRoot.tgz").exists());
    }

    struct FailingReader {
        sent: usize,
        fail_after: usize,
    }

    impl Read for FailingReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.sent >= self.fail_after {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::ConnectionReset,
                    "dropped",
                ));
            }
            let n = buf.len().min(self.fail_after - self.sent);
            buf[..n].fill(b'x');
            self.sent += n;
            Ok(n)
        }
    }

    #[test]
    fn interrupted_or_bad_download_never_replaces_the_old_package() {
        let dir = tempfile::tempdir().unwrap();
        let update = update_dir(dir.path());
        fs::create_dir_all(&update).unwrap();
        let part = update.join("KoboRoot.tgz.part");
        let final_path = update.join("KoboRoot.tgz");
        fs::write(&final_path, b"old bootable package").unwrap();

        let mut manifest = Manifest {
            available: true,
            version: "0.3.2".into(),
            url: "https://example.invalid/KoboRoot.tgz".into(),
            size_bytes: 5,
            sha256: "00".repeat(32),
            ota_signature: String::new(),
        };
        let err = receive_download(
            FailingReader {
                sent: 0,
                fail_after: 2,
            },
            &part,
            &final_path,
            &manifest,
        )
        .unwrap_err();
        assert!(err.contains("interrupted"), "{err}");
        assert!(!part.exists(), "partial update download must be removed");
        assert_eq!(fs::read(&final_path).unwrap(), b"old bootable package");

        // Wrong size/checksum leaves the old package in place too.
        let mut hasher = Sha256::new();
        hasher.update(b"hello");
        manifest.sha256 = format!("{:x}", hasher.finalize());
        manifest.size_bytes = 5;
        let err = receive_download(
            FailingReader {
                sent: 0,
                fail_after: 9,
            },
            &part,
            &final_path,
            &manifest,
        )
        .unwrap_err();
        assert!(err.contains("does not match"), "{err}");
        assert!(!part.exists());
        assert_eq!(fs::read(&final_path).unwrap(), b"old bootable package");

        let mut good: &[u8] = b"hello";
        let out = receive_download(&mut good, &part, &final_path, &manifest).unwrap();
        assert_eq!(out, final_path);
        assert!(!part.exists());
        assert_eq!(fs::read(&final_path).unwrap(), b"hello");
    }

    fn old_install(dir: &Path) -> (PathBuf, PathBuf) {
        let data = dir.join("ruelle");
        let etc = dir.join("etc");
        fs::create_dir_all(data.join("bin")).unwrap();
        fs::create_dir_all(data.join("scripts")).unwrap();
        fs::write(data.join("bin/ruelle-shell"), "shell v1").unwrap();
        fs::write(data.join("bin/ruelled"), "daemon v1").unwrap();
        fs::write(data.join("scripts/ruelle-boot.sh"), "boot v1").unwrap();
        fs::create_dir_all(etc.join("udev/rules.d")).unwrap();
        fs::write(etc.join("udev/rules.d/99-ruelle-os.rules"), "rule v1").unwrap();
        (data, etc)
    }

    fn assert_old_install(data: &Path, etc: &Path) {
        assert_eq!(
            fs::read(data.join("bin/ruelle-shell")).unwrap(),
            b"shell v1"
        );
        assert_eq!(fs::read(data.join("bin/ruelled")).unwrap(), b"daemon v1");
        assert_eq!(
            fs::read(data.join("scripts/ruelle-boot.sh")).unwrap(),
            b"boot v1"
        );
        assert_eq!(
            fs::read(etc.join("udev/rules.d/99-ruelle-os.rules")).unwrap(),
            b"rule v1"
        );
    }

    #[test]
    fn power_loss_while_replacing_files_keeps_the_old_version_bootable() {
        // Four files are replaced; losing power before each one (and after the
        // last) must restore the old version on the next start.
        for after in 0..=4 {
            let dir = tempfile::tempdir().unwrap();
            let (data, etc) = old_install(dir.path());
            let pkg = build_package(dir.path(), GOOD);
            let err = apply_package_inner(&pkg, &data, &etc, Some(after)).unwrap_err();
            assert!(err.contains("power loss"), "{err}");
            recover_interrupted_update(&data, &etc).unwrap();
            assert_old_install(&data, &etc);
            assert!(!update_dir(&data).join("rollback").exists());
            // The next update attempt still installs normally.
            assert_eq!(apply_package(&pkg, &data, &etc).unwrap(), 4);
            assert_eq!(
                fs::read(data.join("bin/ruelle-shell")).unwrap(),
                b"shell v2"
            );
        }
    }

    #[test]
    fn an_install_error_rolls_back_files_already_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let (data, etc) = old_install(dir.path());
        // A file where a directory must be makes one later entry fail after
        // the udev rule and boot script were already replaced.
        fs::write(data.join("extra"), b"not a directory").unwrap();
        let mut entries = GOOD.to_vec();
        entries.push(("mnt/onboard/.adds/ruelle/extra/file", b"new"));
        let pkg = build_package(dir.path(), &entries);
        let err = apply_package(&pkg, &data, &etc).unwrap_err();
        assert!(err.contains("install"), "{err}");
        assert_old_install(&data, &etc);
        assert!(!update_dir(&data).join("rollback").exists());
        assert!(!data.join("extra/file").exists());
    }
}
