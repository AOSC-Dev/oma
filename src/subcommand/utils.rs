use std::io::IsTerminal;
use std::io::stderr;
use std::io::stdin;
use std::io::stdout;
use std::os::fd::OwnedFd;
use std::path::Path;

use crate::color::Colorize;
#[cfg(feature = "dbus")]
use crate::dbus::find_another_oma;
use crate::error::OutputError;
use crate::fl;
use crate::get_lock;
use crate::msg;
use crate::pb::ProgressBar;
use crate::utils::get_lists_dir;
use anyhow::Context;
use dialoguer::console;
use indexmap::IndexSet;
use oma_contents::searcher::Mode;
use oma_contents::searcher::search;
use oma_logger::{debug, error, info};
use oma_pm::CustomDownloadMessage;
use oma_pm::apt::OmaApt;
use oma_utils::GetLockError;
use oma_utils::get_file_lock;

pub(crate) fn handle_no_result(no_result: Vec<&str>, no_progress: bool) -> Result<(), OutputError> {
    if no_result.is_empty() {
        return Ok(());
    }

    let mut bin = IndexSet::with_hasher(ahash::RandomState::new());

    let pb = ProgressBar::new_spinner(fl!("searching"), !no_progress);

    for word in no_result {
        if word == "266" {
            error!("无法找到匹配关键字为艾露露的软件包");
        } else {
            error!("{}", fl!("could-not-find-pkg-from-keyword", c = word));

            search(get_lists_dir(), Mode::BinProvides, word, |(pkg, file)| {
                if file == format!("/usr/bin/{word}") {
                    bin.insert((pkg, word));
                }
            })
            .ok();
        }
    }

    pb.finish_and_clear();

    if !bin.is_empty() {
        info!("{}", fl!("no-result-bincontents-tips"));
        for (pkg, cmd) in bin {
            msg!(
                "{}",
                fl!(
                    "no-result-bincontents-tips-2",
                    pkg = pkg.emphasis_color(),
                    cmd = cmd.secondary_color()
                )
            );
        }
    }

    Err(OutputError::msg(fl!("has-error-on-top")))
}

pub(crate) fn lock_oma(sysroot: impl AsRef<Path>) -> Result<OwnedFd, OutputError> {
    let lock = get_lock(sysroot.as_ref());
    std::fs::create_dir_all(
        lock.parent()
            .ok_or_else(|| anyhow::anyhow!("Path {} is root", lock.display()))?,
    )
    .context("Failed to create lock dir")?;

    let lock_path = lock.display().to_string();
    let lock = get_file_lock(lock).map_err(|e| {
        let path = lock_path.as_str();
        match e {
            GetLockError::Initialize(e) => {
                OutputError::with_source(fl!("failed-to-lock-oma", path = path), e)
            }
            GetLockError::SetLock(errno) => {
                OutputError::with_source(fl!("failed-to-lock-oma", path = path), errno)
            }
            GetLockError::SetLockWithProcess(_, pid) => {
                #[cfg(feature = "dbus")]
                let error_str = match find_another_oma() {
                    Ok(status) => fl!("another-oma-is-running", s = status, pid = pid),
                    Err(_) => fl!("another-oma-is-running-without-status", pid = pid),
                };
                #[cfg(not(feature = "dbus"))]
                let error_str = fl!("another-oma-is-running-without-status", pid = pid);

                OutputError::msg(error_str)
            }
        }
    })?;

    Ok(lock)
}

/// Prepare apt's cache for a transaction.
///
/// Replays dpkg's journal when requested and applies apt's corrections for
/// packages in non-ok dpkg states. Call this before marking any package: apt
/// applies the user's request on top of the corrected state, and oma should
/// do the same.
pub(crate) fn prepare_apt(apt: &mut OmaApt, fix_dpkg_journal: bool) -> Result<(), OutputError> {
    if fix_dpkg_journal && apt.dpkg_state_needs_repair() {
        info!("{}", fl!("fixing-status"));
    }

    apt.prepare(fix_dpkg_journal)?;

    Ok(())
}

pub fn download_message() -> Option<CustomDownloadMessage> {
    const NAME_VERSION_LENGTH_LIMIT: usize = 35;

    Some(Box::new(|entry| {
        let name_and_version = format!("{} {}", entry.name(), entry.new_version());
        let name_and_version = if console::measure_text_width(&name_and_version)
            > NAME_VERSION_LENGTH_LIMIT
        {
            console::truncate_str(&name_and_version, NAME_VERSION_LENGTH_LIMIT, "...").to_string()
        } else {
            name_and_version
        };

        format!("{} ({})", name_and_version, entry.arch()).into()
    }))
}

pub fn is_terminal() -> bool {
    let res = stderr().is_terminal() && stdout().is_terminal() && stdin().is_terminal();
    debug!("is terminal: {}", res);
    res
}
