//! Boot-time kiosk takeover controls, safe revert to stock Kobo Nickel,
//! and the 3-crashes-in-10-minutes crash-loop guard.

use std::fs;
use std::path::Path;

pub const DEFAULT_CRASH_LIMIT: usize = 3;
pub const DEFAULT_CRASH_WINDOW_SECS: u64 = 600;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CrashOutcome {
    /// Allowed to restart Ruelle (recorded crash count within sliding window).
    RestartAllowed { recent_crashes: usize },
    /// Crash-loop threshold reached: `enabled` removed and `crash-revert` written.
    RevertedToNickel { recent_crashes: usize },
}

/// Returns true iff Ruelle kiosk takeover is enabled and no revert trigger is active.
pub fn is_takeover_enabled(data_dir: &Path) -> bool {
    data_dir.join("enabled").exists() && !data_dir.join("revert").exists()
}

/// Cleanly disables Ruelle takeover so stock Kobo Nickel boots on next start.
pub fn request_revert(data_dir: &Path) -> Result<(), String> {
    fs::create_dir_all(data_dir).map_err(|e| format!("create {}: {e}", data_dir.display()))?;
    let enabled = data_dir.join("enabled");
    if enabled.exists() {
        fs::remove_file(&enabled).map_err(|e| format!("remove {}: {e}", enabled.display()))?;
    }
    fs::write(data_dir.join("revert"), "requested\n")
        .map_err(|e| format!("write revert marker: {e}"))?;
    Ok(())
}

/// Record a non-zero Ruelle exit at `now_epoch_secs` and enforce the
/// 3-crashes-in-10-minutes crash-loop guard.
pub fn record_crash_and_evaluate(
    data_dir: &Path,
    now_epoch_secs: u64,
    limit: usize,
    window_secs: u64,
) -> Result<CrashOutcome, String> {
    fs::create_dir_all(data_dir).map_err(|e| format!("create {}: {e}", data_dir.display()))?;
    let log_path = data_dir.join("crash-log");
    let existing = fs::read_to_string(&log_path).unwrap_or_default();

    let cutoff = now_epoch_secs.saturating_sub(window_secs);
    let mut recent: Vec<u64> = existing
        .lines()
        .filter_map(|line| line.trim().parse::<u64>().ok())
        .filter(|ts| *ts >= cutoff && *ts <= now_epoch_secs)
        .collect();
    recent.push(now_epoch_secs);

    let serialized = recent
        .iter()
        .map(|ts| ts.to_string())
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(&log_path, serialized).map_err(|e| format!("write {}: {e}", log_path.display()))?;

    if recent.len() >= limit {
        let enabled = data_dir.join("enabled");
        if enabled.exists() {
            let _ = fs::remove_file(&enabled);
        }
        let _ = fs::write(
            data_dir.join("crash-revert"),
            format!(
                "auto-reverted after {} crashes within {}s at {}\n",
                recent.len(),
                window_secs,
                now_epoch_secs
            ),
        );
        return Ok(CrashOutcome::RevertedToNickel {
            recent_crashes: recent.len(),
        });
    }

    Ok(CrashOutcome::RestartAllowed {
        recent_crashes: recent.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn crash_loop_guard_auto_disables_takeover_on_third_crash_within_30s() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("enabled"), "1\n").unwrap();
        assert!(is_takeover_enabled(dir.path()));

        assert_eq!(
            record_crash_and_evaluate(dir.path(), 1000, 3, 30).unwrap(),
            CrashOutcome::RestartAllowed { recent_crashes: 1 }
        );
        assert!(is_takeover_enabled(dir.path()));

        assert_eq!(
            record_crash_and_evaluate(dir.path(), 1012, 3, 30).unwrap(),
            CrashOutcome::RestartAllowed { recent_crashes: 2 }
        );
        assert!(is_takeover_enabled(dir.path()));

        assert_eq!(
            record_crash_and_evaluate(dir.path(), 1025, 3, 30).unwrap(),
            CrashOutcome::RevertedToNickel { recent_crashes: 3 }
        );
        assert!(!is_takeover_enabled(dir.path()));
        assert!(!dir.path().join("enabled").exists());
        assert!(dir.path().join("crash-revert").exists());
    }

    #[test]
    fn old_crashes_outside_window_do_not_trigger_revert() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("enabled"), "1\n").unwrap();

        record_crash_and_evaluate(dir.path(), 1000, 3, 30).unwrap();
        record_crash_and_evaluate(dir.path(), 1010, 3, 30).unwrap();
        // 45 seconds later — previous two crashes have aged out
        let outcome = record_crash_and_evaluate(dir.path(), 1055, 3, 30).unwrap();
        assert_eq!(outcome, CrashOutcome::RestartAllowed { recent_crashes: 1 });
        assert!(is_takeover_enabled(dir.path()));
    }

    #[test]
    fn explicit_revert_removes_enabled_and_writes_revert_marker() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("enabled"), "1\n").unwrap();
        request_revert(dir.path()).unwrap();
        assert!(!is_takeover_enabled(dir.path()));
        assert!(!dir.path().join("enabled").exists());
        assert!(dir.path().join("revert").exists());
    }
}
