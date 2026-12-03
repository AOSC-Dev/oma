//! oma-specific runtime locations.
//!
//! These depend on oma's installation layout rather than the generic
//! Termux helpers in `oma_utils::prefix`.

use std::path::{Path, PathBuf};

use oma_utils::prefix::host_path;

#[cfg(feature = "termux")]
use oma_utils::prefix::prefix;

/// Configuration file used by non-Termux builds.
#[cfg(not(feature = "termux"))]
const SYSTEM_CONFIG_FILE: &str = "/etc/oma.toml";

/// oma's configuration file: `$PREFIX/etc/oma.toml` on Termux and
/// `/etc/oma.toml` elsewhere.
pub fn oma_config_file() -> PathBuf {
    #[cfg(feature = "termux")]
    {
        prefix().join("etc/oma.toml")
    }
    #[cfg(not(feature = "termux"))]
    {
        PathBuf::from(SYSTEM_CONFIG_FILE)
    }
}

/// oma's system plugin directory.
pub fn libexec_dir() -> PathBuf {
    host_path(Path::new("/"), "/usr/libexec")
}

/// oma's local plugin directory.
pub fn local_libexec_dir() -> PathBuf {
    host_path(Path::new("/"), "/usr/local/libexec")
}

/// The oma lock file under the given root.
///
/// Termux uses `$PREFIX/var/run` because `/run` is not available there.
pub fn lock_file(rootfs: &Path) -> PathBuf {
    #[cfg(feature = "termux")]
    {
        rootfs.join("var/run/lock/oma.lock")
    }
    #[cfg(not(feature = "termux"))]
    {
        rootfs.join("run/lock/oma.lock")
    }
}
