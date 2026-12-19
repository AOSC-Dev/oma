use std::sync::{Arc, OnceLock};
use std::{
    borrow::Cow,
    path::{Path, PathBuf},
};

use apt_auth_config::AuthConfig;
use clap::ColorChoice;
use oma_apt_pkg::AptConfig;
use oma_logger::debug;
use oma_pm::oma_apt;
use oma_utils::{is_ci, is_termux};
use once_cell::sync::OnceCell;
use reqwest::Client;
use reqwest_middleware::{ClientBuilder, ClientWithMiddleware};

#[cfg(feature = "dbus")]
use crate::config_file::{BatteryTristate, TakeWakeLockTristate};
use crate::{
    GlobalOptions,
    args::{OhManagerAilurus, SubCmd},
    config_file::{ConfigFile, GeneralConfig, NetworkConfig, SearchEngine},
    subcommand::utils::is_terminal,
};

#[derive(Debug)]
pub struct OmaConfig {
    pub dry_run: bool,
    pub debug: bool,
    pub color: ColorChoice,
    pub follow_terminal_color: bool,
    cli_no_progress: bool,
    cli_no_check_dbus: bool,
    #[cfg(feature = "dbus")]
    pub check_battery: BatteryTristate,
    #[cfg(feature = "dbus")]
    pub take_wake_lock: TakeWakeLockTristate,
    pub sysroot: PathBuf,
    pub apt_options: Vec<String>,
    pub no_bell: bool,
    pub download_threads: usize,
    #[cfg(feature = "aosc-common")]
    pub no_refresh_topics: bool,
    pub protect_essentials: bool,
    pub search_contents_println: bool,
    pub search_engine: SearchEngine,
    no_progress: OnceCell<bool>,
    pub save_log_count: usize,
    pub user_agent: Cow<'static, str>,
    pub yn_mode: bool,
    subcmd: Option<SubCmd>,
    http_client: OnceCell<ClientWithMiddleware>,
    #[cfg(feature = "aosc-common")]
    http_client_blocking: OnceCell<reqwest::blocking::Client>,
    pub amo: bool,
    apt_config: OnceLock<Arc<AptConfig>>,
}

impl Default for OmaConfig {
    fn default() -> Self {
        Self {
            dry_run: false,
            debug: false,
            color: ColorChoice::Auto,
            follow_terminal_color: GeneralConfig::default_follow_terminal_color(),
            cli_no_progress: false,
            cli_no_check_dbus: GeneralConfig::default_no_check_dbus(),
            #[cfg(feature = "dbus")]
            check_battery: GeneralConfig::default_check_battery(),
            #[cfg(feature = "dbus")]
            take_wake_lock: GeneralConfig::default_take_wake_lock(),
            sysroot: PathBuf::from("/"),
            apt_options: Vec::new(),
            no_bell: !GeneralConfig::default_bell(),
            download_threads: NetworkConfig::default_network_thread(),
            #[cfg(feature = "aosc-common")]
            no_refresh_topics: GeneralConfig::default_no_refresh_topics(),
            protect_essentials: GeneralConfig::default_protect_essentials(),
            search_contents_println: GeneralConfig::default_search_contents_println(),
            search_engine: GeneralConfig::default_search_engine(),
            no_progress: OnceCell::new(),
            save_log_count: GeneralConfig::default_save_log_count(),
            user_agent: NetworkConfig::default_user_agent(),
            yn_mode: GeneralConfig::default_yn_mode(),
            subcmd: None,
            http_client: OnceCell::new(),
            #[cfg(feature = "aosc-common")]
            http_client_blocking: OnceCell::new(),
            amo: GeneralConfig::default_amo(),
            apt_config: OnceLock::new(),
        }
    }
}

impl OmaConfig {
    pub fn from_config_file(config: ConfigFile) -> Self {
        let mut oma_config = Self::default();

        let ConfigFile { general, network } = config;

        if let Some(general) = general {
            let GeneralConfig {
                no_check_dbus,
                #[cfg(feature = "aosc-common")]
                no_refresh_topics,
                follow_terminal_color,
                protect_essentials,
                search_contents_println,
                search_engine,
                yn_mode,
                amo,
                ..
            } = general;

            oma_config.cli_no_check_dbus = no_check_dbus;

            #[cfg(feature = "aosc-common")]
            {
                oma_config.no_refresh_topics = no_refresh_topics;
            }

            oma_config.follow_terminal_color = follow_terminal_color;
            oma_config.protect_essentials = protect_essentials;
            oma_config.search_contents_println = search_contents_println;
            oma_config.search_engine = search_engine;
            oma_config.yn_mode = yn_mode;
            oma_config.amo = amo;
        }

        if let Some(network) = network {
            oma_config.download_threads = network.network_threads;
            oma_config.user_agent = network.user_agent;
        }

        oma_config
    }

    pub fn update_from_global_cli_opts(&mut self, oma: OhManagerAilurus) {
        let OhManagerAilurus { global, subcmd } = oma;

        let GlobalOptions {
            dry_run,
            debug,
            color,
            follow_terminal_color,
            no_progress,
            #[cfg(feature = "dbus")]
            no_check_dbus,
            #[cfg(feature = "dbus")]
            no_check_battery,
            #[cfg(feature = "dbus")]
            no_take_wake_lock,
            sysroot,
            apt_options,
            no_bell,
            download_threads,
            user_agent,
            #[cfg(feature = "dbus")]
            no_amo,
            ..
        } = global;

        self.dry_run |= dry_run;
        self.debug |= debug;
        self.color = color;
        self.sysroot = sysroot;
        self.apt_options = apt_options;

        self.no_bell |= no_bell;
        self.follow_terminal_color |= follow_terminal_color;
        #[cfg(feature = "dbus")]
        {
            self.cli_no_check_dbus |= no_check_dbus;
            self.amo &= !no_amo;
        }

        if let Some(download_threads) = download_threads {
            self.download_threads = download_threads;
        }

        self.cli_no_progress = no_progress;

        #[cfg(feature = "dbus")]
        if no_check_battery {
            self.check_battery = BatteryTristate::Ignore
        }

        #[cfg(feature = "dbus")]
        if no_take_wake_lock {
            self.take_wake_lock = TakeWakeLockTristate::Warn
        }

        if let Some(user_agent) = user_agent {
            self.user_agent = user_agent.into();
        }

        self.subcmd = subcmd;
    }

    #[inline]
    pub fn no_progress(&self) -> bool {
        *self.no_progress.get_or_init(|| {
            self.cli_no_progress
                || !is_terminal()
                || self.debug
                || self.dry_run
                || std::env::var("OMA_LOG").is_ok()
                || self.color == ColorChoice::Never
                || is_ci()
        })
    }

    /// Whether to skip the DBus check. It is always skipped in CI
    /// environments, where a session/system bus is usually unavailable, and
    /// in builds without the `dbus` feature.
    #[inline]
    pub fn no_check_dbus(&self) -> bool {
        self.cli_no_check_dbus || is_ci() || !cfg!(feature = "dbus")
    }

    #[inline]
    pub fn take_subcmd(&mut self) -> Option<SubCmd> {
        self.subcmd.take()
    }

    pub fn init_apt_config(&self) {
        // Legacy C FFI config (keep for backward compat)
        oma_apt::config::init_config_system();

        if !is_termux() {
            let sysroot = self.sysroot.to_string_lossy().to_string();
            oma_apt::raw::config::set("Dir".to_string(), sysroot.clone());
            oma_apt::raw::config::set("RootDir".to_string(), sysroot);
        }

        for kv in &self.apt_options {
            let (k, v) = kv.split_once('=').unwrap_or((kv.as_str(), ""));
            debug!("Set apt option: {k}={v}");
            oma_apt::raw::config::set(k.to_string(), v.to_string());
        }

        // Pure-Rust AptConfig (new code path)
        let mut cfg = AptConfig::new();
        cfg.init_defaults()
            .expect("failed to initialize APT configuration");
        cfg.load_system().expect("failed to load APT config files");

        // Unlike libapt-pkg, the pure-Rust AptConfig does not inherit the
        // compile-time APT root. Anchor it at the sysroot explicitly: on
        // Termux the sysroot defaults to $PREFIX, while without this the
        // config resolves paths against `/` and looks for the dpkg status
        // file at /var/lib/dpkg/status instead of $PREFIX/var/lib/dpkg/status.
        cfg.set("Dir", &self.sysroot.to_string_lossy());

        if is_termux() {
            // The pure-Rust AptConfig starts from generic FHS defaults.
            // Termux's apt layout differs for the cache and tool paths;
            // initialize them once here so every reader still consumes apt
            // config. Dir::Etc and Dir::State stay relative to `Dir` (the
            // sysroot), so they follow --sysroot.
            apply_termux_apt_paths(&mut cfg, &oma_utils::prefix::prefix());
        }

        for kv in &self.apt_options {
            let (k, v) = kv.split_once('=').unwrap_or((kv.as_str(), ""));
            cfg.set(k, v);
        }

        // Binary cache locations: root uses the system defaults under
        // `/var/cache/apt/`; unprivileged users get `~/.cache/oma/`.
        if !crate::root::is_root() {
            let cache_dir = dirs::cache_dir().unwrap_or_else(|| PathBuf::from("/tmp"));
            cfg.set(
                "Dir::Cache::oma-aptdb",
                &cache_dir
                    .join("oma")
                    .join("oma-aptdb.bincode")
                    .to_string_lossy(),
            );
            cfg.set(
                "Dir::Cache::oma-aptstate",
                &cache_dir
                    .join("oma")
                    .join("oma-aptstate.bincode")
                    .to_string_lossy(),
            );
            cfg.set(
                "Dir::Cache::oma-search",
                &cache_dir
                    .join("oma")
                    .join("oma-search.bincode")
                    .to_string_lossy(),
            );
        }

        self.apt_config.set(Arc::new(cfg)).ok();
    }

    pub fn apt_config(&self) -> &AptConfig {
        self.apt_config
            .get()
            .expect("AptConfig not initialized — call init_apt_config first")
    }

    /// The initialized [`AptConfig`] as a shared [`Arc`], so callers can hand
    /// it to long-lived workers (e.g. `OmaRefresh`) without deep-cloning it.
    pub fn apt_config_arc(&self) -> &Arc<AptConfig> {
        self.apt_config
            .get()
            .expect("AptConfig not initialized — call init_apt_config first")
    }

    pub fn http_client(&self) -> Result<&ClientWithMiddleware, reqwest::Error> {
        self.http_client.get_or_try_init(|| {
            let auth = AuthConfig::system(&self.sysroot).ok();

            Client::builder()
                .user_agent(self.user_agent.as_ref())
                .build()
                .map(|client| {
                    if let Some(auth) = auth {
                        ClientBuilder::new(client)
                            .with_init(apt_auth_config::reqwuest::AuthMiddleware::new(auth))
                            .build()
                    } else {
                        client.into()
                    }
                })
        })
    }

    #[cfg(feature = "aosc-common")]
    pub fn http_client_blocking(&self) -> Result<&reqwest::blocking::Client, reqwest::Error> {
        self.http_client_blocking.get_or_try_init(|| {
            reqwest::blocking::Client::builder()
                .user_agent(self.user_agent.as_ref())
                .build()
        })
    }

    #[cfg(feature = "aosc-common")]
    pub fn update_from_cli_no_refresh_topics(&mut self, cli_no_refresh_topics: bool) {
        self.no_refresh_topics |= cli_no_refresh_topics;
    }
}

fn apply_termux_apt_paths(cfg: &mut AptConfig, prefix: &Path) {
    // Resolve the values apt already initialized below the Termux prefix;
    // don't spell apt's suffixes here. `Dir::Cache::archives` is relative to
    // `Dir::Cache`, and `Dir::Etc`/`Dir::State` stay relative to `Dir`.
    let cache = cfg.get("Dir::Cache", "");
    cfg.set(
        "Dir::Cache",
        oma_utils::prefix::host_path_from(prefix, &cache)
            .to_string_lossy()
            .as_ref(),
    );

    for key in ["Dir::Bin::methods", "Dir::Bin::dpkg"] {
        let value = cfg.get(key, "");
        cfg.set(
            key,
            oma_utils::prefix::host_path_from(prefix, &value)
                .to_string_lossy()
                .as_ref(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::apply_termux_apt_paths;
    use oma_apt_pkg::AptConfig;
    use std::path::Path;

    #[test]
    fn termux_apt_paths_are_initialized_from_the_prefix() {
        let mut cfg = AptConfig::new();
        cfg.init_defaults().unwrap();
        apply_termux_apt_paths(&mut cfg, Path::new("/data/data/com.termux/files/usr"));

        assert_eq!(
            cfg.get_dir("Dir::Cache", ""),
            "/data/data/com.termux/files/usr/var/cache/apt/"
        );
        assert_eq!(
            cfg.get_dir("Dir::Cache::archives", ""),
            "/data/data/com.termux/files/usr/var/cache/apt/archives/"
        );
        assert_eq!(
            cfg.get_dir("Dir::Bin::methods", ""),
            "/data/data/com.termux/files/usr/lib/apt/methods/"
        );
        assert_eq!(
            cfg.get("Dir::Bin::dpkg", ""),
            "/data/data/com.termux/files/usr/bin/dpkg"
        );
    }
}
