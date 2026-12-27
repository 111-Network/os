//! Monotonic anti-replay floor (`state/floor.json`, root-written 0644). Daemon AND
//! helper refuse anything lower, regardless of what an incoming manifest claims
//! (replayed old-but-valid signatures included).

use crate::calver::Calver;
use crate::manifest::ChannelManifest;
use anyhow::Context;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Floor {
    pub schema: u32,
    /// Empty string = unset (never refuses on that dimension).
    pub highest_release: String,
    pub highest_manifest_date: String,
    pub highest_keychain_generation: u32,
}

impl Floor {
    pub fn initial() -> Self {
        Floor {
            schema: 1,
            highest_release: String::new(),
            highest_manifest_date: String::new(),
            highest_keychain_generation: 0,
        }
    }

    /// True iff the candidate is below the floor in any dimension (i.e. must be refused).
    ///
    /// The stored floor is root-written but still treated as untrusted input: a
    /// non-empty stored calver that fails to parse refuses everything on that
    /// dimension (fail closed, never silently permissive).
    pub fn refuses(
        &self,
        release: &Calver,
        manifest_date: &Calver,
        keychain_generation: u32,
    ) -> bool {
        let below_calver = |stored: &str, candidate: &Calver| -> bool {
            if stored.is_empty() {
                return false; // unset dimension
            }
            match stored.parse::<Calver>() {
                Ok(floor_cv) => *candidate < floor_cv,
                Err(_) => true, // corrupt stored value: fail closed
            }
        };
        below_calver(&self.highest_release, release)
            || below_calver(&self.highest_manifest_date, manifest_date)
            || keychain_generation < self.highest_keychain_generation
    }

    /// Missing file → `Ok(None)` (fresh install has no floor yet); corrupt → Err, and as root
    /// one that is not root's own too (`install::layout::read_roots_file`): the helper then
    /// refuses the update, and `111 install` sets the floor again.
    pub fn read(path: &std::path::Path) -> anyhow::Result<Option<Self>> {
        let Some(bytes) = crate::install::layout::read_roots_file(path, 4096)? else {
            return Ok(None);
        };
        let floor: Floor = serde_json::from_slice(&bytes)
            .with_context(|| format!("corrupt floor file {}", path.display()))?;
        anyhow::ensure!(
            floor.schema == 1,
            "unsupported floor schema {} in {}",
            floor.schema,
            path.display()
        );
        Ok(Some(floor))
    }

    /// Raise the floor at `path` to a verified manifest that is being installed: its release, its
    /// date and the highest keychain generation, each on its own and none ever lowered. The helper
    /// and `111 install` both do it, before they flip `current`.
    pub fn raise(path: &std::path::Path, manifest: &ChannelManifest) -> anyhow::Result<()> {
        let stored = Self::read(path)?;
        let mut floor = stored.clone().unwrap_or_else(Self::initial);
        let raise = |stored: &mut String, to: &Calver| {
            // one that does not parse refuses everything, and stays
            if stored.is_empty() || stored.parse::<Calver>().is_ok_and(|s| *to > s) {
                *stored = to.to_string();
            }
        };
        raise(&mut floor.highest_release, &manifest.release());
        raise(&mut floor.highest_manifest_date, &manifest.date());
        for key in manifest.keychain() {
            floor.highest_keychain_generation =
                floor.highest_keychain_generation.max(key.generation);
        }
        if stored.as_ref() != Some(&floor) {
            floor.write(path)?;
        }
        Ok(())
    }

    /// Root-only writer; atomic (tmp + fsync + rename), mode 0644.
    pub fn write(&self, path: &std::path::Path) -> anyhow::Result<()> {
        let json = serde_json::to_vec_pretty(self).context("serialize floor")?;
        crate::util::fs::atomic_write(path, &json, 0o644)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn cv(s: &str) -> Calver {
        Calver::from_str(s).unwrap()
    }

    #[test]
    fn refuses_matrix() {
        let mut f = Floor::initial();
        // Empty floor refuses nothing.
        assert!(!f.refuses(&cv("2020.1.1"), &cv("2020.1.1"), 0));

        f.highest_release = "2026.10.12".into();
        f.highest_manifest_date = "2026.10.12".into();
        f.highest_keychain_generation = 2;

        // Below in each dimension.
        assert!(f.refuses(&cv("2026.10.11"), &cv("2026.10.12"), 2));
        assert!(f.refuses(&cv("2026.10.12"), &cv("2026.10.11"), 2));
        assert!(f.refuses(&cv("2026.10.12"), &cv("2026.10.12"), 1)); // replayed old generation
                                                                     // Equal is not below (re-issuing the current state is allowed here; the
                                                                     // installer's <= installed-version check lives elsewhere).
        assert!(!f.refuses(&cv("2026.10.12"), &cv("2026.10.12"), 2));
        // Above on every dimension.
        assert!(!f.refuses(&cv("2026.10.13"), &cv("2026.10.13"), 3));
    }

    #[test]
    fn corrupt_stored_calver_fails_closed() {
        let mut f = Floor::initial();
        f.highest_release = "not-a-calver".into();
        assert!(f.refuses(&cv("2999.1.1"), &cv("2999.1.1"), 99));
    }

    #[test]
    fn read_missing_is_none_corrupt_is_err() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("floor.json");
        assert!(Floor::read(&p).unwrap().is_none());
        std::fs::write(&p, b"{not json").unwrap();
        assert!(Floor::read(&p).is_err());
        // schema mismatch
        std::fs::write(&p, br#"{"schema":2,"highest_release":"","highest_manifest_date":"","highest_keychain_generation":0}"#).unwrap();
        assert!(Floor::read(&p).is_err());
    }

    #[test]
    fn write_roundtrip_mode_0644() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("state/floor.json");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        let mut f = Floor::initial();
        f.highest_release = "2026.10.12".into();
        f.highest_keychain_generation = 1;
        f.write(&p).unwrap();
        assert_eq!(p.metadata().unwrap().permissions().mode() & 0o777, 0o644);
        assert_eq!(Floor::read(&p).unwrap().unwrap(), f);
    }
}
