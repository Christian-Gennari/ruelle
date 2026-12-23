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
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

/// Release manifest served by the Ruelle website.
pub const MANIFEST_URL: &str = "https://ruelle.nostos.page/release.json";

/// Ruelle update key (raw ed25519 public key, hex).
pub const OTA_PUBLIC_KEY_HEX: &str =
    "9d51db0f657ec9f9c12d72a0e352b4e5ff3dc9111553dfe2dfd3c2289af82af7";

/// Largest package ruelled accepts (0.3.9 is about 20 MB).
const MAX_PACKAGE_BYTES: u64 = 64 * 1024 * 1024;

/// Free space kept on the storage partition on top of six package sizes
/// (download, then the unpacked copy and the files being replaced, which take
/// about two and a half package sizes each).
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
    let part = dir.join("KoboRoot.tgz.part");
    let final_path = dir.join("KoboRoot.tgz");
    let free = fixed_free_space.or_else(|| ruelle_core::disk_space_bytes(&dir).map(|(f, _)| f));
    if let Some(free) = free {
        let needed = manifest.size_bytes.saturating_mul(6) + UPDATE_SPACE_RESERVE;
        if free < needed {
            let _ = fs::remove_file(&part);
            return Err("not enough free space for the update. Manage storage".into());
        }
    }

    download_with_resume(agent, manifest, &part, &final_path)
}

fn sync_parent(path: &Path) {
    if let Some(parent) = path.parent() {
        if let Ok(dir) = File::open(parent) {
            let _ = dir.sync_all();
        }
    }
}

fn part_file_len(part: &Path) -> u64 {
    fs::metadata(part)
        .ok()
        .filter(|meta| meta.is_file())
        .map(|meta| meta.len())
        .unwrap_or(0)
}

fn content_range_start(header: &str) -> Option<u64> {
    let rest = header.trim().strip_prefix("bytes ")?;
    let (range, _) = rest.split_once('/')?;
    let (start, _) = range.split_once('-')?;
    start.trim().parse().ok()
}

/// Downloads the package, resuming a partial `.part` file with an HTTP Range
/// request. A truncated transfer keeps the partial file for the next try; a
/// complete file with the wrong size or hash is removed.
fn download_with_resume(
    agent: &ureq::Agent,
    manifest: &Manifest,
    part: &Path,
    final_path: &Path,
) -> Result<PathBuf, String> {
    let mut existing = part_file_len(part);
    if existing >= manifest.size_bytes {
        let _ = fs::remove_file(part);
        existing = 0;
    }
    let mut fresh_retry = false;
    loop {
        let mut req = agent.get(&manifest.url);
        if existing > 0 {
            req = req.set("Range", &format!("bytes={existing}-"));
        }
        let resp = match req.call() {
            Ok(resp) => resp,
            Err(ureq::Error::Status(416, _)) if existing > 0 && !fresh_retry => {
                let _ = fs::remove_file(part);
                existing = 0;
                fresh_retry = true;
                continue;
            }
            Err(e) => return Err(format!("download failed: {e}")),
        };
        if existing > 0 && resp.status() == 206 {
            let resume_ok = resp
                .header("Content-Range")
                .and_then(content_range_start)
                .is_some_and(|start| start == existing);
            if !resume_ok {
                let _ = fs::remove_file(part);
                if !fresh_retry {
                    fresh_retry = true;
                    existing = 0;
                    continue;
                }
                return Err("the download did not resume from the expected position".into());
            }
            match download_into(
                resp.into_reader(),
                part,
                final_path,
                manifest,
                existing,
                true,
            ) {
                Ok(path) => return Ok(path),
                Err(e) if e.contains("does not match") && !fresh_retry => {
                    let _ = fs::remove_file(part);
                    existing = 0;
                    fresh_retry = true;
                    continue;
                }
                Err(e) => return Err(e),
            }
        }
        return receive_download(resp.into_reader(), part, final_path, manifest);
    }
}

fn receive_download<R: Read>(
    reader: R,
    part: &Path,
    final_path: &Path,
    manifest: &Manifest,
) -> Result<PathBuf, String> {
    download_into(reader, part, final_path, manifest, 0, false)
}

fn download_into<R: Read>(
    reader: R,
    part: &Path,
    final_path: &Path,
    manifest: &Manifest,
    offset: u64,
    append: bool,
) -> Result<PathBuf, String> {
    let mut hasher = Sha256::new();
    let mut file = if append {
        let mut existing =
            File::open(part).map_err(|e| format!("cannot resume the download: {e}"))?;
        let len = existing
            .metadata()
            .map_err(|e| format!("cannot resume the download: {e}"))?
            .len();
        if len != offset {
            return Err("cannot resume the download: wrong size".into());
        }
        // Hash the partial file so the final checksum covers all bytes.
        let mut buf = [0u8; 32 * 1024];
        loop {
            let n = existing
                .read(&mut buf)
                .map_err(|_| "cannot resume the download".to_string())?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        OpenOptions::new()
            .append(true)
            .open(part)
            .map_err(|e| format!("cannot resume the download: {e}"))?
    } else {
        let _ = fs::remove_file(part);
        File::create(part).map_err(|e| format!("cannot write the download: {e}"))?
    };
    let limit = manifest.size_bytes.saturating_sub(offset).saturating_add(1);
    if let Err(e) = copy_download(reader.take(limit), &mut file, &mut hasher) {
        let _ = file.sync_all();
        return Err(e);
    }
    if let Err(e) = file.sync_all() {
        drop(file);
        let _ = fs::remove_file(part);
        return Err(format!("cannot write the download: {e}"));
    }
    drop(file);

    let actual_len = fs::metadata(part).map(|m| m.len()).unwrap_or(0);
    if actual_len < manifest.size_bytes {
        return Err("download interrupted".into());
    }
    if actual_len > manifest.size_bytes {
        let _ = fs::remove_file(part);
        return Err("the download does not match the signed release".into());
    }
    let sha = format!("{:x}", hasher.finalize());
    if !sha.eq_ignore_ascii_case(manifest.sha256.trim()) {
        let _ = fs::remove_file(part);
        return Err("the download does not match the signed release".into());
    }
    fs::rename(part, final_path).map_err(|e| {
        let _ = fs::remove_file(part);
        format!("cannot keep the download: {e}")
    })?;
    sync_parent(final_path);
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
    // The backup stays in place until the whole rollback succeeds. Removing
    // the live file first means restoring on a full disk needs no extra space;
    // a power loss repeats the copy from the same backup.
    match fs::remove_file(live) {
        Ok(()) => {}
        Err(e)
            if e.kind() == std::io::ErrorKind::NotFound
                || e.raw_os_error() == Some(libc::ENOTDIR) => {}
        Err(e) => return Err(format!("cannot restore {}: {e}", live.display())),
    }
    fs::copy(backup, live).map_err(|e| format!("cannot restore {}: {e}", live.display()))?;
    set_mode(live, mode);
    if let Ok(file) = File::open(live) {
        let _ = file.sync_all();
    }
    Ok(())
}

/// Undoes a half-finished update after power loss and removes stale download
/// fragments. The old files are copied back into place while the rollback
/// folder stays until every file is restored.
pub fn recover_interrupted_update(data_dir: &Path, etc_root: &Path) -> Result<(), String> {
    recover_update(data_dir, etc_root, None)
}

fn recover_update(
    data_dir: &Path,
    etc_root: &Path,
    keep_package: Option<&Path>,
) -> Result<(), String> {
    let update_root = update_dir(data_dir);
    let _ = fs::remove_file(update_root.join("KoboRoot.tgz.part"));
    let _ = fs::remove_dir_all(update_root.join("staged"));
    let downloaded = update_root.join("KoboRoot.tgz");
    let keep = keep_package.and_then(|p| fs::canonicalize(p).ok());
    let downloaded_canonical = fs::canonicalize(&downloaded).ok();
    if keep.is_none() || keep != downloaded_canonical {
        let _ = fs::remove_file(&downloaded);
    }
    let rollback = rollback_dir(data_dir);
    if !rollback.exists() {
        return Ok(());
    }
    if !rollback.is_dir() {
        let _ = fs::remove_file(&rollback);
        return Ok(());
    }
    // A completed update waits for the boot shim to confirm the new shell
    // starts. The backups must stay in place until then.
    if rollback.join("installed").is_file() {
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
        // An earlier update can still wait for its first good start. Its
        // marker goes first, so a power loss here cannot leave a marker next
        // to a half-deleted or mixed set of backups.
        match fs::remove_file(dir.join("installed")) {
            Ok(()) => unsafe { libc::sync() }, // SAFETY: sync(2) cannot fail.
            Err(e)
                if e.kind() == std::io::ErrorKind::NotFound
                    || e.raw_os_error() == Some(libc::ENOTDIR) => {}
            Err(e) => return Err(format!("cannot prepare update backup: {e}")),
        }
        if let Err(e) = fs::remove_dir_all(&dir) {
            if e.kind() != std::io::ErrorKind::NotFound {
                return Err(format!("cannot prepare update backup: {e}"));
            }
        }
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
        // Plain newline list so the boot shim can restore files without a
        // JSON parser when a new version crashes at start.
        let files_body = if txn.entries.is_empty() {
            String::new()
        } else {
            format!("{}\n", txn.entries.join("\n"))
        };
        let files_path = txn.dir.join("files");
        fs::write(&files_path, files_body)
            .map_err(|e| format!("cannot write update backup list: {e}"))?;
        File::open(&files_path)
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
        let marker = self.dir.join("installed");
        fs::write(&marker, b"1\n").map_err(|e| format!("cannot finish the update: {e}"))?;
        File::open(&marker)
            .and_then(|f| f.sync_all())
            .map_err(|e| format!("cannot finish the update: {e}"))?;
        self.committed = true;
        // The installed marker makes this a pending update: keep the old
        // files until the boot shim sees the new shell start well (or rolls
        // them back if it crashes). Removing prepared means a crash from
        // here on is still a completed swap, never a half-replaced one.
        let _ = fs::remove_file(self.dir.join("prepared"));
        // SAFETY: sync(2) takes no arguments and cannot fail.
        unsafe { libc::sync() };
        Ok(())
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
/// files installed. The previous files stay in `update/rollback` until the
/// boot shim confirms the new shell starts; reader data (`ruelle.db`, notes,
/// books, saved networks) is never in the package, so a rollback after a
/// newer database schema was written leaves that database in place.
pub fn apply_package(package: &Path, data_dir: &Path, etc_root: &Path) -> Result<usize, String> {
    apply_package_inner(package, data_dir, etc_root, None)
}

fn apply_package_inner(
    package: &Path,
    data_dir: &Path,
    etc_root: &Path,
    power_loss_after: Option<usize>,
) -> Result<usize, String> {
    recover_update(data_dir, etc_root, Some(package))?;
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

        // Same version twice is refused: no update loop.
        let older = download_verified(&agent, &m, &pk, dir.path(), "0.3.2", "0.3.2");
        assert!(older.unwrap_err().contains("up to date"));

        // An older signed release is refused too: no downgrade.
        let downgrade = signed_manifest(&kp, "0.3.0");
        let old = download_verified(&agent, &downgrade, &pk, dir.path(), "0.3.2", "0.3.0");
        assert!(old.unwrap_err().contains("up to date"));

        let mut unsigned = m.clone();
        unsigned.ota_signature = "00".repeat(64);
        let bad = download_verified(&agent, &unsigned, &pk, dir.path(), "0.3.1", "0.3.2");
        assert!(bad.unwrap_err().contains("signature"));

        let mut http = m.clone();
        http.url = "http://example.invalid/KoboRoot.tgz".into();
        let plain = download_verified(&agent, &http, &pk, dir.path(), "0.3.1", "0.3.2");
        assert!(plain.unwrap_err().contains("HTTPS"));
    }

    #[test]
    fn sign_ota_script_signs_a_test_key_and_refuses_a_foreign_key() {
        use std::process::Command;
        let openssl_ok = Command::new("openssl")
            .arg("version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        assert!(openssl_ok, "openssl is required in the dev container");

        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("test-key.pem");
        let gen = Command::new("openssl")
            .args(["genpkey", "-algorithm", "ED25519", "-out"])
            .arg(&key)
            .status()
            .unwrap();
        assert!(gen.success());
        let der = Command::new("openssl")
            .args(["pkey", "-in"])
            .arg(&key)
            .args(["-pubout", "-outform", "DER"])
            .output()
            .unwrap();
        assert!(der.status.success());
        let pk_bytes = der.stdout[der.stdout.len() - 32..].to_vec();
        let pk_hex = hex(&pk_bytes);

        let repo = dir.path().join("repo");
        fs::create_dir_all(repo.join("kobo/release")).unwrap();
        fs::create_dir_all(repo.join("daemon/src")).unwrap();
        let src_script = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("kobo/release/sign-ota.sh");
        let script = repo.join("kobo/release/sign-ota.sh");
        fs::copy(&src_script, &script).unwrap();
        fs::write(
            repo.join("daemon/src/update.rs"),
            format!("pub const OTA_PUBLIC_KEY_HEX: &str =\n    \"{pk_hex}\";\n"),
        )
        .unwrap();

        let package = dir.path().join("KoboRoot.tgz");
        let data = b"test package bytes\n";
        fs::write(&package, data).unwrap();
        let out = Command::new("bash")
            .arg(&script)
            .args(["1.2.3"])
            .arg(&package)
            .arg(&key)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let text = String::from_utf8_lossy(&out.stdout);
        let field = |name: &str| {
            text.lines()
                .find_map(|l| l.strip_prefix(name))
                .map(str::trim)
                .map(str::to_string)
                .unwrap_or_else(|| panic!("missing {name} in {text}"))
        };
        let sha = field("sha256:");
        let size: u64 = field("size_bytes:").parse().unwrap();
        let sig = field("ota_signature:");
        let mut hasher = Sha256::new();
        hasher.update(data);
        assert_eq!(sha, format!("{:x}", hasher.finalize()));
        assert_eq!(size, data.len() as u64);
        let manifest = Manifest {
            available: true,
            version: "1.2.3".into(),
            url: "https://example.invalid/KoboRoot.tgz".into(),
            size_bytes: size,
            sha256: sha.clone(),
            ota_signature: sig.clone(),
        };
        assert!(verify_manifest(&manifest, &pk_bytes).is_ok());
        assert!(verify_manifest(&manifest, keypair().public_key().as_ref()).is_err());

        let bad_version = Command::new("bash")
            .arg(&script)
            .args(["1.2"])
            .arg(&package)
            .arg(&key)
            .output()
            .unwrap();
        assert!(!bad_version.status.success());

        let other_key = dir.path().join("other-key.pem");
        let gen_other = Command::new("openssl")
            .args(["genpkey", "-algorithm", "ED25519", "-out"])
            .arg(&other_key)
            .status()
            .unwrap();
        assert!(gen_other.success());
        let mismatch = Command::new("bash")
            .arg(&script)
            .args(["1.2.3"])
            .arg(&package)
            .arg(&other_key)
            .output()
            .unwrap();
        assert!(!mismatch.status.success());
        assert!(
            String::from_utf8_lossy(&mismatch.stderr).contains("does not match"),
            "stderr: {}",
            String::from_utf8_lossy(&mismatch.stderr)
        );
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
        assert_eq!(
            fs::read(&part).unwrap().len(),
            2,
            "a partial download stays for resume"
        );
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

    #[test]
    fn resuming_a_truncated_download_uses_the_partial_file() {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("pkg.part");
        let final_path = dir.path().join("pkg.tgz");
        let payload = b"hello world";
        let mut hasher = Sha256::new();
        hasher.update(payload);
        let manifest = Manifest {
            available: true,
            version: "0.3.2".into(),
            url: "https://example.invalid/KoboRoot.tgz".into(),
            size_bytes: payload.len() as u64,
            sha256: format!("{:x}", hasher.finalize()),
            ota_signature: String::new(),
        };
        assert_eq!(content_range_start("bytes 6-10/11"), Some(6));
        assert_eq!(content_range_start("bytes */11"), None);
        assert_eq!(content_range_start("garbage"), None);

        fs::write(&part, b"hello ").unwrap();
        let err = download_into(&b"wor"[..], &part, &final_path, &manifest, 6, true).unwrap_err();
        assert!(err.contains("interrupted"), "{err}");
        assert_eq!(fs::read(&part).unwrap(), b"hello wor");
        assert!(!final_path.exists());
        let out = download_into(&b"ld"[..], &part, &final_path, &manifest, 9, true).unwrap();
        assert_eq!(out, final_path);
        assert_eq!(fs::read(&final_path).unwrap(), payload);
        assert!(!part.exists());
    }

    #[test]
    fn pending_update_is_kept_until_boot_confirmation_and_leftovers_are_cleaned() {
        let dir = tempfile::tempdir().unwrap();
        let (data, etc) = old_install(dir.path());
        fs::create_dir_all(data.join("logs")).unwrap();
        fs::write(data.join("ruelle.db"), b"notes and places").unwrap();
        let pkg = build_package(dir.path(), GOOD);
        assert_eq!(apply_package(&pkg, &data, &etc).unwrap(), 4);
        let rollback = update_dir(&data).join("rollback");
        assert!(rollback.join("installed").is_file());
        assert!(!rollback.join("prepared").exists());
        assert_eq!(
            fs::read(rollback.join("data/bin/ruelle-shell")).unwrap(),
            b"shell v1"
        );
        let files = fs::read_to_string(rollback.join("files")).unwrap();
        assert!(files.contains("data/bin/ruelle-shell"));
        assert!(files.contains("etc/udev/rules.d/99-ruelle-os.rules"));
        // A daemon restart while the update waits for its health check must
        // not roll the new files back and must clean stray staging files.
        let staged = update_dir(&data).join("staged");
        fs::create_dir_all(staged.join("data")).unwrap();
        fs::write(staged.join("data/junk"), b"x").unwrap();
        fs::write(update_dir(&data).join("KoboRoot.tgz.part"), b"x").unwrap();
        fs::write(update_dir(&data).join("KoboRoot.tgz"), b"leftover").unwrap();
        recover_interrupted_update(&data, &etc).unwrap();
        assert_eq!(
            fs::read(data.join("bin/ruelle-shell")).unwrap(),
            b"shell v2"
        );
        assert_eq!(
            fs::read(data.join("ruelle.db")).unwrap(),
            b"notes and places"
        );
        assert!(rollback.join("installed").is_file());
        assert!(!staged.exists());
        assert!(!update_dir(&data).join("KoboRoot.tgz.part").exists());
        assert!(!update_dir(&data).join("KoboRoot.tgz").exists());
    }

    #[test]
    fn rollback_keeps_reader_data_and_an_older_binary_can_open_the_database() {
        let dir = tempfile::tempdir().unwrap();
        let (data, etc) = old_install(dir.path());
        let store = ruelle_core::store::RuelleStore::open(data.join("ruelle.db")).unwrap();
        let book = ruelle_core::store::StoredBook {
            id: "book-1".into(),
            title: "Kept Book".into(),
            author: "Author".into(),
            format: "epub".into(),
            file_path: None,
            file_sha256: String::new(),
            file_size: 0,
            cover_sha256: None,
            shelf_tags: vec![],
            reading_status: "reading".into(),
            updated_at: "2026-12-19T00:00:00Z".into(),
            deleted: false,
            work_id: None,
            has_file: true,
        };
        store.upsert_book(&book).unwrap();
        store.set_kv("device_name", "Kobo Test").unwrap();
        drop(store);

        let pkg = build_package(dir.path(), GOOD);
        assert_eq!(apply_package(&pkg, &data, &etc).unwrap(), 4);
        // Simulate rollback by restoring the backed-up files, leaving data.
        let rollback = update_dir(&data).join("rollback");
        for line in fs::read_to_string(rollback.join("files")).unwrap().lines() {
            let (kind, rel) = line.split_once('/').unwrap();
            let live = match kind {
                "data" => data.join(rel),
                "etc" => etc.join(rel),
                _ => continue,
            };
            let backup = rollback.join(kind).join(rel);
            if backup.is_file() {
                fs::copy(&backup, &live).unwrap();
            }
        }
        assert_eq!(
            fs::read(data.join("bin/ruelle-shell")).unwrap(),
            b"shell v1"
        );
        let reopened = ruelle_core::store::RuelleStore::open(data.join("ruelle.db")).unwrap();
        assert_eq!(
            reopened.get_book("book-1").unwrap().unwrap().title,
            "Kept Book"
        );
        assert_eq!(
            reopened.get_kv("device_name").unwrap().as_deref(),
            Some("Kobo Test")
        );
    }
}
