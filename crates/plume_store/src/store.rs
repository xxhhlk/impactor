use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use plume_core::{AnisetteConfiguration, AnisetteServer, Error};

use crate::{GsaAccount, RefreshDevice};

#[derive(Debug, Serialize, Deserialize, Default, Clone)]
pub struct AccountStore {
    selected_account: Option<String>,      // Email
    accounts: HashMap<String, GsaAccount>, // Email -> GsaAccount
    #[serde(default)]
    refreshes: HashMap<String, RefreshDevice>, // UDID -> RefreshDevice (apps?)
    #[serde(default)]
    locale: Option<String>, // None = system locale
    #[serde(default)]
    anisette_server: AnisetteServer,
    #[serde(skip)]
    path: Option<PathBuf>,
}

impl AccountStore {
    pub async fn load(path: &Option<PathBuf>) -> Result<Self, Error> {
        if let Some(path) = path {
            let mut settings = if !path.exists() {
                Self::default()
            } else {
                let contents = tokio::fs::read_to_string(path).await?;
                serde_json::from_str(&contents)?
            };
            settings.path = Some(path.clone());
            Ok(settings)
        } else {
            Ok(Self::default())
        }
    }

    pub fn load_sync(path: &Option<PathBuf>) -> Result<Self, Error> {
        if let Some(path) = path {
            let mut settings = if !path.exists() {
                Self::default()
            } else {
                let contents = std::fs::read_to_string(path)?;
                serde_json::from_str(&contents)?
            };
            settings.path = Some(path.clone());
            Ok(settings)
        } else {
            Ok(Self::default())
        }
    }

    pub async fn save(&self) -> Result<(), Error> {
        if let Some(path) = &self.path {
            if let Some(parent) = path.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }

            tokio::fs::write(path, serde_json::to_string_pretty(self)?).await?;
        }
        Ok(())
    }

    pub fn save_sync(&self) -> Result<(), Error> {
        if let Some(path) = &self.path {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }

            std::fs::write(path, serde_json::to_string_pretty(self)?)?;
        }
        Ok(())
    }

    pub fn accounts(&self) -> &HashMap<String, GsaAccount> {
        &self.accounts
    }

    pub fn path(&self) -> Option<PathBuf> {
        self.path.clone()
    }

    pub fn get_account(&self, email: &str) -> Option<&GsaAccount> {
        self.accounts.get(email)
    }

    pub async fn accounts_add(&mut self, account: GsaAccount) -> Result<(), Error> {
        let email = account.email().clone();
        self.accounts.insert(email.clone(), account);
        self.selected_account = Some(email);
        self.save().await
    }

    pub fn accounts_add_sync(&mut self, account: GsaAccount) -> Result<(), Error> {
        let email = account.email().clone();
        self.accounts.insert(email.clone(), account);
        self.selected_account = Some(email);
        self.save_sync()
    }

    pub async fn accounts_remove(&mut self, email: &str) -> Result<(), Error> {
        self.accounts.remove(email);
        if self.selected_account.as_ref() == Some(&email.to_string()) {
            self.selected_account = None;
        }
        self.save().await
    }

    pub fn accounts_remove_sync(&mut self, email: &str) -> Result<(), Error> {
        self.accounts.remove(email);
        if self.selected_account.as_ref() == Some(&email.to_string()) {
            self.selected_account = None;
        }
        self.save_sync()
    }

    pub async fn account_select(&mut self, email: &str) -> Result<(), Error> {
        if self.accounts.contains_key(email) {
            self.selected_account = Some(email.to_string());
            self.save().await
        } else {
            Err(Error::Parse) // we need better errors
        }
    }

    pub fn account_select_sync(&mut self, email: &str) -> Result<(), Error> {
        if self.accounts.contains_key(email) {
            self.selected_account = Some(email.to_string());
            self.save_sync()
        } else {
            Err(Error::Parse) // we need better errors
        }
    }

    pub fn selected_account(&self) -> Option<&GsaAccount> {
        if let Some(email) = &self.selected_account {
            self.accounts.get(email)
        } else {
            None
        }
    }

    pub fn locale(&self) -> Option<&str> {
        self.locale.as_deref()
    }

    pub fn set_locale_sync(&mut self, locale: Option<String>) -> Result<(), Error> {
        self.locale = locale;
        self.save_sync()
    }

    pub fn anisette_server(&self) -> AnisetteServer {
        self.anisette_server
    }

    pub fn set_anisette_server_sync(&mut self, server: AnisetteServer) -> Result<(), Error> {
        self.anisette_server = server;
        self.save_sync()
    }

    pub fn anisette_config(&self, data_path: PathBuf) -> AnisetteConfiguration {
        AnisetteConfiguration::default()
            .set_configuration_path(data_path)
            .with_server(self.anisette_server)
    }

    pub fn load_anisette_config_sync(data_path: &Path) -> AnisetteConfiguration {
        Self::load_sync(&Some(data_path.join("accounts.json")))
            .unwrap_or_default()
            .anisette_config(data_path.to_path_buf())
    }

    pub fn anisette_state_path(&self, data_path: &Path) -> PathBuf {
        self.anisette_server.state_path(data_path)
    }

    pub async fn accounts_add_from_session(
        &mut self,
        email: String,
        account: plume_core::auth::Account,
    ) -> Result<(), Error> {
        let first_name = account.get_name().0;
        let s = plume_core::developer::DeveloperSession::using_account(account).await?;
        let teams_response = s.qh_list_teams().await?;
        let adsid = s.adsid().clone();
        let xcode_gs_token = s.xcode_gs_token().clone();

        let team_id = if teams_response.teams.is_empty() {
            "".to_string()
        } else {
            teams_response.teams[0].team_id.clone()
        };

        let account = GsaAccount::new(email, first_name, adsid, xcode_gs_token, team_id);

        self.accounts_add(account).await?;

        Ok(())
    }

    pub async fn update_account_team(&mut self, email: &str, team_id: String) -> Result<(), Error> {
        if let Some(account) = self.accounts.get_mut(email) {
            account.set_team_id(team_id);
            self.save().await
        } else {
            Err(Error::Parse)
        }
    }

    pub fn update_account_team_sync(&mut self, email: &str, team_id: String) -> Result<(), Error> {
        if let Some(account) = self.accounts.get_mut(email) {
            account.set_team_id(team_id);
            self.save_sync()
        } else {
            Err(Error::Parse)
        }
    }

    pub fn refreshes(&self) -> &HashMap<String, RefreshDevice> {
        &self.refreshes
    }

    pub fn get_refresh_device(&self, udid: &str) -> Option<&RefreshDevice> {
        self.refreshes.get(udid)
    }

    pub async fn add_or_update_refresh_device(
        &mut self,
        device: RefreshDevice,
    ) -> Result<(), Error> {
        self.refreshes.insert(device.udid.clone(), device);
        self.save().await
    }

    pub fn add_or_update_refresh_device_sync(
        &mut self,
        device: RefreshDevice,
    ) -> Result<(), Error> {
        self.refreshes.insert(device.udid.clone(), device);
        self.save_sync()
    }

    pub async fn remove_refresh_device(&mut self, udid: &str) -> Result<(), Error> {
        self.refreshes.remove(udid);
        self.save().await
    }

    pub fn remove_refresh_device_sync(&mut self, udid: &str) -> Result<(), Error> {
        self.refreshes.remove(udid);
        self.save_sync()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEMP_DIR: AtomicU64 = AtomicU64::new(0);

    fn temp_store_path(label: &str) -> PathBuf {
        let id = NEXT_TEMP_DIR.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("plume_store_{label}_{}_{}", std::process::id(), id));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create isolated temp directory");
        dir.join("accounts.json")
    }

    fn cleanup_temp_store(path: &Path) {
        if let Some(dir) = path.parent() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn legacy_store_defaults_to_auto_anisette_server() {
        let path = temp_store_path("legacy_default");
        std::fs::write(&path, r#"{"selected_account":null,"accounts":{}}"#).unwrap();

        let store = AccountStore::load_sync(&Some(path.clone())).unwrap();
        let data_path = path.parent().unwrap().to_path_buf();

        assert_eq!(store.anisette_server(), AnisetteServer::Auto);
        assert_eq!(
            store.anisette_config(data_path).server(),
            AnisetteServer::Auto
        );
        cleanup_temp_store(&path);
    }

    #[test]
    fn anisette_server_persists_across_reloads() {
        let path = temp_store_path("persist_server");
        let mut store = AccountStore::load_sync(&Some(path.clone())).unwrap();
        assert_eq!(store.anisette_server(), AnisetteServer::Auto);

        for server in [
            AnisetteServer::Stikstore,
            AnisetteServer::JkcoxsonMac,
            AnisetteServer::SideStore,
            AnisetteServer::Jkcoxson,
            AnisetteServer::Auto,
        ] {
            store.set_anisette_server_sync(server).unwrap();

            let reloaded = AccountStore::load_sync(&Some(path.clone())).unwrap();
            assert_eq!(reloaded.anisette_server(), server);
        }

        cleanup_temp_store(&path);
    }

    #[test]
    fn anisette_config_uses_store_server_and_data_path() {
        let path = temp_store_path("config_builder");
        let data_path = path.parent().unwrap().join("data");
        let mut store = AccountStore::load_sync(&Some(path.clone())).unwrap();
        store
            .set_anisette_server_sync(AnisetteServer::SideStore)
            .unwrap();

        let config = store.anisette_config(data_path.clone());

        assert_eq!(config.configuration_path(), &data_path);
        assert_eq!(config.server(), AnisetteServer::SideStore);
        cleanup_temp_store(&path);
    }

    #[test]
    fn load_anisette_config_sync_reads_persisted_server() {
        let path = temp_store_path("load_config");
        let data_path = path.parent().unwrap().to_path_buf();
        let mut store = AccountStore::load_sync(&Some(path.clone())).unwrap();
        store
            .set_anisette_server_sync(AnisetteServer::JkcoxsonMac)
            .unwrap();

        let config = AccountStore::load_anisette_config_sync(&data_path);

        assert_eq!(config.configuration_path(), &data_path);
        assert_eq!(config.server(), AnisetteServer::JkcoxsonMac);
        cleanup_temp_store(&path);
    }

    #[test]
    fn anisette_state_path_targets_selected_server_only() {
        let path = temp_store_path("state_path");
        let data_path = path.parent().unwrap().join("data");
        let mut store = AccountStore::load_sync(&Some(path.clone())).unwrap();
        store
            .set_anisette_server_sync(AnisetteServer::Stikstore)
            .unwrap();

        assert_eq!(
            store.anisette_state_path(&data_path),
            AnisetteServer::Stikstore.state_path(&data_path)
        );
        assert_ne!(
            store.anisette_state_path(&data_path),
            AnisetteServer::SideStore.state_path(&data_path)
        );
        cleanup_temp_store(&path);
    }
}
