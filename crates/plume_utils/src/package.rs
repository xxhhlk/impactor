use super::{Bundle, PlistInfoTrait};
use crate::{Error, SignerApp, SignerOptions, cgbi};
use plist::Dictionary;
use plume_core::PathMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::{env, fs, io::Read};
use uuid::Uuid;
use zip::ZipArchive;
use zip::write::FileOptions;

#[derive(Debug, Clone)]
pub struct Package {
    package_file: PathBuf,
    stage_dir: PathBuf,
    stage_payload_dir: PathBuf,
    info_plist_dictionary: Dictionary,
    archive_entries: Vec<String>,
    pub app_icon_data: Option<Vec<u8>>,
    path_map: OnceLock<Arc<PathMap>>,
}

impl Package {
    pub fn new(package_file: PathBuf) -> Result<Self, Error> {
        let stage_dir = env::temp_dir().join(format!(
            "plume_stage_{:08}",
            Uuid::new_v4().to_string().to_uppercase()
        ));
        let out_package_file = stage_dir.join("stage.ipa");

        fs::create_dir_all(&stage_dir).ok();
        fs::copy(&package_file, &out_package_file)?;

        let file = fs::File::open(&out_package_file)?;
        let mut archive = ZipArchive::new(file)?;
        let archive_entries = (0..archive.len())
            .filter_map(|i| archive.by_index(i).ok().map(|f| f.name().to_string()))
            .collect::<Vec<_>>();

        let info_plist_dictionary =
            Self::get_info_plist_from_archive(&out_package_file, &archive_entries)?;

        let app_icon_data = Self::extract_icon_from_archive(
            &out_package_file,
            &archive_entries,
            &info_plist_dictionary,
        );

        Ok(Self {
            package_file: out_package_file,
            stage_dir: stage_dir.clone(),
            stage_payload_dir: stage_dir.join("Payload"),
            info_plist_dictionary,
            archive_entries,
            app_icon_data,
            path_map: OnceLock::new(),
        })
    }

    pub fn package_file(&self) -> &PathBuf {
        &self.package_file
    }

    fn get_info_plist_from_archive(
        archive_path: &PathBuf,
        archive_entries: &[String],
    ) -> Result<Dictionary, Error> {
        let file = fs::File::open(archive_path)?;
        let mut archive = ZipArchive::new(file)?;

        let info_plist_path = archive_entries
            .iter()
            .find(|entry| {
                entry.starts_with("Payload/")
                    && entry.ends_with("/Info.plist")
                    && entry.matches('/').count() == 2
            })
            .ok_or(Error::PackageInfoPlistMissing)?;

        let mut plist_file = archive.by_name(info_plist_path)?;
        let mut plist_data = Vec::new();
        plist_file.read_to_end(&mut plist_data)?;

        Ok(plist::from_bytes(&plist_data)?)
    }

    fn extract_icon_from_archive(
        archive_path: &PathBuf,
        archive_entries: &[String],
        plist: &Dictionary,
    ) -> Option<Vec<u8>> {
        // Collects all candidate icon base names from the plist, in order of preference.
        // CFBundleIcons (iPhone) takes priority, fall back to CFBundleIcons~ipad, then
        // top-level CFBundleIconFiles.
        let mut icon_names: Vec<String> = Vec::new();

        let primary_from = |d: &Dictionary| -> Vec<String> {
            d.get("CFBundlePrimaryIcon")
                .and_then(|v| v.as_dictionary())
                .and_then(|d| d.get("CFBundleIconFiles"))
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_string())
                        .map(|s| s.to_string())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        };

        if let Some(d) = plist.get("CFBundleIcons").and_then(|v| v.as_dictionary()) {
            icon_names.extend(primary_from(d));
        }
        if let Some(d) = plist
            .get("CFBundleIcons~ipad")
            .and_then(|v| v.as_dictionary())
        {
            for n in primary_from(d) {
                if !icon_names.contains(&n) {
                    icon_names.push(n);
                }
            }
        }
        if let Some(arr) = plist.get("CFBundleIconFiles").and_then(|v| v.as_array()) {
            for n in arr
                .iter()
                .filter_map(|v| v.as_string())
                .map(|s| s.to_string())
            {
                if !icon_names.contains(&n) {
                    icon_names.push(n);
                }
            }
        }

        if icon_names.is_empty() {
            return None;
        }

        let app_prefix = archive_entries
            .iter()
            .find(|e| {
                e.starts_with("Payload/")
                    && e.ends_with("/Info.plist")
                    && e.matches('/').count() == 2
            })?
            .trim_end_matches("/Info.plist");

        let file = fs::File::open(archive_path).ok()?;
        let mut archive = ZipArchive::new(file).ok()?;

        let suffixes = ["@3x.png", "@2x.png", "@1x.png", ".png"];

        for name in &icon_names {
            for suffix in &suffixes {
                let candidate = format!("{app_prefix}/{name}{suffix}");
                if let Ok(mut entry) = archive.by_name(&candidate) {
                    let mut data = Vec::new();
                    if entry.read_to_end(&mut data).is_ok() && !data.is_empty() {
                        return Some(cgbi::normalize(data));
                    }
                }
            }
        }

        None
    }

    pub fn get_package_bundle(&self) -> Result<Bundle, Error> {
        let file = fs::File::open(&self.package_file)?;
        let mut archive = ZipArchive::new(file)?;

        // A previous attempt may have stopped halfway; never extract over it.
        if self.stage_payload_dir.exists() {
            fs::remove_dir_all(&self.stage_payload_dir)?;
        }

        let extracted = extract_archive(&mut archive, &self.stage_dir)?;
        let path_map = self.path_map.get_or_init(|| Arc::new(extracted)).clone();

        let app_dir = fs::read_dir(&self.stage_payload_dir)?
            .filter_map(Result::ok)
            .map(|e| e.path())
            .find(|p| p.is_dir() && p.extension().and_then(|e| e.to_str()) == Some("app"))
            .ok_or_else(|| Error::PackageInfoPlistMissing)?;

        let app_rel = app_dir
            .strip_prefix(&self.stage_dir)
            .map_err(|_| Error::PackageInfoPlistMissing)?
            .to_string_lossy()
            .replace('\\', "/");
        let app_map = path_map.scoped(&app_rel);

        Ok(Bundle::new(app_dir)?.with_path_map(app_map))
    }

    /// Map between the entry names stored in the package and the names they
    /// were written to on disk, relative to the stage directory.
    pub fn path_map(&self) -> PathMap {
        self.path_map
            .get()
            .map(|map| (**map).clone())
            .unwrap_or_default()
    }

    pub fn get_archive_based_on_path(&self, path: &PathBuf) -> Result<PathBuf, Error> {
        if path.is_dir() {
            self.clone().archive_package_bundle()
        } else {
            Ok(self.package_file.clone())
        }
    }

    fn archive_package_bundle(self) -> Result<PathBuf, Error> {
        let zip_file_path = self.stage_dir.join("resigned.ipa");
        let file = fs::File::create(&zip_file_path)?;
        let mut zip = zip::ZipWriter::new(file);
        let options = FileOptions::default().compression_method(zip::CompressionMethod::Deflated);

        let payload_dir = self.stage_payload_dir;
        let path_map = self.path_map.into_inner().unwrap_or_default();

        fn add_dir_to_zip(
            zip: &mut zip::ZipWriter<fs::File>,
            path: &PathBuf,
            prefix: &PathBuf,
            options: &FileOptions<'_, zip::write::ExtendedFileOptions>,
            path_map: &PathMap,
        ) -> Result<(), Error> {
            for entry in fs::read_dir(path)? {
                let entry = entry?;
                let entry_path = entry.path();
                let disk_name = entry_path
                    .strip_prefix(prefix)
                    .map_err(|_| Error::PackageInfoPlistMissing)?
                    .to_string_lossy()
                    .replace('\\', "/");
                let name = path_map.original_for(&disk_name).to_string();

                if entry_path.is_file() {
                    zip.start_file(&name, options.clone())?;
                    let mut f = fs::File::open(&entry_path)?;
                    std::io::copy(&mut f, zip)?;
                } else if entry_path.is_dir() {
                    zip.add_directory(&name, options.clone())?;
                    add_dir_to_zip(zip, &entry_path, prefix, options, path_map)?;
                }
            }
            Ok(())
        }

        add_dir_to_zip(&mut zip, &payload_dir, &self.stage_dir, &options, &path_map)?;
        zip.finish()?;

        Ok(zip_file_path)
    }

    pub fn remove_package_stage(self) {
        fs::remove_dir_all(&self.stage_dir).ok();
    }
}

// TODO: make bundle and package share a common trait for plist info access
macro_rules! get_plist_dict_value {
    ($self:ident, $key:expr) => {{
        $self
            .info_plist_dictionary
            .get($key)
            .and_then(|v| v.as_string())
            .map(|s| s.to_string())
    }};
}

impl PlistInfoTrait for Package {
    fn get_name(&self) -> Option<String> {
        get_plist_dict_value!(self, "CFBundleDisplayName")
            .or_else(|| get_plist_dict_value!(self, "CFBundleName"))
            .or_else(|| self.get_executable())
    }

    fn get_executable(&self) -> Option<String> {
        get_plist_dict_value!(self, "CFBundleExecutable")
    }

    fn get_bundle_identifier(&self) -> Option<String> {
        get_plist_dict_value!(self, "CFBundleIdentifier")
    }

    fn get_bundle_name(&self) -> Option<String> {
        get_plist_dict_value!(self, "CFBundleName")
    }

    fn get_version(&self) -> Option<String> {
        get_plist_dict_value!(self, "CFBundleShortVersionString")
    }

    fn get_build_version(&self) -> Option<String> {
        get_plist_dict_value!(self, "CFBundleVersion")
    }
}

impl Package {
    pub fn load_into_signer_options<'settings, 'slf: 'settings>(
        &'slf self,
        settings: &'settings mut SignerOptions,
    ) {
        let app = if self
            .archive_entries
            .iter()
            .any(|entry| entry.contains("SideStoreApp.framework"))
        {
            SignerApp::LiveContainerAndSideStore
        } else {
            SignerApp::from_bundle_identifier(self.get_bundle_identifier().as_deref())
        };

        let new_settings = SignerOptions::new_for_app(app);
        *settings = new_settings;
    }
}

/// Extract the archive, renaming entries the local filesystem cannot hold under
/// their original name. Packages that need no renaming take the untouched fast
/// path.
fn extract_archive(archive: &mut ZipArchive<fs::File>, stage_dir: &Path) -> Result<PathMap, Error> {
    if !cfg!(windows) {
        // Other platforms can hold these names as they are.
        archive.extract(stage_dir)?;
        return Ok(PathMap::default());
    }

    let names: Vec<String> = (0..archive.len())
        .map(|index| {
            archive
                .by_index(index)
                .map(|entry| entry.name().to_string())
        })
        .collect::<Result<_, _>>()?;

    let path_map = PathMap::from_archive_entries(&names).map_err(Error::Other)?;

    if path_map.is_empty() {
        archive.extract(stage_dir)?;
        return Ok(path_map);
    }

    for index in 0..archive.len() {
        let entry = archive.by_index(index)?;
        if entry.is_symlink() {
            return Err(Error::Other(format!(
                "package entry `{}` is a symlink, which cannot be preserved next to entries that must be renamed for this filesystem",
                entry.name()
            )));
        }
    }

    fs::create_dir_all(stage_dir)?;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        if entry.enclosed_name().is_none() {
            return Err(Error::Other(format!(
                "unsupported archive path `{}`",
                entry.name()
            )));
        }

        let original_rel = entry.name().trim_end_matches('/').to_string();
        let disk_rel = path_map.disk_for(&original_rel).to_string();
        let out_path = disk_rel
            .split('/')
            .fold(stage_dir.to_path_buf(), |path, part| path.join(part));

        if entry.is_dir() {
            fs::create_dir_all(&out_path)?;
            continue;
        }
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)?;
        }

        let mut out = fs::File::create(&out_path)?;
        let copied = std::io::copy(&mut entry, &mut out)?;
        drop(out);

        let expected = entry.size();
        let on_disk = fs::metadata(&out_path)?.len();
        if copied != expected || on_disk != expected {
            return Err(Error::Other(format!(
                "extracted `{}` with {copied} bytes on disk as {on_disk}, expected {expected}",
                entry.name()
            )));
        }
    }

    Ok(path_map)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const INFO_PLIST: &[u8] = b"<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">
<plist version=\"1.0\"><dict>
<key>CFBundleIdentifier</key><string>com.example.test</string>
<key>CFBundleExecutable</key><string>Test</string>
<key>CFBundleVersion</key><string>1</string>
</dict></plist>";

    fn write_test_ipa(path: &Path) {
        let file = fs::File::create(path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        zip.start_file("Payload/Test.app/Info.plist", options)
            .unwrap();
        zip.write_all(INFO_PLIST).unwrap();
        zip.add_directory("Payload/Test.app/apt/", options).unwrap();
        zip.start_file("Payload/Test.app/apt/lib_1:0_arm.deb", options)
            .unwrap();
        zip.write_all(b"debdata").unwrap();
        zip.start_file("Payload/Test.app/empty.bin", options)
            .unwrap();
        zip.finish().unwrap();
    }

    #[test]
    fn colon_entry_keeps_its_content_and_name() {
        let dir = env::temp_dir().join(format!("plume_test_{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let ipa = dir.join("in.ipa");
        write_test_ipa(&ipa);

        let package = Package::new(ipa).unwrap();
        let bundle = package.get_package_bundle().unwrap();

        let disk_name = if cfg!(windows) {
            "apt/lib_1_0_arm.deb"
        } else {
            "apt/lib_1:0_arm.deb"
        };
        assert_eq!(
            fs::read(bundle.bundle_dir().join(disk_name)).unwrap(),
            b"debdata"
        );
        assert_eq!(
            fs::metadata(bundle.bundle_dir().join("empty.bin"))
                .unwrap()
                .len(),
            0
        );
        assert_eq!(
            bundle.path_map().original_for(disk_name),
            "apt/lib_1:0_arm.deb"
        );

        // Retrying the extraction must produce the same tree.
        let bundle = package.get_package_bundle().unwrap();
        assert_eq!(
            fs::read(bundle.bundle_dir().join(disk_name)).unwrap(),
            b"debdata"
        );

        let exported = package
            .get_archive_based_on_path(bundle.bundle_dir())
            .unwrap();
        let mut archive = ZipArchive::new(fs::File::open(&exported).unwrap()).unwrap();
        let data = {
            let mut entry = archive
                .by_name("Payload/Test.app/apt/lib_1:0_arm.deb")
                .unwrap();
            let mut data = Vec::new();
            entry.read_to_end(&mut data).unwrap();
            data
        };
        assert_eq!(data, b"debdata");
        assert!(archive.by_name("Payload/Test.app/empty.bin").is_ok());

        package.remove_package_stage();
        let _ = fs::remove_dir_all(&dir);
    }
}
