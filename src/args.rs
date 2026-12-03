use std::{env, ffi::OsStr, fmt::Display, sync::LazyLock};

use clap::{
    Arg, Args, ColorChoice, Command, Parser, Subcommand, builder::Styles, crate_name, crate_version,
};
use enum_dispatch::enum_dispatch;
use itertools::Itertools;
use oma_logger::OmaFormatter;
use oma_utils::is_ci;

use crate::{
    GlobalOptions,
    clean::Clean,
    command_not_found::CommandNotFound,
    config::OmaConfig,
    contents_find::{Files, Provides},
    depends::Depends,
    download::Download,
    error::OutputError,
    exit_handle::ExitHandle,
    fix_broken::FixBroken,
    fl,
    history::{History, Undo},
    install::Install,
    lang::SYSTEM_LANG,
    list::List,
    mark::Mark,
    pick::Pick,
    rdepends::Rdepends,
    refresh::Refresh,
    remove::{Purge, Remove},
    search::Search,
    show::Show,
    subcommand::{
        generate::GenerateManpages,
        size_analyzer::SizeAnalyzer,
        tree::{Tree, Why},
        utils::is_terminal,
    },
    tui::Tui,
    upgrade::Upgrade,
};

#[cfg(feature = "aosc-common")]
use crate::topics::Topics;

#[enum_dispatch]
pub(crate) trait CliExecuter {
    fn execute(self, config: OmaConfig) -> Result<ExitHandle, OutputError>;
}

pub static HELP_HEADING: LazyLock<String> = LazyLock::new(|| fl!("clap-command"));
pub static ARG_HELP_HEADING: LazyLock<String> = LazyLock::new(|| fl!("clap-options"));
pub static ARG_HELP_HEADING_MUST: LazyLock<String> = LazyLock::new(|| fl!("clap-argument"));
pub static HELP_TEMPLATE: LazyLock<String> = LazyLock::new(|| {
    format!(
        "\
{{before-help}}{{about-with-newline}}
{}{}:{} {{usage}}

{{all-args}}{{after-help}}\
    ",
        Styles::default().get_usage().render(),
        fl!("clap-usage"),
        Styles::default().get_usage().render_reset()
    )
});
pub static FORCE_UNSAFE_IO_TRANSLATE: LazyLock<String> = LazyLock::new(|| {
    fl!(
        "clap-force-unsafe-io-help",
        dangerous = dangerous_color(fl!("clap-dangerous"))
    )
});

#[inline]
pub fn dangerous_color(msg: impl Display) -> String {
    crate::console::style(msg).red().bold().to_string()
}

#[derive(Parser, Debug)]
#[command(
    version,
    about = fl!("clap-about"),
    long_about = None,
    disable_version_flag = true,
    max_term_width = 80,
    after_help = after_help(),
    subcommands = custom_subcmds(),
    subcommand_help_heading = &**HELP_HEADING,
    subcommand_value_name = &**HELP_HEADING,
    next_help_heading = &**ARG_HELP_HEADING,
    disable_help_flag = true,
    disable_help_subcommand = true,
    override_usage = format!(
        "{}oma{} [{}] [{}]",
        Styles::default().get_literal().render(),
        Styles::default().get_literal().render_reset(),
        fl!("clap-argument"),
        fl!("clap-command")
    ),
    help_template = &*HELP_TEMPLATE,
)]
pub struct OhManagerAilurus {
    #[command(flatten)]
    pub global: GlobalOptions,
    #[command(subcommand)]
    pub subcmd: Option<SubCmd>,
}

impl OhManagerAilurus {
    pub fn debug_formatter(&self) -> OmaFormatter {
        OmaFormatter::new()
            .with_ansi(self.enable_ansi())
            .with_file(true)
            .with_time(true)
            .with_debug(true)
    }

    #[inline]
    pub fn enable_ansi(&self) -> bool {
        // 在 CI 环境中禁用 ANSI，避免日志被转义序列污染。
        !is_ci()
            && ((self.global.color != ColorChoice::Never && is_terminal())
                || self.global.color == ColorChoice::Always)
    }
}

#[enum_dispatch(CliExecuter)]
#[derive(Debug, Subcommand)]
pub enum SubCmd {
    /// Install package(s) from the repository
    #[command(
        visible_alias = "add",
        about = fl!("clap-install-help"),
        help_template = &*HELP_TEMPLATE,
    )]
    #[command(next_help_heading = &**crate::args::ARG_HELP_HEADING)]
    Install(Install),
    /// Upgrade packages installed on the system
    #[command(visible_alias = "full-upgrade", about = fl!("clap-upgrade-help"), help_template = &*HELP_TEMPLATE)]
    #[command(next_help_heading = &**crate::args::ARG_HELP_HEADING)]
    Upgrade(Upgrade),
    /// Download package(s) from the repository
    #[command(about = fl!("clap-download-help"), help_template = &*HELP_TEMPLATE)]
    #[command(next_help_heading = &**crate::args::ARG_HELP_HEADING)]
    Download(Download),
    /// Remove the specified package(s)
    #[command(
        visible_alias = "del",
        visible_alias = "rm",
        visible_alias = "autoremove",
        about = fl!("clap-remove-help"),
        help_template = &*HELP_TEMPLATE,
    )]
    #[command(next_help_heading = &**crate::args::ARG_HELP_HEADING)]
    Remove(Remove),
    /// Refresh repository metadata/catalog
    #[command(about = fl!("clap-refresh-help"), help_template = &*HELP_TEMPLATE)]
    #[command(next_help_heading = &**crate::args::ARG_HELP_HEADING)]
    Refresh(Refresh),
    /// Show information on the specified package(s)
    #[command(visible_alias = "info", about = fl!("clap-show-help"), help_template = &*HELP_TEMPLATE)]
    #[command(next_help_heading = &**crate::args::ARG_HELP_HEADING)]
    Show(Show),
    /// Search for package(s) available from the repository
    #[command(about = fl!("clap-search-help"), help_template = &*HELP_TEMPLATE)]
    #[command(next_help_heading = &**crate::args::ARG_HELP_HEADING)]
    Search(Search),
    /// List files in the specified package
    #[command(about = fl!("clap-files-help"), help_template = &*HELP_TEMPLATE)]
    #[command(next_help_heading = &**crate::args::ARG_HELP_HEADING)]
    Files(Files),
    /// Search for package(s) that provide(s) certain patterns in a path
    #[command(about = fl!("clap-provides-help"), help_template = &*HELP_TEMPLATE)]
    #[command(next_help_heading = &**crate::args::ARG_HELP_HEADING)]
    Provides(Provides),
    /// Resolve broken dependencies in the system
    #[command(about = fl!("clap-fixbroken-help"), help_template = &*HELP_TEMPLATE)]
    #[command(next_help_heading = &**crate::args::ARG_HELP_HEADING)]
    FixBroken(FixBroken),
    /// Install specific version of a package
    #[command(about = fl!("clap-pick-help"), help_template = &*HELP_TEMPLATE)]
    #[command(next_help_heading = &**crate::args::ARG_HELP_HEADING)]
    Pick(Pick),
    /// Mark status for one or multiple package(s)
    #[command(about = fl!("clap-mark-help"), help_template = &*HELP_TEMPLATE)]
    #[command(next_help_heading = &**crate::args::ARG_HELP_HEADING)]
    Mark(Mark),
    /// List available package(s)
    #[command(about = fl!("clap-list-help"), help_template = &*HELP_TEMPLATE)]
    #[command(next_help_heading = &**crate::args::ARG_HELP_HEADING)]
    List(List),
    /// Lists dependencies of one or multiple packages
    #[command(visible_alias = "dep", about = fl!("clap-depends-help"), help_template = &*HELP_TEMPLATE)]
    #[command(next_help_heading = &**crate::args::ARG_HELP_HEADING)]
    Depends(Depends),
    /// List reverse dependency(ies) for the specified package(s)
    #[command(visible_alias = "rdep", about = fl!("clap-rdepends-help"), help_template = &*HELP_TEMPLATE)]
    #[command(next_help_heading = &**crate::args::ARG_HELP_HEADING)]
    Rdepends(Rdepends),
    /// Clear downloaded package cache
    #[command(about = fl!("clap-clean-help"), help_template = &*HELP_TEMPLATE)]
    #[command(next_help_heading = &**crate::args::ARG_HELP_HEADING)]
    Clean(Clean),
    /// Show a history/log of package changes in the system
    #[command(visible_alias = "log", about = fl!("clap-history-help"), help_template = &*HELP_TEMPLATE)]
    #[command(next_help_heading = &**crate::args::ARG_HELP_HEADING)]
    History(History),
    /// Undo system changes operation
    #[command(about = fl!("clap-undo-help"), help_template = &*HELP_TEMPLATE)]
    #[command(next_help_heading = &**crate::args::ARG_HELP_HEADING)]
    Undo(Undo),
    /// oma tui interface
    #[command(about = fl!("clap-tui-help"), help_template = &*HELP_TEMPLATE)]
    #[command(next_help_heading = &**crate::args::ARG_HELP_HEADING)]
    Tui(Tui),
    /// Print version
    #[command(about = fl!("clap-version-help"), help_template = &*HELP_TEMPLATE)]
    #[command(next_help_heading = &**crate::args::ARG_HELP_HEADING)]
    Version(Version),
    #[cfg(feature = "aosc-common")]
    /// Manage testing topics enrollment
    #[command(visible_alias = "topic", visible_alias = "atm", about = fl!("clap-topics-help"), help_template = &*HELP_TEMPLATE)]
    #[command(next_help_heading = &**crate::args::ARG_HELP_HEADING)]
    Topics(Topics),
    #[cfg(feature = "aosc-common")]
    /// Manage Mirrors enrollment
    #[command(visible_alias = "mirrors", about = fl!("clap-mirror-help"), help_template = &*HELP_TEMPLATE)]
    #[command(next_help_heading = &**crate::args::ARG_HELP_HEADING)]
    Mirror(crate::mirror::CliMirror),
    /// purge (like apt purge) the specified package(s)
    #[command(hide = true, help_template = &*HELP_TEMPLATE)]
    #[command(next_help_heading = &**crate::args::ARG_HELP_HEADING)]
    Purge(Purge),
    /// command-not-found
    #[command(hide = true, help_template = &*HELP_TEMPLATE)]
    #[command(next_help_heading = &**crate::args::ARG_HELP_HEADING)]
    CommandNotFound(CommandNotFound),
    /// Generate manpages
    #[command(hide = true)]
    #[command(help_template = &*HELP_TEMPLATE)]
    #[command(next_help_heading = &**crate::args::ARG_HELP_HEADING)]
    GenerateManpages(GenerateManpages),
    /// Packages size analyzer
    #[command(about = fl!("clap-size-analyzer-help"))]
    #[command(next_help_heading = &**crate::args::ARG_HELP_HEADING)]
    #[command(help_template = &*HELP_TEMPLATE)]
    SizeAnalyzer(SizeAnalyzer),
    /// Display a tree visualization of a dependency graph
    #[command(about = fl!("clap-tree-help"))]
    #[command(help_template = &*HELP_TEMPLATE)]
    #[command(next_help_heading = &**crate::args::ARG_HELP_HEADING)]
    Tree(Tree),
    /// Why package is installed
    #[command(about = fl!("clap-why-help"))]
    #[command(help_template = &*HELP_TEMPLATE)]
    #[command(next_help_heading = &**crate::args::ARG_HELP_HEADING)]
    Why(Why),
}

#[derive(Debug, Args)]
pub struct Version;

impl CliExecuter for Version {
    fn execute(self, _config: OmaConfig) -> Result<ExitHandle, OutputError> {
        print_version();
        Ok(ExitHandle::default())
    }
}

#[inline]
pub fn print_version() {
    println!("{} {}", crate_name!(), crate_version!());
}

fn after_help() -> &'static str {
    if SYSTEM_LANG.starts_with("zh") {
        "本 oma 具有超级小熊猫力！"
    } else {
        ""
    }
}

fn custom_subcmds() -> Vec<Command> {
    let plugins = list_helpers();
    if let Ok(plugins) = plugins {
        plugins
            .iter()
            .map(|plugin| {
                let name = plugin.strip_prefix("oma-").unwrap_or("???");
                Command::new(name.to_string())
                    .arg(
                        Arg::new("COMMANDS")
                            .required(false)
                            .num_args(1..)
                            .help("Applet specific commands"),
                    )
                    .about("")
            })
            .collect()
    } else {
        vec![]
    }
}

fn list_helpers() -> Result<Vec<String>, anyhow::Error> {
    let system_dir = crate::locations::libexec_dir();
    let local_dir = crate::locations::local_libexec_dir();

    let mut plugins_dir: Box<dyn Iterator<Item = std::io::Result<std::fs::DirEntry>>> =
        match system_dir.read_dir() {
            Ok(dir) => Box::new(dir),
            Err(_) => Box::new(std::iter::empty()),
        };

    if local_dir != system_dir {
        if let Ok(local_plugins) = local_dir.read_dir() {
            plugins_dir = Box::new(plugins_dir.chain(local_plugins));
        }
    }

    let plugins = plugins_dir
        .filter_map(|x| {
            if let Ok(x) = x {
                let path = x.path();
                let filename = path
                    .file_name()
                    .unwrap_or_else(|| OsStr::new(""))
                    .to_string_lossy();
                if path.is_file() && filename.starts_with("oma-") {
                    return Some(filename.to_string());
                }
            }
            None
        })
        .unique()
        .collect();

    Ok(plugins)
}
