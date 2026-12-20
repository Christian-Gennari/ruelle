//! USB Mass Storage handoff and `/mnt/onboard/Books` re-indexing.
//!
//! Ensures SQLite WAL is checkpointed and integrity-checked before unmounting
//! `/mnt/onboard`, hands storage cleanly to the Kobo USB mass storage gadget,
//! waits for host disconnect, remounts `/mnt/onboard`, and re-indexes sideloaded
//! EPUB/PDF books while preserving existing books by SHA-256 identity.

use crate::sync::DaemonPaths;
use ruelle_core::reader::{hash_file, BookDocument};
use ruelle_core::store::{RuelleStore, StoredBook};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

/// Named after the version: a new Ruelle may open what an old one could not.
const REINDEX_FAILED_KEY: &str = concat!("reindex_failed_books_", env!("CARGO_PKG_VERSION"));

/// Identity of a book file the last re-index could not open. Unchanged files
/// are not parsed again on every start; replacing or editing the file retries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
struct FailedFile {
    size: u64,
    modified_secs: u64,
    modified_nanos: u32,
}

fn file_signature(meta: &fs::Metadata) -> FailedFile {
    let modified = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok());
    FailedFile {
        size: meta.len(),
        modified_secs: modified.as_ref().map(|d| d.as_secs()).unwrap_or(0),
        modified_nanos: modified.map(|d| d.subsec_nanos()).unwrap_or(0),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReindexReport {
    pub scanned_files: usize,
    pub new_books: usize,
    pub updated_books: usize,
    pub skipped_files: usize,
}

/// Platform abstraction for unmounting `/mnt/onboard`, exposing Kobo's USB
/// mass storage gadget, waiting for eject/disconnect, and remounting.
pub trait UsbStorageDriver {
    fn expose_and_wait_for_disconnect(&mut self) -> Result<(), String>;
}

/// Script-backed USB mass storage handoff driver using
/// `/mnt/onboard/.adds/ruelle/scripts/usb-gadget.sh`.
#[derive(Debug, Clone)]
pub struct ScriptUsbStorageDriver {
    script_path: PathBuf,
}

impl ScriptUsbStorageDriver {
    pub const DEFAULT_SCRIPT: &'static str = "/mnt/onboard/.adds/ruelle/scripts/usb-gadget.sh";

    pub fn new<P: AsRef<Path>>(script_path: P) -> Self {
        Self {
            script_path: script_path.as_ref().to_path_buf(),
        }
    }
}

impl UsbStorageDriver for ScriptUsbStorageDriver {
    fn expose_and_wait_for_disconnect(&mut self) -> Result<(), String> {
        if !self.script_path.is_file() {
            return Err(format!(
                "usb gadget script missing at {}",
                self.script_path.display()
            ));
        }
        let output = Command::new("/bin/sh")
            .arg(&self.script_path)
            .arg("session")
            .env("RUELLE_USB_PARENT_PID", std::process::id().to_string())
            .output()
            .map_err(|e| format!("spawn {}: {e}", self.script_path.display()))?;
        if !output.status.success() {
            return Err(format!(
                "usb-gadget session failed ({}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(())
    }
}

/// Performs a complete, crash-safe USB Mass Storage handoff and re-index:
/// 1. Checkpoints & verifies SQLite WAL.
/// 2. Exposes `/mnt/onboard` over USB mass storage and waits for eject/remount.
/// 3. Re-scans `books_dir` for new/moved EPUB & PDF files.
pub fn run_usb_handoff<D: UsbStorageDriver>(
    store: &mut RuelleStore,
    paths: &DaemonPaths,
    driver: &mut D,
) -> Result<ReindexReport, String> {
    store
        .detach_for_usb()
        .map_err(|e| format!("pre-unmount sqlite checkpoint failed: {e}"))?;
    let usb_res = driver.expose_and_wait_for_disconnect();
    // If the storage is still unmounted, reopening the store would create a
    // shadow ruelle.db on the root filesystem. Keep the detached connection
    // and report the failure instead.
    let reattach_res = if paths.data_dir.is_dir() {
        store
            .reattach_after_usb()
            .map_err(|e| format!("post-usb sqlite reopen failed: {e}"))
    } else {
        Err("storage is not mounted after the USB session".into())
    };
    match (usb_res, reattach_res) {
        (Ok(()), Ok(())) => reindex_books_dir(store, &paths.books_dir),
        (Err(usb), Ok(())) => Err(usb),
        (Ok(()), Err(reattach)) => Err(reattach),
        (Err(usb), Err(reattach)) => Err(format!("{usb}; {reattach}")),
    }
}

/// Recursively scans `books_dir` for `.epub` and `.pdf` files, computes SHA-256,
/// extracts title/author metadata, and upserts them into `RuelleStore`.
/// Existing books matching `file_sha256` keep their canonical `book_id` so all
/// highlights, margin notes, topics, and reading progress stay intact.
pub fn reindex_books_dir(store: &RuelleStore, books_dir: &Path) -> Result<ReindexReport, String> {
    let mut report = ReindexReport {
        scanned_files: 0,
        new_books: 0,
        updated_books: 0,
        skipped_files: 0,
    };
    if !books_dir.exists() {
        return Ok(report);
    }

    let mut files = Vec::new();
    collect_book_files(books_dir, &mut files)?;
    files.sort();

    // Parsing every book takes minutes on the Kobo CPU. A file already in the
    // store at the same path and size is unchanged: skip it without opening.
    let known: std::collections::HashMap<String, StoredBook> = store
        .list_book_files()
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter_map(|b| b.file_path.clone().map(|p| (p, b)))
        .collect();
    let failed_raw = store.get_kv(REINDEX_FAILED_KEY).ok().flatten();
    let mut failed: BTreeMap<String, FailedFile> = failed_raw
        .as_deref()
        .and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or_default();
    let mut failed_changed = false;
    let mut seen_paths: HashSet<String> = HashSet::new();

    let now = now_iso_utc();
    for path in files {
        report.scanned_files += 1;
        let path_key = path.to_string_lossy().to_string();
        seen_paths.insert(path_key.clone());
        let meta = fs::metadata(&path).ok();
        let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
        let signature = meta.as_ref().map(file_signature);
        if let Some(k) = known.get(&path_key) {
            // A Nostos book deleted there keeps its row: never re-import its
            // file as a sideloaded book.
            if k.deleted || size == k.file_size {
                if failed.remove(&path_key).is_some() {
                    failed_changed = true;
                }
                continue;
            }
        }
        if signature.is_some() && failed.get(&path_key) == signature.as_ref() {
            report.skipped_files += 1;
            continue;
        }
        let opened = catch_unwind(AssertUnwindSafe(|| {
            BookDocument::open(&path).and_then(|doc| Ok((doc, hash_file(&path)?)))
        }));
        let (doc, (file_sha256, file_size)) = match opened {
            Ok(Ok(opened)) => opened,
            _ => {
                report.skipped_files += 1;
                if let Some(signature) = signature {
                    failed.insert(path_key, signature);
                    failed_changed = true;
                }
                continue;
            }
        };
        if failed.remove(&path_key).is_some() {
            failed_changed = true;
        }

        let path_str = path.to_string_lossy().to_string();
        if let Some(mut existing) = store
            .find_book_by_sha256(&file_sha256)
            .map_err(|e| e.to_string())?
        {
            let needs_update =
                existing.file_path.as_deref() != Some(path_str.as_str()) || existing.deleted;
            if needs_update {
                existing.file_path = Some(path_str);
                existing.deleted = false;
                existing.updated_at = now.clone();
                store.upsert_book(&existing).map_err(|e| e.to_string())?;
                report.updated_books += 1;
            }
            continue;
        }

        let book_id = format!("local-{}", &file_sha256[..16.min(file_sha256.len())]);
        let book = StoredBook {
            id: book_id,
            title: doc.title,
            author: doc.author,
            format: doc.format.as_str().to_string(),
            file_path: Some(path_str),
            file_sha256,
            file_size,
            cover_sha256: None,
            shelf_tags: vec!["Sideloaded".into()],
            reading_status: "unread".into(),
            updated_at: now.clone(),
            deleted: false,
            work_id: None,
            has_file: true,
        };
        store.upsert_book(&book).map_err(|e| e.to_string())?;
        report.new_books += 1;
    }
    let failed_before_prune = failed.len();
    failed.retain(|path, _| seen_paths.contains(path));
    if failed.len() != failed_before_prune {
        failed_changed = true;
    }
    if failed_changed {
        if let Ok(json) = serde_json::to_string(&failed) {
            let _ = store.set_kv(REINDEX_FAILED_KEY, &json);
        }
    }

    Ok(report)
}

fn collect_book_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|e| format!("read_dir {}: {e}", dir.display()))?;
    for entry in entries.flatten() {
        // Do not follow symlinks: a link loop under Books must not hang indexing.
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if file_type.is_dir() {
            // Skip hidden directories like .kobo or .adds
            if path
                .file_name()
                .and_then(|s| s.to_str())
                .map(|s| s.starts_with('.'))
                .unwrap_or(false)
            {
                continue;
            }
            collect_book_files(&path, out)?;
        } else if file_type.is_file() {
            let ext = path
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if ext == "epub" || ext == "pdf" {
                out.push(path);
            }
        }
    }
    Ok(())
}

fn now_iso_utc() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    format!("1970-01-01T00:00:{:02}Z+{}", secs % 60, secs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::tempdir;
    use zip::write::SimpleFileOptions;
    use zip::ZipWriter;

    fn write_minimal_epub(path: &Path, title: &str, author: &str, body: &str) {
        let file = fs::File::create(path).unwrap();
        let mut zip = ZipWriter::new(file);
        let opts = SimpleFileOptions::default();

        zip.start_file("META-INF/container.xml", opts).unwrap();
        zip.write_all(
            br#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#,
        )
        .unwrap();

        zip.start_file("OEBPS/content.opf", opts).unwrap();
        zip.write_all(
            format!(
                r#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>{title}</dc:title>
    <dc:creator>{author}</dc:creator>
  </metadata>
  <manifest>
    <item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine><itemref idref="ch1"/></spine>
</package>"#
            )
            .as_bytes(),
        )
        .unwrap();

        zip.start_file("OEBPS/ch1.xhtml", opts).unwrap();
        zip.write_all(
            format!(
                r#"<?xml version="1.0" encoding="utf-8"?>
<html xmlns="http://www.w3.org/1999/xhtml"><head><title>Ch 1</title></head><body><h1>Chapter One</h1><p>{body}</p></body></html>"#
            )
            .as_bytes(),
        )
        .unwrap();
        zip.finish().unwrap();
    }

    struct MockUsbDriver {
        books_dir: PathBuf,
        exposed: bool,
    }

    impl UsbStorageDriver for MockUsbDriver {
        fn expose_and_wait_for_disconnect(&mut self) -> Result<(), String> {
            self.exposed = true;
            // Simulate user copying a brand-new EPUB onto Kobo during USB session
            fs::create_dir_all(&self.books_dir).unwrap();
            write_minimal_epub(
                &self.books_dir.join("letters.epub"),
                "Letters from a Stoic",
                "Seneca",
                "We suffer more often in imagination than in reality.",
            );
            Ok(())
        }
    }

    #[test]
    fn usb_handoff_checkpoints_exposes_and_reindexes_sideloaded_books_without_duplicating() {
        let dir = tempdir().unwrap();
        let paths = DaemonPaths {
            data_dir: dir.path().join("data"),
            books_dir: dir.path().join("Books"),
        };
        let mut store = RuelleStore::open(paths.db_path()).unwrap();

        let mut driver = MockUsbDriver {
            books_dir: paths.books_dir.clone(),
            exposed: false,
        };

        let report1 = run_usb_handoff(&mut store, &paths, &mut driver).unwrap();
        assert!(driver.exposed);
        assert_eq!(report1.scanned_files, 1);
        assert_eq!(report1.new_books, 1);
        assert_eq!(report1.updated_books, 0);

        let books = store.list_books().unwrap();
        assert_eq!(books.len(), 1);
        assert_eq!(books[0].title, "Letters from a Stoic");
        assert_eq!(books[0].author, "Seneca");

        // Second reindex on unchanged file should not create a duplicate
        let report2 = reindex_books_dir(&store, &paths.books_dir).unwrap();
        assert_eq!(report2.scanned_files, 1);
        assert_eq!(report2.new_books, 0);
        assert_eq!(report2.updated_books, 0);
        assert_eq!(store.list_books().unwrap().len(), 1);
    }

    struct FailingUsbDriver;
    impl UsbStorageDriver for FailingUsbDriver {
        fn expose_and_wait_for_disconnect(&mut self) -> Result<(), String> {
            Err("unmount failed: storage is busy".into())
        }
    }

    #[test]
    fn failed_usb_handoff_still_reattaches_the_store() {
        let dir = tempdir().unwrap();
        let paths = DaemonPaths {
            data_dir: dir.path().join("data"),
            books_dir: dir.path().join("Books"),
        };
        let mut store = RuelleStore::open(paths.db_path()).unwrap();
        store.set_kv("device_name", "Kobo Test").unwrap();
        let err = run_usb_handoff(&mut store, &paths, &mut FailingUsbDriver).unwrap_err();
        assert!(err.contains("unmount failed"), "{err}");
        // The store is usable again after the failed session.
        assert_eq!(
            store.get_kv("device_name").unwrap().as_deref(),
            Some("Kobo Test")
        );
        store.set_kv("device_name", "Still Here").unwrap();
        assert_eq!(
            store.get_kv("device_name").unwrap().as_deref(),
            Some("Still Here")
        );
    }

    struct MissingStorageDriver {
        data_dir: PathBuf,
    }
    impl UsbStorageDriver for MissingStorageDriver {
        fn expose_and_wait_for_disconnect(&mut self) -> Result<(), String> {
            // The USB session left /mnt/onboard unmounted and moved the data
            // directory path away.
            fs::remove_dir_all(&self.data_dir).unwrap();
            Err("failed to remount /mnt/onboard".into())
        }
    }

    #[test]
    fn missing_storage_after_usb_failure_does_not_create_a_shadow_database() {
        let dir = tempdir().unwrap();
        let paths = DaemonPaths {
            data_dir: dir.path().join("data"),
            books_dir: dir.path().join("Books"),
        };
        let mut store = RuelleStore::open(paths.db_path()).unwrap();
        let mut driver = MissingStorageDriver {
            data_dir: paths.data_dir.clone(),
        };
        let err = run_usb_handoff(&mut store, &paths, &mut driver).unwrap_err();
        assert!(err.contains("failed to remount"), "{err}");
        assert!(err.contains("not mounted"), "{err}");
        assert!(
            !paths.data_dir.exists(),
            "reopening must not create a database on the root filesystem"
        );
    }

    #[test]
    fn usb_script_driver_reports_failure_and_passes_its_parent_pid() {
        let dir = tempdir().unwrap();
        let script = dir.path().join("usb-gadget.sh");
        fs::write(
            &script,
            "#!/bin/sh\necho \"$1:$RUELLE_USB_PARENT_PID\" > \"$0.log\"\necho busy >&2\nexit 3\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let mut driver = ScriptUsbStorageDriver::new(&script);
        let err = driver.expose_and_wait_for_disconnect().unwrap_err();
        assert!(err.contains("usb-gadget session failed"), "{err}");
        assert!(err.contains("busy"), "{err}");
        let log = fs::read_to_string(dir.path().join("usb-gadget.sh.log")).unwrap();
        assert_eq!(
            log.trim(),
            format!("session:{}", std::process::id()),
            "parent pid must reach the script"
        );
    }

    #[test]
    fn reindex_skips_unchanged_files_and_never_revives_deleted_books() {
        let dir = tempdir().unwrap();
        let books_dir = dir.path().join("Books");
        fs::create_dir_all(&books_dir).unwrap();
        let store = RuelleStore::open_in_memory().unwrap();
        let epub = books_dir.join("stoic.epub");
        write_minimal_epub(&epub, "Letters", "Seneca", "Hello");
        assert_eq!(reindex_books_dir(&store, &books_dir).unwrap().new_books, 1);

        // Same path and size: not opened again (garbage of the same length
        // would otherwise be skipped as unreadable or re-hashed).
        let len = fs::metadata(&epub).unwrap().len() as usize;
        fs::write(&epub, vec![b'x'; len]).unwrap();
        let r = reindex_books_dir(&store, &books_dir).unwrap();
        assert_eq!((r.new_books, r.updated_books, r.skipped_files), (0, 0, 0));

        // Deleted in Nostos while its file stayed: stays deleted.
        write_minimal_epub(&epub, "Letters", "Seneca", "Hello");
        let mut b = store.list_books().unwrap().remove(0);
        b.deleted = true;
        b.file_size = 1;
        store.upsert_book(&b).unwrap();
        let r = reindex_books_dir(&store, &books_dir).unwrap();
        assert_eq!((r.new_books, r.updated_books), (0, 0));
        assert!(store.list_books().unwrap().is_empty());
    }
}
