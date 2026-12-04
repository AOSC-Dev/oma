use std::time::Duration;

use clap::Args;
use oma_apt_pkg::AptConfig;
use oma_apt_pkg::search::{IndiciumSearch, OmaSearch, SearchResult, SearchType};
#[cfg(feature = "dbus")]
use oma_logger::debug;
use oma_logger::info;
use oma_pager::{exit_tui, prepare_create_tui};
use oma_pm::apt::{OmaApt, OmaAptArgs, Upgrade};
use render::{Task, Tui as TuiInner};
#[cfg(feature = "dbus")]
use zbus::Connection;

#[cfg(feature = "dbus")]
use crate::RT;
#[cfg(feature = "dbus")]
use crate::dbus::dbus_check;
#[cfg(feature = "dbus")]
use crate::subcommand::search::AmoProxy;
use crate::{
    args::CliExecuter, config::OmaConfig, exit_handle::ExitHandle, pb::ProgressBar,
    tui::render::PackageStatus,
};
use crate::{
    core::{commit_changes::CommitChanges, refresh::Refresh},
    error::OutputError,
    fl,
    root::root,
    subcommand::utils::{lock_oma, prepare_apt},
};

mod key_binding;
mod render;
mod state;
mod window;

#[derive(Debug, Args, Default)]
pub struct Tui {
    /// Fix apt broken status
    #[arg(short, long)]
    fix_broken: bool,
    /// Do not fix dpkg broken status
    #[arg(short, long)]
    no_fix_dpkg_status: bool,
    /// Install package(s) without fsync(2)
    #[arg(long)]
    force_unsafe_io: bool,
    /// Do not refresh repository metadata
    #[arg(long)]
    no_refresh: bool,
    /// Ignore repository and package dependency issues
    #[arg(long)]
    force_yes: bool,
    /// Replace configuration file(s) in the system those shipped in the package(s) to be installed (invokes `dpkg --force-confnew`)
    #[arg(long)]
    force_confnew: bool,
    /// Remove package(s) also remove configuration file(s), like apt purge
    #[arg(long, visible_alias = "purge")]
    remove_config: bool,
    /// Do not clean local package cache
    #[arg(long, help = fl!("clap-noclean-help"), env = "OMA_NO_CLEAN", value_parser = clap::builder::FalseyValueParser::new())]
    no_clean: bool,
}

pub(crate) enum Searcher {
    Local(Box<IndiciumSearch>),
    #[cfg(feature = "dbus")]
    Amo {
        _connection: Connection,
        proxy: AmoProxy<'static>,
    },
}

impl Searcher {
    #[cfg(feature = "dbus")]
    async fn connect_amo() -> anyhow::Result<Searcher> {
        let connection = Connection::system().await?;

        let peer_proxy = zbus::fdo::PeerProxy::builder(&connection)
            .destination("io.aosc.Amo")
            .path("/io/aosc/Amo")
            .build()
            .await?;

        peer_proxy
            .ping()
            .await
            .inspect_err(|e| debug!("Failed to connect amo: {e}"))?;

        let proxy = AmoProxy::new(&connection).await?;

        Ok(Searcher::Amo {
            _connection: connection,
            proxy,
        })
    }

    pub(crate) fn search(&self, query: &str) -> anyhow::Result<Vec<SearchResult>> {
        match self {
            Searcher::Local(indicium_search) => Ok(indicium_search.search(query)?),
            #[cfg(feature = "dbus")]
            Searcher::Amo { proxy, .. } => {
                Ok(serde_json::from_str(&RT.block_on(proxy.search(query))?)?)
            }
        }
    }

    #[allow(dead_code)]
    /// Refresh status metadata from fresh dpkg status data.
    pub(crate) fn refresh(&mut self, apt_db: &oma_apt_pkg::AptDb, dpkg: &oma_apt_pkg::DpkgState) {
        match self {
            Searcher::Local(indicium_search) => indicium_search.refresh_from(apt_db, dpkg),
            #[cfg(feature = "dbus")]
            Searcher::Amo { .. } => {}
        }
    }
}

impl CliExecuter for Tui {
    fn execute(self, config: OmaConfig) -> Result<ExitHandle, OutputError> {
        let Tui {
            fix_broken,
            force_unsafe_io,
            no_refresh,
            force_yes,
            force_confnew,
            remove_config,
            no_fix_dpkg_status,
            no_clean,
        } = self;

        if config.dry_run {
            info!("Running in dry-run mode, Exit.");
            return Ok(ExitHandle::default());
        }

        root(config.no_check_dbus())?;
        let _lock_fd = lock_oma(&config.sysroot)?;
        #[cfg(feature = "dbus")]
        let _fds = dbus_check(false, &config)?;

        let sysroot = &config.sysroot;
        if !no_refresh {
            Refresh::builder().config(&config).build().run()?;
        }

        let oma_apt_args = OmaAptArgs::builder()
            .sysroot(sysroot.to_string_lossy().to_string())
            .another_apt_options(&config.apt_options)
            .dpkg_force_confnew(force_confnew)
            .dpkg_force_unsafe_io(force_unsafe_io)
            .force_yes(force_yes)
            .build();

        let mut apt = OmaApt::new(vec![], oma_apt_args, false)?;
        prepare_apt(&mut apt, !no_fix_dpkg_status)?;

        let pb = ProgressBar::new_spinner(fl!("reading-database"), !config.no_progress());

        let (upgradable, upgradable_but_held) = apt.count_pending_upgradable_pkgs();
        let autoremove = apt.count_pending_autoremovable_pkgs();
        let installed = apt.count_installed_packages();

        let searcher = {
            #[cfg(feature = "dbus")]
            if config.amo && !config.no_check_dbus() {
                match RT.block_on(Searcher::connect_amo()) {
                    Ok(searcher) => searcher,
                    Err(_) => local_searcher(config.apt_config(), &pb)?,
                }
            } else {
                local_searcher(config.apt_config(), &pb)?
            }
            #[cfg(not(feature = "dbus"))]
            {
                local_searcher(config.apt_config(), &pb)?
            }
        };

        pb.finish_and_clear();

        let mut terminal = prepare_create_tui()
            .map_err(|e| OutputError::with_source("BUG: Failed to create crossterm instance", e))?;

        let tui = TuiInner::new(
            &apt,
            PackageStatus {
                installed,
                upgradable,
                upgradable_but_held,
                autoremove,
            },
            searcher,
        );

        let Task {
            execute_apt,
            install,
            remove,
            upgrade,
            autoremove,
        } = tui.run(&mut terminal, Duration::from_millis(250)).unwrap();

        exit_tui(&mut terminal)
            .map_err(|e| OutputError::with_source("BUG: Failed to exit tui", e))?;

        let mut exit = ExitHandle::default();

        if execute_apt {
            if upgrade {
                apt.upgrade(Upgrade::FullUpgrade)?;
            }

            apt.install(&install, false)?;
            apt.remove(
                remove
                    .iter()
                    .flat_map(|x| x.into_oma_package_without_version()),
                false,
                !autoremove,
            )?;

            exit = CommitChanges::builder()
                .apt(apt)
                .no_fixbroken(!fix_broken)
                .yes(false)
                .remove_config(remove_config)
                .autoremove(autoremove)
                .check_tum(upgrade)
                .is_upgrade(upgrade)
                .config(&config)
                .no_clean(no_clean)
                .build()
                .run()?;
        }

        Ok(exit)
    }
}

fn local_searcher(
    apt_cfg: &AptConfig,
    pb: &crate::pb::ProgressBar,
) -> Result<Searcher, OutputError> {
    let dpkg_path = apt_cfg.get_file("Dir::State::status", "var/lib/dpkg/status");

    let dpkg = oma_apt_pkg::DpkgState::from_file(&dpkg_path)?;
    let apt_db = oma_apt_pkg::AptDb::load_or_build(apt_cfg)?;

    let searcher =
        IndiciumSearch::new_with_cache(&apt_db, &dpkg, apt_cfg, SearchType::Live, |n| {
            pb.set_message(fl!("reading-database-with-count", count = n));
        })?;
    Ok(Searcher::Local(Box::new(searcher)))
}
