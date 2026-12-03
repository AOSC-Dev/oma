//! oma-specific runtime locations.
//!
//! These depend on oma's installation layout rather than the generic
//! Termux helpers in `oma_utils::prefix`.

use std::path::{Path, PathBuf};

use oma_utils::{is_termux, prefix::prefix};

/// Configuration file used by non-Termux builds.
const SYSTEM_CONFIG_FILE: &str = "/etc/oma.toml";

/// oma's configuration file: `$PREFIX/etc/oma.toml` on Termux and
/// `/etc/oma.toml` elsewhere.
pub fn oma_config_file() -> PathBuf {
    if is_termux() {
        prefix().join("etc/oma.toml")
    } else {
        PathBuf::from(SYSTEM_CONFIG_FILE)
    }
}

/// Plugin directories to search, in priority order.
pub fn plugin_dirs() -> Vec<PathBuf> {
    if is_termux() {
        vec![prefix().join("libexec")]
    } else {
        vec![
            PathBuf::from("/usr/local/libexec"),
            PathBuf::from("/usr/libexec"),
        ]
    }
}

/// The oma lock file under the given root.
///
/// Termux uses `$PREFIX/var/run` because `/run` is not available there.
pub fn lock_file(rootfs: &Path) -> PathBuf {
    if is_termux() {
        rootfs.join("var/run/lock/oma.lock")
    } else {
        rootfs.join("run/lock/oma.lock")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(not(feature = "termux"))]
    use std::path::PathBuf;

    #[test]
    fn plugin_dirs_follow_the_host_layout() {
        #[cfg(not(feature = "termux"))]
        {
            assert_eq!(
                plugin_dirs(),
                vec![
                    PathBuf::from("/usr/local/libexec"),
                    PathBuf::from("/usr/libexec")
                ]
            );
        }

        #[cfg(feature = "termux")]
        {
            assert_eq!(plugin_dirs(), vec![prefix().join("libexec")]);
        }
    }
}
