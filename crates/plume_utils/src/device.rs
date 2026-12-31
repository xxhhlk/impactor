use std::fmt;
use std::path::{Component, Path, PathBuf};

use idevice::core_device_proxy::CoreDeviceProxy;
use idevice::installation_proxy::InstallationProxyClient;
use idevice::lockdown::LockdownClient;
use idevice::misagent::MisagentClient;
use idevice::provider::UsbmuxdProvider;
use idevice::remote_pairing::{RemotePairingClient, RpPairingFile};
use idevice::rsd::RsdHandshake;
use idevice::usbmuxd::{Connection, UsbmuxdAddr, UsbmuxdDevice};
use idevice::utils::installation;
use idevice::{IdeviceService, RemoteXpcClient};
use plume_core::{MobileProvision, PathMap};

use crate::Error;
use crate::options::SignerAppReal;
use idevice::afc::AfcClient;
use idevice::afc::opcode::AfcFopenMode;
use idevice::house_arrest::HouseArrestClient;
use idevice::provider::IdeviceProvider;
use idevice::usbmuxd::UsbmuxdConnection;
use plist::Value;

pub const CONNECTION_LABEL: &str = "plume_info";
pub const INSTALLATION_LABEL: &str = "plume_install";
pub const HOUSE_ARREST_LABEL: &str = "plume_house_arrest";

macro_rules! get_dict_string {
    ($dict:expr, $key:expr) => {
        $dict
            .as_dictionary()
            .and_then(|dict| dict.get($key))
            .and_then(|v| v.as_string())
            .map(|s| s.to_string())
            .unwrap_or_else(|| "".to_string())
    };
}

#[derive(Debug, Clone)]
pub struct Device {
    pub name: String,
    pub udid: String,
    pub device_id: u32,
    pub usbmuxd_device: Option<UsbmuxdDevice>,
    // On x86_64 macs, `is_mac` variable should never be true
    // since its only true if the device is added manually.
    pub is_mac: bool,
}

impl Device {
    pub async fn new(usbmuxd_device: UsbmuxdDevice) -> Self {
        let name = Self::get_name_from_usbmuxd_device(&usbmuxd_device)
            .await
            .unwrap_or_default();

        Device {
            name,
            udid: usbmuxd_device.udid.clone(),
            device_id: usbmuxd_device.device_id.clone(),
            usbmuxd_device: Some(usbmuxd_device),
            is_mac: false,
        }
    }

    async fn get_name_from_usbmuxd_device(device: &UsbmuxdDevice) -> Result<String, Error> {
        let mut lockdown =
            LockdownClient::connect(&device.to_provider(UsbmuxdAddr::default(), CONNECTION_LABEL))
                .await?;
        let values = lockdown.get_value(None, None).await?;
        Ok(get_dict_string!(values, "DeviceName"))
    }

    pub async fn installed_apps(&self) -> Result<Vec<SignerAppReal>, Error> {
        let device = match &self.usbmuxd_device {
            Some(dev) => dev,
            None => return Err(Error::Other("Device is not connected via USB".to_string())),
        };

        let provider = device.to_provider(
            UsbmuxdAddr::from_env_var().unwrap_or_default(),
            INSTALLATION_LABEL,
        );

        let mut ic = InstallationProxyClient::connect(&provider).await?;
        let apps = ic.get_apps(Some("User"), None).await?;

        let mut found_apps = Vec::new();

        for (bundle_id, info) in apps {
            let app_name = get_app_name_from_info(&info);
            let signer_app = SignerAppReal::from_bundle_identifier_and_name(
                Some(bundle_id.as_str()),
                app_name.as_deref(),
            );

            if signer_app.app.supports_pairing_file_alt()
                && !found_apps
                    .iter()
                    .any(|a: &SignerAppReal| a.bundle_id == signer_app.bundle_id)
            {
                found_apps.push(signer_app);
            }
        }

        Ok(found_apps)
    }

    pub async fn is_app_installed(&self, bundle_id: &str) -> Result<bool, Error> {
        let device = match &self.usbmuxd_device {
            Some(dev) => dev,
            None => return Err(Error::Other("Device is not connected via USB".to_string())),
        };

        let provider = device.to_provider(
            UsbmuxdAddr::from_env_var().unwrap_or_default(),
            INSTALLATION_LABEL,
        );

        let mut ic = InstallationProxyClient::connect(&provider).await?;
        let apps = ic.get_apps(Some("User"), None).await?;

        Ok(apps.contains_key(bundle_id))
    }

    pub async fn install_profile(&self, profile: &MobileProvision) -> Result<(), Error> {
        if self.usbmuxd_device.is_none() {
            return Err(Error::Other("Device is not connected via USB".to_string()));
        }

        let provider = self.usbmuxd_device.clone().unwrap().to_provider(
            UsbmuxdAddr::from_env_var().unwrap_or_default(),
            INSTALLATION_LABEL,
        );

        let mut mc = MisagentClient::connect(&provider).await?;
        mc.install(profile.data.clone()).await?;

        Ok(())
    }

    pub async fn pair(&self) -> Result<(), Error> {
        if self.usbmuxd_device.is_none() {
            return Err(Error::Other("Device is not connected via USB".to_string()));
        }

        let mut usbmuxd = UsbmuxdConnection::default().await?;

        let provider = self.usbmuxd_device.clone().unwrap().to_provider(
            UsbmuxdAddr::from_env_var().unwrap_or_default(),
            INSTALLATION_LABEL,
        );

        let mut lc = LockdownClient::connect(&provider).await?;
        let id = uuid::Uuid::new_v4().to_string().to_uppercase();
        let buid = usbmuxd.get_buid().await?;
        let mut pairing_file = lc.pair(id, buid, None).await?;
        pairing_file.udid = Some(self.udid.clone());
        let pairing_file = pairing_file.serialize()?;

        usbmuxd.save_pair_record(&self.udid, pairing_file).await?;

        Ok(())
    }

    pub async fn install_pairing_record(
        &self,
        identifier: &String,
        path: &str,
    ) -> Result<(), Error> {
        if self.usbmuxd_device.is_none() {
            return Err(Error::Other("Device is not connected via USB".to_string()));
        }

        let mut usbmuxd = UsbmuxdConnection::default().await?;
        let provider = self
            .usbmuxd_device
            .clone()
            .unwrap()
            .to_provider(UsbmuxdAddr::default(), HOUSE_ARREST_LABEL);
        let mut pairing_file = usbmuxd.get_pair_record(&self.udid).await?;

        // saving pairing record requires enabling wifi debugging
        // since operations are done over wifi
        let mut lc = LockdownClient::connect(&provider).await?;
        lc.start_session(&pairing_file).await.ok();
        lc.set_value(
            "EnableWifiDebugging",
            true.into(),
            Some("com.apple.mobile.wireless_lockdown"),
        )
        .await
        .ok();

        pairing_file.udid = Some(self.udid.clone());

        let hc = HouseArrestClient::connect(&provider).await?;
        let mut ac = hc.vend_documents(identifier.clone()).await?;
        if let Some(parent) = Path::new(path).parent() {
            let mut current = String::new();
            let has_root = parent.has_root();

            for component in parent.components() {
                if let Component::Normal(dir) = component {
                    if has_root && current.is_empty() {
                        current.push('/');
                    } else if !current.is_empty() && !current.ends_with('/') {
                        current.push('/');
                    }

                    current.push_str(&dir.to_string_lossy());
                    ac.mk_dir(&current).await?;
                }
            }
        }

        let mut f = ac.open(path, AfcFopenMode::Wr).await?;
        f.write_entire(&pairing_file.serialize().unwrap()).await?;

        Ok(())
    }

    pub async fn install_remote_pairing_record(
        &self,
        identifier: &String,
        path: &str,
        path_to_store: PathBuf,
    ) -> Result<(), Error> {
        if self.usbmuxd_device.is_none() {
            return Err(Error::Other("Device is not connected via USB".to_string()));
        }

        let provider = self
            .usbmuxd_device
            .clone()
            .unwrap()
            .to_provider(UsbmuxdAddr::default(), HOUSE_ARREST_LABEL);

        let pairing_file = self.get_rsd_pairing_file(&provider, path_to_store).await?;

        let hc = HouseArrestClient::connect(&provider).await?;
        let mut ac = hc.vend_documents(identifier.clone()).await?;
        if let Some(parent) = Path::new(path).parent() {
            let mut current = String::new();
            let has_root = parent.has_root();

            for component in parent.components() {
                if let Component::Normal(dir) = component {
                    if has_root && current.is_empty() {
                        current.push('/');
                    } else if !current.is_empty() && !current.ends_with('/') {
                        current.push('/');
                    }

                    current.push_str(&dir.to_string_lossy());
                    ac.mk_dir(&current).await?;
                }
            }
        }

        let mut f = ac.open(path, AfcFopenMode::Wr).await?;
        f.write_entire(&pairing_file.to_bytes()).await?;

        Ok(())
    }

    async fn get_rsd_pairing_file(
        &self,
        provider: &UsbmuxdProvider,
        path: PathBuf,
    ) -> Result<RpPairingFile, Error> {
        let pairing_file_path = path.join(format!("plume_{}.plist", self.udid));

        if pairing_file_path.exists() {
            return Ok(RpPairingFile::read_from_file(pairing_file_path).await?);
        } else {
            let cdp = CoreDeviceProxy::connect(provider).await?;
            let cdp_port = cdp.tunnel_info().server_rsd_port;
            let cdp_adapter = cdp.create_software_tunnel()?;
            let mut cdp_adapter = cdp_adapter.to_async_handle();

            let cdp_stream = cdp_adapter.connect(cdp_port).await?;
            let cdp_handshake = RsdHandshake::new(cdp_stream).await?;

            let tunnel_service = cdp_handshake
                .services
                .get("com.apple.internal.dt.coredevice.untrusted.tunnelservice")
                .ok_or_else(|| Error::Other("Tunnel service not found".to_string()))?;

            let tunnel_service_stream = cdp_adapter.connect(tunnel_service.port).await?;
            let mut remote_xpc = RemoteXpcClient::new(tunnel_service_stream).await?;
            remote_xpc.do_handshake().await?;
            let _ = remote_xpc.recv_root().await;

            let suffix: String = uuid::Uuid::new_v4()
                .simple()
                .to_string()
                .chars()
                .take(6)
                .collect();

            let hostname = format!("plume-{}", suffix);

            let mut pairing_file = RpPairingFile::generate(&hostname);
            let mut pairing_client =
                RemotePairingClient::new(remote_xpc, &hostname, &mut pairing_file);
            pairing_client
                .connect(async |_| "000000".to_string(), ())
                .await?;

            let tunnel_service_stream = cdp_adapter.connect(tunnel_service.port).await?;
            let mut remote_xpc = RemoteXpcClient::new(tunnel_service_stream).await?;
            remote_xpc.do_handshake().await?;
            let _ = remote_xpc.recv_root().await;
            let mut pairing_client =
                RemotePairingClient::new(remote_xpc, &hostname, &mut pairing_file);
            pairing_client
                .connect(async |_| "000000".to_string(), ())
                .await?;

            let pairing_file_bytes = pairing_file.to_bytes();

            tokio::fs::write(&pairing_file_path, &pairing_file_bytes).await?;

            Ok(pairing_file)
        }
    }

    pub async fn install_app<F, Fut>(
        &self,
        app_path: &PathBuf,
        progress_callback: F,
    ) -> Result<(), Error>
    where
        F: FnMut(i32) -> Fut + Send + Clone + 'static,
        Fut: std::future::Future<Output = ()> + Send,
    {
        self.install_app_with_path_map(app_path, &PathMap::default(), progress_callback)
            .await
    }

    /// Install an app bundle, uploading entries under their original logical
    /// names when the on-disk bundle was renamed according to `path_map`.
    pub async fn install_app_with_path_map<F, Fut>(
        &self,
        app_path: &Path,
        path_map: &PathMap,
        progress_callback: F,
    ) -> Result<(), Error>
    where
        F: FnMut(i32) -> Fut + Send + Clone + 'static,
        Fut: std::future::Future<Output = ()> + Send,
    {
        if self.usbmuxd_device.is_none() {
            return Err(Error::Other("Device is not connected via USB".to_string()));
        }

        let provider = self.usbmuxd_device.clone().unwrap().to_provider(
            UsbmuxdAddr::from_env_var().unwrap_or_default(),
            INSTALLATION_LABEL,
        );

        let callback = move |(progress, _): (u64, ())| {
            let mut cb = progress_callback.clone();
            async move {
                cb(progress as i32).await;
            }
        };

        let state = ();

        if path_map.is_empty() {
            installation::install_package_with_callback(
                &provider, app_path, None, callback, state,
            )
            .await?;
            return Ok(());
        }

        let remote_package_path = upload_mapped_app(&provider, app_path, path_map).await?;
        let mut inst = InstallationProxyClient::connect(&provider).await?;
        let mut options = plist::Dictionary::new();
        options.insert(
            "PackageType".to_string(),
            plist::Value::String("Developer".to_string()),
        );

        inst.upgrade_with_callback(
            remote_package_path,
            Some(plist::Value::Dictionary(options)),
            callback,
            state,
        )
        .await?;

        Ok(())
    }
}

pub const PUBLIC_STAGING_DIR: &str = "PublicStaging";

/// A single app bundle entry to upload to the device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadEntry {
    /// Path of the entry on the local disk.
    pub local_path: PathBuf,
    /// Logical path inside the `.app`, `/`-separated and using original names.
    pub relative_path: String,
    pub is_dir: bool,
}

/// Validate a logical path relative to the `.app` root before it is joined to a
/// remote staging directory. Colons are allowed (original bundle names may
/// contain them), but traversal and alternate separators are rejected.
pub fn validate_remote_relative_path(relative_path: &str) -> Result<(), Error> {
    if relative_path.is_empty()
        || relative_path.starts_with('/')
        || relative_path.contains('\\')
        || relative_path.contains('\0')
    {
        return Err(Error::Other(format!(
            "Unsafe upload path: {relative_path}"
        )));
    }

    for component in relative_path.split('/') {
        if component.is_empty() || component == "." || component == ".." {
            return Err(Error::Other(format!(
                "Unsafe upload path: {relative_path}"
            )));
        }
    }

    Ok(())
}

/// Build the AFC path for an entry inside a staging directory.
pub fn staging_remote_path(staging_dir: &str, relative_path: &str) -> Result<String, Error> {
    validate_remote_relative_path(relative_path)?;
    let staging_dir = staging_dir.trim_end_matches('/');
    if staging_dir.is_empty() {
        return Err(Error::Other("Empty staging directory".to_string()));
    }
    Ok(format!("{staging_dir}/{relative_path}"))
}

/// Walk an on-disk app bundle and resolve each entry to its original logical
/// `/`-separated path. Symlinks and other non-regular entries are rejected.
pub fn collect_upload_entries(
    app_dir: &Path,
    path_map: &PathMap,
) -> Result<Vec<UploadEntry>, Error> {
    let root_metadata = std::fs::symlink_metadata(app_dir)?;
    if root_metadata.file_type().is_symlink() {
        return Err(Error::Other(format!(
            "Refusing to upload symlinked app bundle: {}",
            app_dir.display()
        )));
    }
    if !root_metadata.file_type().is_dir() {
        return Err(Error::Other(format!(
            "App bundle is not a directory: {}",
            app_dir.display()
        )));
    }

    let mut entries = Vec::new();
    collect_upload_entries_inner(app_dir, "", path_map, &mut entries)?;
    Ok(entries)
}

fn collect_upload_entries_inner(
    current_dir: &Path,
    disk_relative: &str,
    path_map: &PathMap,
    entries: &mut Vec<UploadEntry>,
) -> Result<(), Error> {
    let mut children = std::fs::read_dir(current_dir)?
        .collect::<Result<Vec<_>, std::io::Error>>()?;
    children.sort_by_key(|entry| entry.file_name());

    for child in children {
        let name = child.file_name();
        let Some(name) = name.to_str() else {
            return Err(Error::Other(format!(
                "Non-UTF-8 entry in app bundle: {}",
                child.path().display()
            )));
        };
        let child_disk_relative = if disk_relative.is_empty() {
            name.to_string()
        } else {
            format!("{disk_relative}/{name}")
        };

        let local_path = child.path();
        let file_type = std::fs::symlink_metadata(&local_path)?.file_type();
        if file_type.is_symlink() {
            return Err(Error::Other(format!(
                "Refusing to upload symlink: {}",
                local_path.display()
            )));
        }
        let is_dir = if file_type.is_dir() {
            true
        } else if file_type.is_file() {
            false
        } else {
            return Err(Error::Other(format!(
                "Refusing to upload non-regular file: {}",
                local_path.display()
            )));
        };

        let original_relative = path_map.original_for(&child_disk_relative);
        validate_remote_relative_path(original_relative)?;
        entries.push(UploadEntry {
            local_path: local_path.clone(),
            relative_path: original_relative.to_string(),
            is_dir,
        });

        if is_dir {
            collect_upload_entries_inner(
                &local_path,
                &child_disk_relative,
                path_map,
                entries,
            )?;
        }
    }

    Ok(())
}

async fn ensure_public_staging(afc: &mut AfcClient) -> Result<(), Error> {
    match afc.get_file_info(PUBLIC_STAGING_DIR).await {
        Ok(_) => Ok(()),
        Err(_) => {
            afc.mk_dir(PUBLIC_STAGING_DIR).await?;
            Ok(())
        }
    }
}

async fn upload_mapped_app(
    provider: &dyn IdeviceProvider,
    app_path: &Path,
    path_map: &PathMap,
) -> Result<String, Error> {
    let entries = collect_upload_entries(app_path, path_map)?;

    let mut afc = AfcClient::connect(provider).await?;
    ensure_public_staging(&mut afc).await?;

    let staging_dir = format!(
        "{PUBLIC_STAGING_DIR}/{}.app",
        uuid::Uuid::new_v4().to_string().to_uppercase()
    );
    afc.mk_dir(staging_dir.as_str()).await?;

    for entry in entries {
        let remote_path = staging_remote_path(&staging_dir, &entry.relative_path)?;
        if entry.is_dir {
            afc.mk_dir(remote_path.as_str()).await?;
        } else {
            let data = tokio::fs::read(&entry.local_path).await?;
            let mut fd = afc.open(remote_path.as_str(), AfcFopenMode::WrOnly).await?;
            fd.write_entire(&data).await?;
            fd.close().await?;
        }
    }

    Ok(staging_dir)
}

fn get_app_name_from_info(info: &Value) -> Option<String> {
    let dict = info.as_dictionary()?;
    dict.get("CFBundleDisplayName")
        .and_then(|value| value.as_string())
        .or_else(|| dict.get("CFBundleName").and_then(|value| value.as_string()))
        .or_else(|| {
            dict.get("CFBundleExecutable")
                .and_then(|value| value.as_string())
        })
        .map(|value| value.to_string())
}

impl fmt::Display for Device {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "[{}] {}",
            match &self.usbmuxd_device {
                Some(device) => match &device.connection_type {
                    Connection::Usb => "USB",
                    Connection::Network(_) => "WiFi",
                    Connection::Unknown(_) => "Unknown",
                },
                None => "LOCAL",
            },
            self.name
        )
    }
}

pub async fn get_device_for_id(device_id: &str) -> Result<Device, Error> {
    let mut usbmuxd = UsbmuxdConnection::default().await?;
    let usbmuxd_device = usbmuxd
        .get_devices()
        .await?
        .into_iter()
        .find(|d| d.device_id.to_string() == device_id)
        .ok_or_else(|| Error::Other(format!("Device ID {device_id} not found")))?;

    Ok(Device::new(usbmuxd_device).await)
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub async fn install_app_mac(app_path: &PathBuf) -> Result<(), Error> {
    use crate::copy_dir_recursively;
    use std::env;
    use tokio::fs;
    use uuid::Uuid;

    let stage_dir = env::temp_dir().join(format!(
        "plume_mac_stage_{}",
        Uuid::new_v4().to_string().to_uppercase()
    ));
    let app_name = app_path
        .file_name()
        .ok_or(Error::Other("Invalid app path".to_string()))?;

    // iOS Apps on macOS need to be wrapped in a special structure, more specifically
    // ```
    // LiveContainer.app
    // ├── WrappedBundle -> Wrapper/LiveContainer.app
    // └── Wrapper
    //     └── LiveContainer.app
    // ```
    // Then install to /Applications/...

    let outer_app_dir = stage_dir.join(app_name);
    let wrapper_dir = outer_app_dir.join("Wrapper");

    fs::create_dir_all(&wrapper_dir).await?;

    copy_dir_recursively(app_path, &wrapper_dir.join(app_name)).await?;

    let wrapped_bundle_path = outer_app_dir.join("WrappedBundle");
    fs::symlink(
        PathBuf::from("Wrapper").join(app_name),
        &wrapped_bundle_path,
    )
    .await?;

    let applications_dir = PathBuf::from("/Applications/iOS");
    fs::create_dir_all(&applications_dir).await?;

    let applications_dir = applications_dir.join(app_name);

    fs::remove_dir_all(&applications_dir).await.ok();

    fs::rename(&outer_app_dir, &applications_dir)
        .await
        .map_err(|_| Error::BundleFailedToCopy(applications_dir.to_string_lossy().into_owned()))?;

    Ok(())
}

#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
pub async fn install_app_mac(_app_path: &PathBuf) -> Result<(), Error> {
    Ok(())
}

#[cfg(test)]
mod upload_tests {
    use super::*;
    use std::collections::BTreeMap;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "plume_device_upload_{}_{}",
                label,
                uuid::Uuid::new_v4().simple()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn join_relative(base: &Path, relative: &str) -> PathBuf {
        relative
            .split('/')
            .fold(base.to_path_buf(), |path, component| path.join(component))
    }

    #[test]
    fn upload_entries_keep_full_names_with_colons() {
        let temp = TempDir::new("colon");
        let app = temp.0.join("Test.app");
        std::fs::create_dir_all(&app).unwrap();

        let archive_entries = [
            "Info.plist",
            "Data/file:name.txt",
            "Frameworks/Lib:1.framework/Lib:1",
        ];
        let map = PathMap::from_archive_entries(archive_entries).unwrap();
        assert!(!map.is_empty());

        for original in archive_entries {
            let disk_relative = map.disk_for(original);
            let local = join_relative(&app, disk_relative);
            if let Some(parent) = local.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(&local, original.as_bytes()).unwrap();
        }

        let entries = collect_upload_entries(&app, &map).unwrap();
        let by_relative: BTreeMap<&str, &UploadEntry> = entries
            .iter()
            .map(|entry| (entry.relative_path.as_str(), entry))
            .collect();

        for original in archive_entries {
            let entry = by_relative
                .get(original)
                .unwrap_or_else(|| panic!("missing upload entry for `{original}`"));
            assert!(!entry.is_dir);
            assert_eq!(
                std::fs::read(&entry.local_path).unwrap(),
                original.as_bytes()
            );
        }

        // A colon in an original name must survive the staging path unchanged
        // instead of being truncated at `:`.
        let colon_entry = by_relative.get("Data/file:name.txt").unwrap();
        assert_eq!(colon_entry.relative_path, "Data/file:name.txt");
        let remote = staging_remote_path("PublicStaging/TEST.app", &colon_entry.relative_path)
            .unwrap();
        assert_eq!(
            remote,
            "PublicStaging/TEST.app/Data/file:name.txt"
        );
        assert!(remote.ends_with("file:name.txt"));
        assert!(!remote.ends_with("file"));

        let nested = by_relative
            .get("Frameworks/Lib:1.framework/Lib:1")
            .unwrap();
        assert_eq!(
            nested.relative_path,
            "Frameworks/Lib:1.framework/Lib:1"
        );
        let nested_remote =
            staging_remote_path("PublicStaging/TEST.app", &nested.relative_path).unwrap();
        assert_eq!(
            nested_remote,
            "PublicStaging/TEST.app/Frameworks/Lib:1.framework/Lib:1"
        );

        let dir_entry = by_relative
            .get("Frameworks/Lib:1.framework")
            .unwrap();
        assert!(dir_entry.is_dir);
    }

    #[test]
    fn upload_entries_reject_traversal_and_keep_colons() {
        for bad in [
            "",
            "/etc/passwd",
            "../escape",
            "Data/../../escape",
            "Data//file",
            "Data/./file",
            "Data\\file",
            "Data/file\0name",
        ] {
            assert!(
                validate_remote_relative_path(bad).is_err(),
                "expected `{bad}` to be rejected"
            );
            assert!(staging_remote_path("PublicStaging/TEST.app", bad).is_err());
        }

        for good in [
            "Info.plist",
            "Data/file:name.txt",
            "Frameworks/Lib:1.framework/Lib:1",
        ] {
            assert!(
                validate_remote_relative_path(good).is_ok(),
                "expected `{good}` to be accepted"
            );
        }
    }

    #[test]
    fn upload_entries_reject_symlinks() {
        let temp = TempDir::new("symlink");
        let app = temp.0.join("Test.app");
        std::fs::create_dir_all(&app).unwrap();
        let target = app.join("Info.plist");
        std::fs::write(&target, b"plist").unwrap();

        let link = app.join("linked.plist");
        if !try_symlink_file(&target, &link) {
            // Creating symlinks may require privileges on Windows.
            return;
        }

        let error = collect_upload_entries(&app, &PathMap::default()).unwrap_err();
        assert!(
            error.to_string().contains("symlink"),
            "unexpected error: {error}"
        );
    }

    #[cfg(unix)]
    fn try_symlink_file(target: &Path, link: &Path) -> bool {
        std::os::unix::fs::symlink(target, link).is_ok()
    }

    #[cfg(windows)]
    fn try_symlink_file(target: &Path, link: &Path) -> bool {
        std::os::windows::fs::symlink_file(target, link).is_ok()
    }
}
