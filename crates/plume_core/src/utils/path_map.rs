use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

const RESERVED_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Bidirectional map between the paths stored in a package and the paths they
/// had to be written as on disk.
///
/// Windows cannot represent some names a package is allowed to contain (most
/// commonly a `:` in a `.deb` version, which turns the rest of the name into an
/// alternate data stream and leaves an empty file behind). Such entries are
/// stored under a sanitized name and recorded here, so the signed resource
/// manifest, exported archives and device uploads still use the original name.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathMap {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    original_to_disk: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    disk_to_original: BTreeMap<String, String>,
}

impl PathMap {
    pub fn is_empty(&self) -> bool {
        self.original_to_disk.is_empty()
    }

    pub fn len(&self) -> usize {
        self.original_to_disk.len()
    }

    pub fn entries(&self) -> impl Iterator<Item = (&str, &str)> {
        self.original_to_disk
            .iter()
            .map(|(original, disk)| (original.as_str(), disk.as_str()))
    }

    /// The path this entry was written to, or the original if it was not renamed.
    pub fn disk_for<'a>(&'a self, original: &'a str) -> &'a str {
        self.original_to_disk
            .get(original)
            .map(String::as_str)
            .unwrap_or(original)
    }

    /// The name this entry must be published under, or the on-disk name if it
    /// was never renamed.
    pub fn original_for<'a>(&'a self, disk: &'a str) -> &'a str {
        self.disk_to_original
            .get(disk)
            .map(String::as_str)
            .unwrap_or(disk)
    }

    /// The rename map of everything below `disk_dir`, keyed relative to it.
    ///
    /// Keys are on-disk paths, values are the original paths, both relative to
    /// `disk_dir` and `/`-separated.
    pub fn scoped(&self, disk_dir: &str) -> PathMap {
        let disk_dir = disk_dir.trim_end_matches('/');
        let original_dir = if disk_dir.is_empty() {
            ""
        } else {
            self.original_for(disk_dir)
        };

        let disk_prefix = if disk_dir.is_empty() {
            String::new()
        } else {
            format!("{disk_dir}/")
        };
        let original_prefix = if original_dir.is_empty() {
            String::new()
        } else {
            format!("{original_dir}/")
        };

        let mut map = PathMap::default();
        for (original, disk) in &self.original_to_disk {
            let Some(relative_disk) = disk.strip_prefix(&disk_prefix) else {
                continue;
            };
            let relative_original = original
                .strip_prefix(&original_prefix)
                .unwrap_or(relative_disk);
            map.original_to_disk
                .insert(relative_original.to_string(), relative_disk.to_string());
            map.disk_to_original
                .insert(relative_disk.to_string(), relative_original.to_string());
        }
        map
    }

    /// Build a map for the entry names of an archive.
    ///
    /// Names are `/`-separated and relative to the archive root; directories may
    /// end in `/`. Anything outside those rules is rejected instead of guessed
    /// at, because a wrong mapping corrupts the signature silently.
    pub fn from_archive_entries<I, S>(names: I) -> Result<PathMap, String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut children: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut dirs: BTreeSet<String> = BTreeSet::new();
        children.insert(String::new(), BTreeSet::new());

        for name in names {
            let name = name.as_ref();
            let has_dir_marker = name.ends_with('/');
            let trimmed = name.trim_end_matches('/');
            if trimmed.is_empty() || name.starts_with('/') || name.contains('\\') {
                return Err(format!("unsupported archive path `{name}`"));
            }

            let mut parent = String::new();
            let component_count = trimmed.split('/').count();
            for (index, component) in trimmed.split('/').enumerate() {
                if component.is_empty() || component == "." || component == ".." {
                    return Err(format!("unsupported archive path `{name}`"));
                }

                let path = if parent.is_empty() {
                    component.to_string()
                } else {
                    format!("{parent}/{component}")
                };
                children
                    .entry(parent.clone())
                    .or_default()
                    .insert(component.to_string());

                if index + 1 < component_count {
                    children.entry(path.clone()).or_default();
                    dirs.insert(path.clone());
                } else if has_dir_marker {
                    children.entry(path.clone()).or_default();
                    dirs.insert(path.clone());
                }
                parent = path;
            }
        }

        let mut map = PathMap::default();
        let mut disk_dirs: BTreeMap<String, String> = BTreeMap::new();
        disk_dirs.insert(String::new(), String::new());

        let mut parents: Vec<&String> = children.keys().collect();
        parents.sort_by_key(|parent| (parent.matches('/').count(), parent.as_str()));

        for parent in parents {
            let Some(children) = children.get(parent) else {
                continue;
            };
            let parent_disk = disk_dirs.get(parent).cloned().unwrap_or_default();

            let mut taken: BTreeSet<String> = BTreeSet::new();
            let mut assigned: BTreeMap<&String, String> = BTreeMap::new();

            // Names that are already representable keep their exact spelling, so
            // the common case never renames anything that does not need it.
            for child in children {
                if sanitized_component(child) == *child && !taken.contains(&child.to_lowercase()) {
                    taken.insert(child.to_lowercase());
                    assigned.insert(child, child.clone());
                }
            }
            for child in children {
                if assigned.contains_key(child) {
                    continue;
                }
                let base = sanitized_component(child);
                let mut candidate = base.clone();
                let mut suffix = 2;
                while taken.contains(&candidate.to_lowercase()) {
                    candidate = suffixed(&base, suffix);
                    suffix += 1;
                }
                taken.insert(candidate.to_lowercase());
                assigned.insert(child, candidate);
            }

            for (child, disk_name) in assigned {
                let original = if parent.is_empty() {
                    child.clone()
                } else {
                    format!("{parent}/{child}")
                };
                let disk = if parent_disk.is_empty() {
                    disk_name.clone()
                } else {
                    format!("{parent_disk}/{disk_name}")
                };

                if original != disk {
                    map.original_to_disk.insert(original.clone(), disk.clone());
                    map.disk_to_original.insert(disk.clone(), original.clone());
                }
                if dirs.contains(&original) {
                    disk_dirs.insert(original, disk);
                }
            }
        }

        Ok(map)
    }
}

fn suffixed(name: &str, suffix: usize) -> String {
    match name.rfind('.') {
        Some(dot) if dot > 0 => format!("{}~{}{}", &name[..dot], suffix, &name[dot..]),
        _ => format!("{name}~{suffix}"),
    }
}

fn sanitized_component(component: &str) -> String {
    let replaced: String = component
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '\\' | '|' | '?' | '*' => '_',
            c if (c as u32) < 0x20 => '_',
            c => c,
        })
        .collect();

    let trimmed = replaced.trim_end_matches(['.', ' ']);
    let stem = if trimmed.is_empty() { "_" } else { trimmed };
    if is_reserved(stem) {
        format!("_{stem}")
    } else {
        stem.to_string()
    }
}

fn is_reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).to_uppercase();
    RESERVED_NAMES.contains(&stem.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map_of(names: &[&str]) -> PathMap {
        PathMap::from_archive_entries(names).expect("valid archive names")
    }

    #[test]
    fn colon_in_deb_version_is_renamed_and_restorable() {
        let map = map_of(&[
            "Payload/unc0ver.app/",
            "Payload/unc0ver.app/apt/",
            "Payload/unc0ver.app/apt/apt7_1:0-2_iphoneos-arm.deb",
            "Payload/unc0ver.app/apt/apt7-key_1:0_iphoneos-arm.deb",
            "Payload/unc0ver.app/Info.plist",
        ]);

        let disk = "Payload/unc0ver.app/apt/apt7_1_0-2_iphoneos-arm.deb";
        assert_eq!(
            map.disk_for("Payload/unc0ver.app/apt/apt7_1:0-2_iphoneos-arm.deb"),
            disk
        );
        assert_eq!(
            map.original_for(disk),
            "Payload/unc0ver.app/apt/apt7_1:0-2_iphoneos-arm.deb"
        );
        // Untouched entries are not in the map.
        assert_eq!(
            map.disk_for("Payload/unc0ver.app/Info.plist"),
            "Payload/unc0ver.app/Info.plist"
        );
        assert_eq!(map.len(), 2);
    }

    #[test]
    fn reserved_names_trailing_dots_and_case_collisions_are_resolved() {
        let map = map_of(&[
            "Payload/App.app/CON.txt",
            "Payload/App.app/trailing.",
            "Payload/App.app/trailing ",
            "Payload/App.app/Readme",
            "Payload/App.app/README",
            "Payload/App.app/a|b.txt",
        ]);

        assert_eq!(
            map.disk_for("Payload/App.app/CON.txt"),
            "Payload/App.app/_CON.txt"
        );
        assert_eq!(
            map.disk_for("Payload/App.app/a|b.txt"),
            "Payload/App.app/a_b.txt"
        );
        // The first spelling keeps its name, the second one is disambiguated.
        let first = map.disk_for("Payload/App.app/Readme");
        let second = map.disk_for("Payload/App.app/README");
        assert_ne!(first.to_lowercase(), second.to_lowercase());

        // Both trailing names sanitize to the same base, so both need a suffix.
        let dotted = map.disk_for("Payload/App.app/trailing.");
        let spaced = map.disk_for("Payload/App.app/trailing ");
        assert_ne!(dotted.to_lowercase(), spaced.to_lowercase());
        assert!(!dotted.ends_with(['.', ' ']));
        assert!(!spaced.ends_with(['.', ' ']));
    }

    #[test]
    fn scoped_map_is_relative_to_the_bundle() {
        let map = map_of(&[
            "Payload/App.app/",
            "Payload/App.app/PlugIns/Ext.appex/Info.plist",
            "Payload/App.app/PlugIns/Ext.appex/lib:1.dylib",
            "Payload/App.app/lib:root.dylib",
        ]);

        let app = map.scoped("Payload/App.app");
        assert_eq!(app.disk_for("lib_root.dylib"), "lib_root.dylib");
        assert_eq!(app.original_for("lib_root.dylib"), "lib:root.dylib");

        let ext = map.scoped("Payload/App.app/PlugIns/Ext.appex");
        assert_eq!(ext.original_for("lib_1.dylib"), "lib:1.dylib");
        assert_eq!(ext.len(), 1);
    }

    #[test]
    fn traversal_and_ambiguous_names_are_rejected() {
        assert!(PathMap::from_archive_entries(["../escape"]).is_err());
        assert!(PathMap::from_archive_entries(["/absolute"]).is_err());
        assert!(PathMap::from_archive_entries(["a/./b"]).is_err());
        assert!(PathMap::from_archive_entries(["a//b"]).is_err());
        assert!(PathMap::from_archive_entries(["a\\b"]).is_err());
    }

    #[test]
    fn empty_archive_map_round_trips_through_json() {
        let map = map_of(&["Payload/App.app/Info.plist", "Payload/App.app/empty.bin"]);
        assert!(map.is_empty());
        let json = serde_json::to_string(&map).unwrap();
        assert_eq!(json, "{}");
        let back: PathMap = serde_json::from_str(&json).unwrap();
        assert_eq!(back, map);
    }
}
