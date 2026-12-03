//! oma-specific runtime locations.
//!
//! These depend on oma's installation layout rather than the generic
//! Termux helpers in `oma_utils::prefix`.

use std::path::{Path, PathBuf};

use oma_utils::{
    is_termux,
    prefix::{host_path, prefix},
};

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
    if is_termux() {
        rootfs.join("var/run/lock/oma.lock")
    } else {
        rootfs.join("run/lock/oma.lock")
    }
}
