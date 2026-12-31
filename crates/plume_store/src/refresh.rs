use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct RefreshDevice {
    pub udid: String,          // Device UDID
    pub name: String,          // Device name
    pub account: String,       // Email
    pub apps: Vec<RefreshApp>, // Device apps to refresh
    pub is_mac: bool,          // m1 sideloading
}

// custom entitlements not supported
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct RefreshApp {
    pub path: PathBuf,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub bundle_id: Option<String>,
    pub scheduled_refresh: DateTime<Utc>, // the scheduled refresh time will happen a day before expiration
    #[serde(default, skip_serializing_if = "plume_core::PathMap::is_empty")]
    pub path_map: plume_core::PathMap,
}

// to support autorefreshing of apps we need to store a modified copy of the app first
// MISAGENT:
//   for this, we can just reregister the bundle and collect the provisioning profiles,
//
// MANUAL (CERTIFICATE REVOKED):
//   we have a modified copy of the app already, we can just resign and register the bundle and attempt to install it

// TODO: replace substrate with ellekit
// TODO: maybe some 26.0 macho fixes.

#[cfg(test)]
mod tests {
    use super::*;
    use plume_core::PathMap;

    fn sample_app(path_map: PathMap) -> RefreshApp {
        RefreshApp {
            path: PathBuf::from("/tmp/app"),
            name: Some("App".to_string()),
            bundle_id: Some("com.example.app".to_string()),
            scheduled_refresh: "1970-01-01T00:00:00Z".parse::<DateTime<Utc>>().unwrap(),
            path_map,
        }
    }

    #[test]
    fn empty_path_map_is_not_serialized_and_defaults_on_load() {
        let app = sample_app(PathMap::default());
        let json = serde_json::to_string(&app).unwrap();
        assert!(!json.contains("path_map"), "unexpected path_map in {json}");

        let legacy = r#"{"path":"/tmp/app","scheduled_refresh":"1970-01-01T00:00:00Z"}"#;
        let decoded: RefreshApp = serde_json::from_str(legacy).unwrap();
        assert!(decoded.path_map.is_empty());
        assert_eq!(decoded.path, PathBuf::from("/tmp/app"));
    }

    #[test]
    fn non_empty_path_map_round_trips() {
        let map = PathMap::from_archive_entries(["Data/file:name.txt"]).unwrap();
        assert!(!map.is_empty());
        let app = sample_app(map.clone());
        let json = serde_json::to_string(&app).unwrap();
        assert!(json.contains("path_map"), "missing path_map in {json}");

        let decoded: RefreshApp = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.path_map, map);
        assert_eq!(
            decoded.path_map.original_for("Data/file_name.txt"),
            "Data/file:name.txt"
        );
    }
}
