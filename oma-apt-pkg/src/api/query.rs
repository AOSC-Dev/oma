use std::borrow::Cow;
use std::path::Path;

use glob_match::glob_match;

use super::arch::{Arch, PackageKey};
use super::model::Version;
use super::state::{AptState, has_non_local_version};

/// One resolved query: the selected package plus its filtered versions.
#[derive(Debug)]
pub struct ResolvedPackage<'a> {
    /// The selected package identity.
    pub key: PackageKey,
    /// The versions this query selects: borrowed from the state when no
    /// version/branch filter was applied, owned otherwise.
    pub versions: Cow<'a, [Version]>,
    /// The architecture selector the query carried, if any.
    pub arch: Option<Arch>,
    /// Whether this result came from a local `.deb` path query.
    pub local: bool,
}

/// Result of resolving package queries.
#[derive(Debug)]
pub struct QueryResolution<'a> {
    /// Resolved queries, in query order.
    pub resolved: Vec<ResolvedPackage<'a>>,
    /// Queries that matched no package.
    pub no_match: Vec<String>,
}

/// Resolve package name and local-path queries against a loaded [`AptState`].
///
/// Package selection lives here rather than in the stored state: `AptState`
/// is the package catalog, while this type answers the CLI/TUI query
/// language (`name[:arch][=version|/branch]`, globs and `.deb` paths).
#[derive(Debug)]
pub struct PackageResolver<'a> {
    state: &'a AptState,
}

impl<'a> PackageResolver<'a> {
    /// Query resolver reading from `state`.
    pub fn new(state: &'a AptState) -> Self {
        Self { state }
    }

    /// Resolve package queries the way apt resolves a package name.
    ///
    /// A local `.deb` path must first be added with [`AptState::insert_deb`].
    /// Non-path queries ignore file-only local records, so mixing a `.deb`
    /// path with a package name does not expose the local record as a
    /// repository version. Versions are borrowed from the state unless a
    /// `=version` or `/branch` filter (or local records) requires a filtered
    /// copy.
    pub fn resolve(&self, queries: Vec<String>) -> QueryResolution<'a> {
        let mut resolved = Vec::new();
        let mut no_match = Vec::new();

        for query in queries {
            if query.ends_with(".deb") && Path::new(&query).is_file() {
                if !self.resolve_deb(&query, &mut resolved) {
                    no_match.push(query);
                }
                continue;
            }

            let parsed = Query::parse(&query);
            let glob =
                parsed.name.contains('*') || parsed.name.contains('?') || parsed.name.contains('[');

            let matched = if glob {
                let mut matched = false;
                for group in self.state.groups() {
                    let name = group.name();
                    if glob_match(parsed.name, name) {
                        matched |= self.resolve_name(name, parsed, &mut resolved);
                    }
                }
                matched
            } else {
                self.state
                    .group(parsed.name)
                    .is_some_and(|group| self.resolve_name(group.name(), parsed, &mut resolved))
            };

            if !matched {
                no_match.push(query);
            }
        }

        QueryResolution { resolved, no_match }
    }

    /// Resolve one package name for `parsed`, appending the selected version
    /// group. Returns whether anything matched.
    fn resolve_name(
        &self,
        name: &'a str,
        parsed: Query<'_>,
        resolved: &mut Vec<ResolvedPackage<'a>>,
    ) -> bool {
        let Some(arch) = self.select_arch(name, parsed.arch) else {
            return false;
        };
        let versions = self.state.versions_of(name, arch);
        // `:all` names the `Architecture: all` variant: it resolves to the
        // native package (APT attaches `all` versions there), but must not
        // also return that package's native builds.
        let all_only = parsed.arch == Some(Arch::ALL);
        // Locally inserted `.deb` records that only describe a file must not
        // appear in normal package queries. A version also present in an
        // index still does: its sources list both provenances.
        let has_local_only = versions.iter().any(Version::is_local_only);
        let selected: Cow<'a, [Version]> = if !has_local_only
            && !all_only
            && parsed.version.is_none()
            && parsed.branch.is_none()
        {
            Cow::Borrowed(versions)
        } else {
            Cow::Owned(
                versions
                    .iter()
                    .filter(|version| !version.is_local_only())
                    .filter(|version| !all_only || version.is_all())
                    .filter(|version| matches_version(version, parsed.version, parsed.branch))
                    .filter_map(|version| {
                        // A branch query reports only the sources of that
                        // branch; a version may also be in other suites.
                        let Some(branch) = parsed.branch else {
                            return Some(version.clone());
                        };
                        let mut version = version.clone();
                        version.sources.retain(|source| source.suite == branch);
                        (!version.sources.is_empty()).then_some(version)
                    })
                    .collect(),
            )
        };
        if selected.is_empty() {
            return false;
        }

        resolved.push(ResolvedPackage {
            key: PackageKey::new(name, (*arch).clone()),
            versions: selected,
            arch: parsed.arch.map(Arch::new),
            local: false,
        });
        true
    }

    /// Resolve a local `.deb` that the caller already inserted into the state.
    fn resolve_deb(&self, path: &str, resolved: &mut Vec<ResolvedPackage<'a>>) -> bool {
        let Ok(control) = crate::deb::parse_deb(path) else {
            return false;
        };
        let version_arch = Arch::new(
            control
                .architecture
                .clone()
                .unwrap_or_else(|| self.state.native_arch().to_string()),
        );
        let package_arch = if version_arch.is_all() {
            self.state.native_arch().clone()
        } else {
            version_arch.clone()
        };
        let key = PackageKey::new(control.package.clone(), package_arch.clone());
        let source = crate::deb::source_for(path);
        let versions = self.state.versions_of(&control.package, &package_arch);
        if versions.is_empty() {
            return false;
        }
        let Some(index) = versions.iter().position(|version| {
            version.version() == control.version.as_deref()
                && version.arch == version_arch
                && version.sources.iter().any(|candidate| {
                    candidate.is_local_deb() && candidate.base_url == source.base_url
                })
        }) else {
            return false;
        };

        resolved.push(ResolvedPackage {
            key,
            versions: Cow::Borrowed(&versions[index..index + 1]),
            arch: None,
            local: true,
        });
        true
    }

    fn select_arch(&self, name: &str, qualifier: Option<&str>) -> Option<&'a Arch> {
        match qualifier {
            Some(Arch::ALL) | Some(Arch::NATIVE) => self
                .state
                .arch_of(name, self.state.native_arch().as_str())
                .filter(|arch| has_non_local_version(self.state.versions_of(name, arch))),
            Some(Arch::ANY) => self
                .state
                .archs_of(name)
                .find(|arch| has_non_local_version(self.state.versions_of(name, arch))),
            None => self.state.preferred_arch(name),
            Some(arch) => self
                .state
                .arch_of(name, arch)
                .filter(|arch| has_non_local_version(self.state.versions_of(name, arch))),
        }
    }
}

/// A parsed package query: `name[:arch][=version|/branch]`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Query<'a> {
    pub(crate) name: &'a str,
    pub(crate) arch: Option<&'a str>,
    pub(crate) version: Option<&'a str>,
    pub(crate) branch: Option<&'a str>,
}

impl<'a> Query<'a> {
    pub(crate) fn parse(query: &'a str) -> Self {
        let (name, version) = match query.split_once('=') {
            Some((name, version)) => (name, Some(version)),
            None => (query, None),
        };
        let (name, branch) = match name.split_once('/') {
            Some((name, branch)) => (name, Some(branch)),
            None => (name, None),
        };
        let (name, arch) = match name.rsplit_once(':') {
            Some((name, arch)) => (name, Some(arch)),
            None => (name, None),
        };
        Self {
            name,
            arch,
            version,
            branch,
        }
    }
}

pub(crate) fn matches_version(
    version: &Version,
    exact: Option<&str>,
    branch: Option<&str>,
) -> bool {
    if let Some(exact) = exact {
        return version.version() == Some(exact);
    }
    if let Some(branch) = branch {
        return version.sources.iter().any(|source| source.suite == branch);
    }
    true
}
