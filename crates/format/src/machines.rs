//! Machine profile files (S24): `<data_dir>/machines/<id>.json`.

use std::fs;
use std::path::{Path, PathBuf};

use openlaser_machine::{MachineId, MachineProfile, ProfileStore, jpt_m7_200, jpt_m7_200_sim, om_gantries, validate_profile};

/// Returns the per-user OpenLaser data directory when the platform can provide one.
pub fn profiles_dir() -> Option<PathBuf> {
    craft_settings::paths::data_dir("OpenLaser").map(|dir| dir.join("machines"))
}

/// What [`load_split`] found: the profiles, the files it could not use, and what it changed in memory while loading.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadedProfiles {
    pub profiles: Vec<MachineProfile>,
    /// A file (or the whole folder) that was not loaded: its machine is on the built-in settings.
    pub skipped: Vec<String>,
    /// A file that loaded, with something a person should know (job limits raised from an earlier default).
    pub notes: Vec<String>,
}

/// Loads valid saved profiles over the built-ins. Invalid files are skipped and reported; the messages also carry
/// the notes about files that did load ([`load_split`] keeps the two apart).
pub fn load_all(dir: Option<&Path>) -> (Vec<MachineProfile>, Vec<String>) {
    let LoadedProfiles { profiles, mut skipped, notes } = load_split(dir);
    skipped.extend(notes);
    (profiles, skipped)
}

/// [`load_all`], with the files that were skipped kept apart from the notes about files that loaded.
pub fn load_split(dir: Option<&Path>) -> LoadedProfiles {
    let mut profiles = vec![jpt_m7_200(), jpt_m7_200_sim()];
    profiles.extend(om_gantries());
    let mut messages = Vec::new();
    let mut notes = Vec::new();
    let Some(dir) = dir else {
        return LoadedProfiles { profiles, skipped: vec!["machine profile directory is unavailable".to_owned()], notes };
    };
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return LoadedProfiles { profiles, skipped: messages, notes },
        Err(error) => return LoadedProfiles { profiles, skipped: vec![format!("cannot read machine profile directory: {error}")], notes },
    };
    let mut paths = entries
        .filter_map(|entry| match entry {
            Ok(entry) if entry.path().extension().is_some_and(|ext| ext == "json") => Some(Ok(entry.path())),
            Ok(_) => None,
            Err(error) => Some(Err(error)),
        })
        .collect::<Vec<_>>();
    paths.sort_by(|a, b| a.as_ref().ok().cmp(&b.as_ref().ok()));
    for path in paths {
        let path = match path {
            Ok(path) => path,
            Err(error) => {
                messages.push(format!("cannot enumerate machine profiles: {error}"));
                continue;
            }
        };
        let loaded = fs::read(&path)
            .map_err(|error| error.to_string())
            .and_then(|bytes| serde_json::from_slice::<MachineProfile>(&bytes).map_err(|error| error.to_string()))
            .and_then(|profile| {
                validate_id(&profile.id.0)?;
                let stem = path.file_stem().and_then(|stem| stem.to_str()).ok_or_else(|| "profile filename is not valid UTF-8".to_owned())?;
                if stem != profile.id.0 {
                    return Err(format!("profile file stem `{stem}` does not match id `{}`", profile.id.0));
                }
                validate_profile(&profile).map(|()| profile).map_err(|errors| errors.join("; "))
            });
        match loaded {
            Ok(mut profile) => {
                if profile.limits.upgrade_legacy() {
                    notes.push(format!(
                        "{}: job limits raised from an earlier default to {} paths / {} points per path / {} points per pass (the file is unchanged)",
                        profile.id.0, profile.limits.max_paths, profile.limits.max_points_per_path, profile.limits.max_points_per_pass
                    ));
                }
                if let Some(existing) = profiles.iter_mut().find(|item| item.id == profile.id) {
                    *existing = profile;
                } else {
                    profiles.push(profile);
                }
            }
            Err(error) => messages.push(format!("skipped invalid machine profile {}: {error}", path.display())),
        }
    }
    LoadedProfiles { profiles, skipped: messages, notes }
}

/// Atomic profile-file store used only by human surfaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirProfileStore {
    dir: PathBuf,
}

impl DirProfileStore {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }
}

impl ProfileStore for DirProfileStore {
    fn save(&self, profile: &MachineProfile) -> Result<(), String> {
        validate_profile(profile).map_err(|errors| errors.join("; "))?;
        validate_id(&profile.id.0)?;
        fs::create_dir_all(&self.dir).map_err(|error| error.to_string())?;
        let bytes = serde_json::to_vec_pretty(profile).map_err(|error| error.to_string())?;
        craft_atomic::atomic_write(&self.dir.join(format!("{}.json", profile.id.0)), &bytes).map_err(|error| error.to_string())
    }

    fn delete(&self, id: &MachineId) -> Result<(), String> {
        validate_id(&id.0)?;
        match fs::remove_file(self.dir.join(format!("{}.json", id.0))) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(format!("machine profile {} does not exist", id.0)),
            Err(error) => Err(error.to_string()),
        }
    }
}

fn validate_id(id: &str) -> Result<(), String> {
    let lowercase = id.to_ascii_lowercase();
    let reserved = matches!(lowercase.as_str(), "con" | "nul" | "aux" | "prn")
        || ["com", "lpt"].iter().any(|prefix| (0..=9).any(|number| lowercase == format!("{prefix}{number}")));
    if !reserved && (1..=64).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-') {
        Ok(())
    } else {
        Err("machine profile id must match [a-z0-9-]{1,64}".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_profile_shadows_builtin() {
        let dir = tempfile::tempdir().unwrap();
        let store = DirProfileStore::new(dir.path().to_path_buf());
        let mut profile = jpt_m7_200_sim();
        profile.name = "Saved simulator".to_owned();
        store.save(&profile).unwrap();
        let (all, messages) = load_all(Some(dir.path()));
        assert!(messages.is_empty());
        assert_eq!(all.iter().filter(|item| item.id == profile.id).count(), 1);
        assert_eq!(all.iter().find(|item| item.id == profile.id).map(|item| item.name.as_str()), Some("Saved simulator"));
    }

    /// Regression (Alexandre, 2026-11-04): a profile saved with the prototype's 3000 / 2000 limits refused every
    /// ordinary fill. It loads with the new defaults; a limit the person chose is kept; one over the ceiling is refused.
    #[test]
    fn saved_legacy_limits_load_as_the_new_defaults_and_chosen_ones_stay() {
        use openlaser_machine::JobLimits;
        let dir = tempfile::tempdir().unwrap();
        let store = DirProfileStore::new(dir.path().to_path_buf());
        let mut profile = jpt_m7_200_sim();
        profile.limits = JobLimits::LEGACY;
        store.save(&profile).unwrap();
        let (all, messages) = load_all(Some(dir.path()));
        let loaded = all.iter().find(|item| item.id == profile.id).unwrap();
        assert_eq!(loaded.limits, JobLimits::DEFAULT);
        assert!(messages.len() == 1 && messages[0].contains("job limits raised"), "{messages:?}");

        // 0.1.4's defaults, written by a 0.1.4 Device Settings save, move on too.
        profile.limits = JobLimits::V014;
        store.save(&profile).unwrap();
        let (all, messages) = load_all(Some(dir.path()));
        assert_eq!(all.iter().find(|item| item.id == profile.id).unwrap().limits, openlaser_machine::JobLimits::DEFAULT);
        assert_eq!(messages.len(), 1, "{messages:?}");

        profile.limits = JobLimits { max_paths: 5000, max_points_per_path: 2000, max_points_per_pass: 20_000 };
        store.save(&profile).unwrap();
        let (all, messages) = load_all(Some(dir.path()));
        assert_eq!(all.iter().find(|item| item.id == profile.id).unwrap().limits, profile.limits);
        assert!(messages.is_empty(), "{messages:?}");

        profile.limits.max_points_per_pass = JobLimits::CEILING.max_points_per_pass + 1;
        let bytes = serde_json::to_vec(&profile).unwrap();
        fs::write(dir.path().join(format!("{}.json", profile.id.0)), bytes).unwrap();
        let (all, messages) = load_all(Some(dir.path()));
        assert_eq!(all.iter().find(|item| item.id == profile.id).unwrap().limits, JobLimits::DEFAULT, "the built-in stays");
        assert!(messages.len() == 1 && messages[0].contains("at or under"), "{messages:?}");
    }

    /// A profile saved before 0.1.5 loads with raised job limits: that is a note, never a skipped file, so the
    /// hardware tool does not refuse the machine (it did, 0.1.5 to 0.1.7).
    #[test]
    fn a_profile_on_an_earlier_default_loads_with_a_note_and_is_not_skipped() {
        for earlier in [openlaser_machine::JobLimits::LEGACY, openlaser_machine::JobLimits::V014] {
            let dir = tempfile::tempdir().unwrap();
            let mut profile = jpt_m7_200();
            profile.limits = earlier;
            fs::write(dir.path().join(format!("{}.json", profile.id.0)), serde_json::to_vec(&profile).unwrap()).unwrap();
            let loaded = load_split(Some(dir.path()));
            assert!(loaded.skipped.is_empty(), "{:?}", loaded.skipped);
            assert!(loaded.notes.len() == 1 && loaded.notes[0].contains("job limits raised"), "{:?}", loaded.notes);
            assert_eq!(loaded.profiles.iter().find(|item| item.id == profile.id).unwrap().limits, openlaser_machine::JobLimits::DEFAULT);
        }
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("bad.json"), b"{}").unwrap();
        let loaded = load_split(Some(dir.path()));
        assert!(loaded.skipped.len() == 1 && loaded.notes.is_empty(), "an invalid file is still skipped");
    }

    #[test]
    fn invalid_profile_file_is_skipped_with_message() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("bad.json"), b"{}").unwrap();
        let (all, messages) = load_all(Some(dir.path()));
        assert_eq!(all.len(), 5);
        assert_eq!(messages.len(), 1);
        assert!(messages[0].contains("bad.json"));
    }

    #[test]
    fn profile_loader_checks_id_filename_and_windows_reserved_names() {
        for reserved in ["con", "nul", "aux", "prn", "com0", "com1", "com9", "lpt0", "lpt1", "lpt9"] {
            assert!(validate_id(reserved).is_err(), "accepted reserved id {reserved}");
        }
        for fine in ["com10", "lpt", "console", "jpt-m7-200"] {
            assert!(validate_id(fine).is_ok(), "refused id {fine}");
        }
        let dir = tempfile::tempdir().unwrap();
        let profile = jpt_m7_200_sim();
        let bytes = serde_json::to_vec(&profile).unwrap();
        fs::write(dir.path().join("other.json"), bytes).unwrap();
        let (_, messages) = load_all(Some(dir.path()));
        assert_eq!(messages.len(), 1);
        assert!(messages[0].contains("does not match id"));
    }

    /// A file whose stem matches its id is still refused when the id itself is not allowed.
    fn loads_with_id(id: &str) -> (Vec<MachineProfile>, Vec<String>) {
        let dir = tempfile::tempdir().unwrap();
        let mut profile = jpt_m7_200_sim();
        profile.id = MachineId(id.to_owned());
        fs::write(dir.path().join(format!("{id}.json")), serde_json::to_vec(&profile).unwrap()).unwrap();
        load_all(Some(dir.path()))
    }

    #[test]
    fn profile_loader_refuses_invalid_ids_even_when_the_stem_matches() {
        let (all, messages) = loads_with_id("Bad_Id");
        assert_eq!(all.len(), 5, "{messages:?}");
        assert_eq!(messages.len(), 1);
        assert!(messages[0].contains("[a-z0-9-]"), "{messages:?}");
    }

    /// Windows cannot create `con.json` at all; elsewhere the loader must still refuse the reserved id.
    #[cfg(not(windows))]
    #[test]
    fn profile_loader_refuses_reserved_ids() {
        let (all, messages) = loads_with_id("con");
        assert_eq!(all.len(), 5, "{messages:?}");
        assert_eq!(messages.len(), 1);
        assert!(messages[0].contains("[a-z0-9-]"), "{messages:?}");
    }
}
