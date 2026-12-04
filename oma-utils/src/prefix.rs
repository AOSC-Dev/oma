//! Termux prefix resolution and prefix-aware host path mapping.
//!
//! The prefix is captured at build time from `$TERMUX__PREFIX` or `$PREFIX`,
//! so privilege escalators that drop the environment (e.g. `tsu` or `sudo`)
//! do not change path resolution. Builds that do not set either variable fall
//! back to the standard Termux prefix.

use std::path::{Path, PathBuf};

use crate::is_termux;

/// Prefix captured at build time from the Termux environment.
#[cfg(feature = "termux")]
pub const DEFAULT_PREFIX: &str = match option_env!("TERMUX__PREFIX") {
    Some(prefix) => prefix,
    None => match option_env!("PREFIX") {
        Some(prefix) => prefix,
        None => "/data/data/com.termux/files/usr",
    },
};

/// The Termux installation prefix, captured at build time.
///
/// Without the `termux` feature this is empty.
pub fn prefix() -> PathBuf {
    #[cfg(feature = "termux")]
    {
        PathBuf::from(DEFAULT_PREFIX)
    }
    #[cfg(not(feature = "termux"))]
    {
        PathBuf::new()
    }
}

fn host_path_with(rootfs: &Path, host: &str, prefix: &Path, termux: bool) -> PathBuf {
    let host = Path::new(host);

    if termux {
        let rest = host
            .strip_prefix("/usr")
            .or_else(|_| host.strip_prefix("/"))
            .unwrap_or(host);
        prefix.join(rest)
    } else {
        rootfs.join(host.strip_prefix("/").unwrap_or(host))
    }
}

/// Resolve an absolute path from the host layout for `rootfs`.
///
/// On Termux the whole system lives under `$PREFIX`: `/usr/share/...` maps to
/// `$PREFIX/share/...`, while `/etc/...` and `/var/...` map to
/// `$PREFIX/etc/...` and `$PREFIX/var/...`. On other systems the host path is
/// resolved below `rootfs`.
pub fn host_path(rootfs: &Path, host: &str) -> PathBuf {
    host_path_with(rootfs, host, &prefix(), is_termux())
}

/// Resolve an absolute or relative host path below an explicit Termux
/// `prefix`, using the same `/usr` mapping as [`host_path`].
pub fn host_path_from(prefix: &Path, host: &str) -> PathBuf {
    host_path_with(Path::new("/"), host, prefix, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_paths_are_resolved_below_the_root() {
        assert_eq!(
            host_path_with(
                Path::new("/mnt"),
                "/usr/share/apt",
                Path::new("/prefix"),
                false
            ),
            PathBuf::from("/mnt/usr/share/apt")
        );
        assert_eq!(
            host_path_with(Path::new("/"), "/etc/apt", Path::new("/prefix"), false),
            PathBuf::from("/etc/apt")
        );
    }

    #[test]
    fn host_paths_are_resolved_below_the_prefix() {
        let prefix = Path::new("/data/data/com.termux/files/usr");

        assert_eq!(
            host_path_with(Path::new("/mnt"), "/usr/share/apt", prefix, true),
            prefix.join("share/apt")
        );
        assert_eq!(
            host_path_with(Path::new("/"), "/etc/apt", prefix, true),
            prefix.join("etc/apt")
        );
    }

    #[cfg(not(feature = "termux"))]
    #[test]
    fn prefix_is_empty_without_termux() {
        assert!(prefix().as_os_str().is_empty());
    }

    #[test]
    fn host_paths_can_use_an_explicit_prefix() {
        let prefix = Path::new("/data/data/com.termux/files/usr");

        assert_eq!(host_path_from(prefix, "/usr/lib"), prefix.join("lib"));
        assert_eq!(host_path_from(prefix, "/etc/apt"), prefix.join("etc/apt"));
        assert_eq!(
            host_path_from(prefix, "var/cache/apt"),
            prefix.join("var/cache/apt")
        );
    }
}
