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

/// oma's system plugin directory.
pub fn libexec_dir() -> PathBuf {
    if is_termux() {
        prefix().join("libexec")
    } else {
        PathBuf::from("/usr/libexec")
    }
}

/// oma's local plugin directory.
///
/// On Termux the prefix is already the local installation tree, so this is
/// the same as [`libexec_dir`].
pub fn local_libexec_dir() -> PathBuf {
    if is_termux() {
        libexec_dir()
    } else {
        PathBuf::from("/usr/local/libexec")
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
            assert_eq!(libexec_dir(), PathBuf::from("/usr/libexec"));
            assert_eq!(local_libexec_dir(), PathBuf::from("/usr/local/libexec"));
        }

        #[cfg(feature = "termux")]
        {
            assert_eq!(local_libexec_dir(), libexec_dir());
        }
    }
}
