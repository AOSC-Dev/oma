use super::*;
use crate::api::{PackageResolver, SourceKind};
use std::io::Write;

fn control(name: &str, version: &str, arch: &str, description: &str) -> Control {
    crate::deb::parse_control_entry(&format!(
        "Package: {name}\nVersion: {version}\nArchitecture: {arch}\nDescription: {description}\n\n"
    ))
    .unwrap()
}

fn source(arch: &str, suite: &str) -> Source {
    Source {
        kind: SourceKind::Repository,
        base_url: "file:/repo".to_string(),
        suite: suite.to_string(),
        component: Some("main".to_string()),
        arch: Some(arch.to_string()),
    }
}

fn state(native: &str, archs: &[&str]) -> AptState {
    AptState {
        native: Arch::new(native),
        architectures: archs.iter().map(|arch| Arch::new(*arch)).collect(),
        groups: IndexMap::new(),
        installed: HashMap::new(),
        status_path: PathBuf::new(),
        files: Vec::new(),
        archive: None,
    }
}

fn add(state: &mut AptState, name: &str, version: &str, arch: &str) {
    add_pair(
        state,
        control(name, version, arch, "test"),
        source(arch, "stable"),
    );
}

fn add_pair(state: &mut AptState, control: Control, source: Source) {
    let version_arch = Arch::new(
        control
            .architecture
            .clone()
            .unwrap_or_else(|| state.native.to_string()),
    );
    let package_arch = if version_arch.is_all() {
        state.native.clone()
    } else {
        version_arch.clone()
    };
    state.insert_version(
        &control.package.clone(),
        package_arch,
        Version {
            control,
            sources: vec![source],
            arch: version_arch,
        },
    );
}

fn versions(package: &Package<'_>) -> Vec<(String, String)> {
    package
        .versions()
        .iter()
        .map(|version| {
            (
                version.version().unwrap_or_default().to_string(),
                version.arch().as_str().to_string(),
            )
        })
        .collect()
}

#[test]
fn all_is_a_version_flag_not_a_package_arch() {
    let mut state = state("amd64", &["amd64", "i386"]);
    add(&mut state, "foo", "1", "amd64");
    add(&mut state, "foo", "2", "i386");
    add(&mut state, "foo", "3", "all");

    let group = state.group("foo").unwrap();
    let mut arches: Vec<_> = group.packages().map(|pkg| pkg.arch().to_string()).collect();
    arches.sort();
    assert_eq!(arches, vec!["amd64", "i386"]);

    let native = state.package("foo", &Arch::new("amd64")).unwrap();
    assert_eq!(
        versions(&native),
        vec![
            ("1".to_string(), "amd64".to_string()),
            ("3".to_string(), "all".to_string())
        ]
    );
    let foreign = state.package("foo", &Arch::new("i386")).unwrap();
    assert_eq!(
        versions(&foreign),
        vec![("2".to_string(), "i386".to_string())]
    );
}

#[test]
fn resolve_uses_apt_architecture_views() {
    let mut state = state("amd64", &["amd64", "i386"]);
    add(&mut state, "foo", "1", "amd64");
    add(&mut state, "foo", "2", "i386");
    add(&mut state, "foo", "3", "all");
    add(&mut state, "bar", "1", "i386");
    add(&mut state, "baz", "1", "all");

    assert_eq!(
        PackageResolver::new(&state)
            .resolve(vec!["foo".into()])
            .resolved[0]
            .key
            .arch
            .as_str(),
        "amd64"
    );
    for query in ["foo:native", "foo:any", "foo:all", "foo:amd64"] {
        let resolution = PackageResolver::new(&state).resolve(vec![query.into()]);
        assert_eq!(resolution.resolved[0].key.arch.as_str(), "amd64", "{query}");
    }
    let foreign = PackageResolver::new(&state).resolve(vec!["foo:i386".into()]);
    assert_eq!(foreign.resolved[0].key.arch.as_str(), "i386");

    // `:all` is the `Architecture: all` variant of the native package, not
    // every version of it.
    let all = PackageResolver::new(&state).resolve(vec!["foo:all".into()]);
    assert_eq!(all.resolved[0].versions.len(), 1);
    assert_eq!(all.resolved[0].versions[0].arch().as_str(), "all");
    // A concrete architecture still accepts the `all` versions.
    let native = PackageResolver::new(&state).resolve(vec!["foo:amd64".into()]);
    assert!(
        native.resolved[0]
            .versions
            .iter()
            .any(|version| version.arch().as_str() == "all")
    );

    // A package only a foreign architecture has falls back for a plain
    // query, but `:native`/`:all` do not.
    let fallback = PackageResolver::new(&state).resolve(vec!["bar".into()]);
    assert_eq!(fallback.resolved[0].key.arch.as_str(), "i386");
    for query in ["bar:native", "bar:all"] {
        assert_eq!(
            PackageResolver::new(&state)
                .resolve(vec![query.into()])
                .no_match,
            vec![query]
        );
    }

    // An `all`-only package belongs to the native package.
    let all_only = PackageResolver::new(&state).resolve(vec!["baz".into()]);
    assert_eq!(all_only.resolved[0].key.arch.as_str(), "amd64");
    assert_eq!(all_only.resolved[0].versions[0].arch().as_str(), "all");
    assert_eq!(
        PackageResolver::new(&state)
            .resolve(vec!["baz:i386".into()])
            .no_match,
        vec!["baz:i386"]
    );
}

#[test]
fn version_and_branch_queries_filter_one_package() {
    let mut state = state("amd64", &["amd64"]);
    add(&mut state, "foo", "1", "amd64");
    add_pair(
        &mut state,
        control("foo", "2", "amd64", "preview"),
        source("amd64", "preview"),
    );

    let exact = PackageResolver::new(&state).resolve(vec!["foo=1".into()]);
    assert_eq!(exact.resolved[0].versions.len(), 1);
    assert_eq!(exact.resolved[0].versions[0].version(), Some("1"));

    let branch = PackageResolver::new(&state).resolve(vec!["foo/preview".into()]);
    assert_eq!(branch.resolved[0].versions.len(), 1);
    assert_eq!(branch.resolved[0].versions[0].version(), Some("2"));
}

#[test]
fn status_merges_into_packages_and_adds_missing_ones() {
    let mut state = state("amd64", &["amd64", "i386"]);
    add(&mut state, "foo", "1", "amd64");
    add(&mut state, "libfoo", "2", "amd64");

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("status");
    let mut file = std::fs::File::create(&path).unwrap();
    file.write_all(
        b"Package: foo\nVersion: 1\nArchitecture: amd64\nStatus: install ok installed\n\n\
Package: vendor-tool\nVersion: 7\nArchitecture: amd64\nStatus: install ok installed\n\n\
Package: vendor-tool\nVersion: 7\nArchitecture: i386\nStatus: install ok installed\n\n\
Package: libfoo\nVersion: 1\nArchitecture: i386\nStatus: install ok installed\n\n\
Package: removed-tool\nVersion: 1\nArchitecture: amd64\nStatus: deinstall ok config-files\n\n",
    )
    .unwrap();
    state.status_path = path;
    state.merge_status().unwrap();

    let foo = state.package("foo", &Arch::new("amd64")).unwrap();
    assert_eq!(foo.installed_version(), Some("1"));
    assert!(
        foo.versions()
            .iter()
            .any(|version| version.sources.iter().any(Source::is_dpkg_status))
    );

    let plain = PackageResolver::new(&state).resolve(vec!["vendor-tool".into()]);
    assert_eq!(plain.resolved[0].key.arch.as_str(), "amd64");
    assert!(state.is_installed(&plain.resolved[0].key));
    assert_eq!(
        PackageResolver::new(&state)
            .resolve(vec!["vendor-tool:i386".into()])
            .resolved[0]
            .key
            .arch
            .as_str(),
        "i386"
    );
    // A status-only package records its architectures in package order too,
    // so `:any` resolves.
    let any = PackageResolver::new(&state).resolve(vec!["vendor-tool:any".into()]);
    assert_eq!(any.resolved[0].key.arch.as_str(), "amd64");

    // One search result per group: an installed foreign build still counts
    // as installed even though the preferred package is the native one.
    let libfoo = state.group("libfoo").unwrap();
    assert_eq!(libfoo.installed_version(), Some("1"));
    assert_eq!(
        libfoo.installed_package().unwrap().arch().as_str(),
        "i386",
        "the installed package is selected, not the preferred native one"
    );

    assert!(state.group("foo").unwrap().has_repository_version());
    assert!(!state.group("vendor-tool").unwrap().has_repository_version());

    assert_eq!(
        PackageResolver::new(&state)
            .resolve(vec!["removed-tool".into()])
            .no_match,
        vec!["removed-tool"]
    );
}

#[test]
fn local_deb_resolves_only_its_own_version() {
    let mut state = state("amd64", &["amd64"]);
    add(&mut state, "foo", "1", "amd64");
    add(&mut state, "foo", "2", "amd64");

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("foo_9_amd64.deb");
    std::fs::write(
        &path,
        crate::deb::test_util::build_deb(
            "Package: foo\nVersion: 9\nArchitecture: amd64\nDescription: local\n",
        ),
    )
    .unwrap();
    state.insert_deb(&path).unwrap();

    let by_name = PackageResolver::new(&state).resolve(vec!["foo".into()]);
    assert_eq!(by_name.resolved.len(), 1);
    assert!(
        by_name.resolved[0]
            .versions
            .iter()
            .all(|version| version.version() != Some("9") && !version.is_local_only())
    );

    let resolution =
        PackageResolver::new(&state).resolve(vec![path.to_string_lossy().into_owned()]);
    assert_eq!(resolution.resolved.len(), 1);
    let versions = &resolution.resolved[0].versions;
    assert_eq!(versions.len(), 1, "only the .deb's version is selected");
    assert_eq!(versions[0].version(), Some("9"));
}

#[test]
fn state_cache_roundtrips() {
    let mut state = state("amd64", &["amd64", "i386"]);
    add(&mut state, "foo", "1", "amd64");
    add(&mut state, "foo", "2", "i386");
    add(&mut state, "foo", "3", "all");

    let mut data = AptStateData {
        groups: IndexMap::new(),
        native_arch: Arch::new("amd64"),
        architectures: vec![Arch::new("amd64"), Arch::new("i386")],
        files: Vec::new(),
    };
    add_index(
        &mut data,
        &Arch::new("amd64"),
        vec![
            control("foo", "1", "amd64", "a"),
            control("foo", "2", "i386", "b"),
            control("foo", "3", "all", "c"),
        ],
        vec![
            source("amd64", "stable"),
            source("i386", "stable"),
            source("amd64", "stable"),
        ],
    );

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("oma-aptstate.bincode");
    save_state_cache(path.to_str().unwrap(), &data).unwrap();

    let archive = StateCache::open(path.to_str().unwrap()).unwrap();
    let loaded = AptState::from_cache(
        archive,
        Arch::new("amd64"),
        vec![Arch::new("amd64"), Arch::new("i386")],
        PathBuf::new(),
        Vec::new(),
    );
    assert_eq!(loaded.groups.len(), 1);
    assert_eq!(loaded.groups["foo"].len(), 2);
    assert_eq!(
        loaded.groups["foo"].keys().cloned().collect::<Vec<_>>(),
        vec![Arch::new("amd64"), Arch::new("i386")]
    );
    assert_eq!(loaded.versions_of("foo", &Arch::new("amd64")).len(), 2);
}

#[test]
fn local_deb_merges_with_mapped_index_version() {
    let mut data = AptStateData {
        groups: IndexMap::new(),
        native_arch: Arch::new("amd64"),
        architectures: vec![Arch::new("amd64")],
        files: Vec::new(),
    };
    add_index(
        &mut data,
        &Arch::new("amd64"),
        vec![control("foo", "1", "amd64", "test")],
        vec![source("amd64", "stable")],
    );

    let dir = tempfile::tempdir().unwrap();
    let state_path = dir.path().join("oma-aptstate.bincode");
    save_state_cache(state_path.to_str().unwrap(), &data).unwrap();
    let archive = StateCache::open(state_path.to_str().unwrap()).unwrap();
    let mut state = AptState::from_cache(
        archive,
        Arch::new("amd64"),
        vec![Arch::new("amd64")],
        PathBuf::new(),
        Vec::new(),
    );

    let deb_path = dir.path().join("foo_1_amd64.deb");
    std::fs::write(
        &deb_path,
        crate::deb::test_util::build_deb(
            "Package: foo\nVersion: 1\nArchitecture: amd64\nDescription: test\n",
        ),
    )
    .unwrap();
    state.insert_deb(&deb_path).unwrap();

    let package = state.package("foo", &Arch::new("amd64")).unwrap();
    assert_eq!(package.versions().len(), 1);
    let sources = &package.versions()[0].sources;
    assert!(sources.iter().any(Source::is_repository));
    assert!(sources.iter().any(Source::is_local_deb));

    let resolution =
        PackageResolver::new(&state).resolve(vec![deb_path.to_string_lossy().into_owned()]);
    assert_eq!(resolution.resolved.len(), 1);
    assert!(resolution.resolved[0].local);
}

#[test]
fn missing_status_file_is_an_error() {
    let mut state = state("amd64", &["amd64"]);
    state.status_path = std::path::PathBuf::from("/nonexistent/oma-status");
    assert!(state.merge_status().is_err());
}

#[test]
fn malformed_status_paragraph_is_an_error() {
    let mut state = state("amd64", &["amd64"]);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("status");
    std::fs::write(
        &path,
        b"Package: foo\nVersion: 1\nArchitecture: amd64\nStatus: install ok installed\n\nnot a field\n\n",
    )
    .unwrap();
    state.status_path = path;
    assert!(state.merge_status().is_err());
}

#[test]
fn local_deb_keeps_its_control_when_the_repo_has_the_same_version() {
    let mut state = state("amd64", &["amd64"]);
    add(&mut state, "foo", "1", "amd64");

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("foo_1_amd64.deb");
    std::fs::write(
        &path,
        crate::deb::test_util::build_deb(
            "Package: foo\nVersion: 1\nArchitecture: amd64\nDescription: local control\n",
        ),
    )
    .unwrap();
    state.insert_deb(&path).unwrap();

    let package = state.package("foo", &Arch::new("amd64")).unwrap();
    assert_eq!(
        package.versions().len(),
        2,
        "the local record stays separate from the indexed one"
    );
    assert_eq!(
        package.version_count(),
        1,
        "both records represent the same version identity"
    );

    let resolution =
        PackageResolver::new(&state).resolve(vec![path.to_string_lossy().into_owned()]);
    let versions = &resolution.resolved[0].versions;
    assert_eq!(versions.len(), 1);
    assert_eq!(
        versions[0].control.description.as_deref(),
        Some("local control")
    );
    assert!(versions[0].sources.iter().all(Source::is_local_deb));

    // Mixing a path with a name in one invocation: the name query must see
    // the repository record only, never the inserted local one.
    let mixed = PackageResolver::new(&state)
        .resolve(vec!["foo".into(), path.to_string_lossy().into_owned()]);
    assert_eq!(mixed.resolved.len(), 2);
    let repo = &mixed.resolved[0];
    assert_eq!(repo.versions.len(), 1);
    assert!(
        repo.versions[0]
            .sources
            .iter()
            .all(|source| !source.is_local_deb())
    );
    assert_eq!(
        repo.versions[0].control.description.as_deref(),
        Some("test")
    );
    assert!(
        mixed.resolved[1]
            .versions
            .iter()
            .all(|version| version.is_local_only())
    );
}

#[test]
fn identical_local_and_index_records_share_one_version() {
    let mut state = state("amd64", &["amd64"]);
    add(&mut state, "foo", "1", "amd64");

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("foo_1_amd64.deb");
    std::fs::write(
        &path,
        crate::deb::test_util::build_deb(
            "Package: foo\nVersion: 1\nArchitecture: amd64\nDescription: test\n",
        ),
    )
    .unwrap();
    state.insert_deb(&path).unwrap();

    let package = state.package("foo", &Arch::new("amd64")).unwrap();
    assert_eq!(package.versions().len(), 1);
    let sources = &package.versions()[0].sources;
    assert!(sources.iter().any(Source::is_repository));
    assert!(sources.iter().any(Source::is_local_deb));
    assert_eq!(package.version_count(), 1);

    // A normal package query still sees the indexed version.
    let by_name = PackageResolver::new(&state).resolve(vec!["foo".into()]);
    assert_eq!(by_name.resolved.len(), 1);
    assert_eq!(by_name.resolved[0].versions[0].sources.len(), 2);

    // The path query finds the local file inside that shared record.
    let by_path = PackageResolver::new(&state).resolve(vec![path.to_string_lossy().into_owned()]);
    assert_eq!(by_path.resolved.len(), 1);
    assert!(by_path.resolved[0].local);
}

#[test]
fn repository_records_with_same_version_but_different_control_stay_separate() {
    let mut state = state("amd64", &["amd64"]);
    add(&mut state, "foo", "1", "amd64");
    add_pair(
        &mut state,
        control("foo", "1", "amd64", "other"),
        source("amd64", "preview"),
    );

    let package = state.package("foo", &Arch::new("amd64")).unwrap();
    assert_eq!(package.versions().len(), 2);
    assert_eq!(package.version_count(), 1);
}

#[test]
fn distinct_local_debs_with_the_same_identity_stay_separate() {
    let mut state = state("amd64", &["amd64"]);

    let dir = tempfile::tempdir().unwrap();
    let one = dir.path().join("foo_1_amd64.deb");
    let two = dir.path().join("foo_1_amd64-copy.deb");
    std::fs::write(
        &one,
        crate::deb::test_util::build_deb(
            "Package: foo\nVersion: 1\nArchitecture: amd64\nDescription: first local\n",
        ),
    )
    .unwrap();
    std::fs::write(
        &two,
        crate::deb::test_util::build_deb(
            "Package: foo\nVersion: 1\nArchitecture: amd64\nDescription: second local\n",
        ),
    )
    .unwrap();
    state.insert_deb(&one).unwrap();
    state.insert_deb(&two).unwrap();

    for (path, description) in [(&one, "first local"), (&two, "second local")] {
        let resolution =
            PackageResolver::new(&state).resolve(vec![path.to_string_lossy().into_owned()]);
        let versions = &resolution.resolved[0].versions;
        assert_eq!(versions.len(), 1);
        assert_eq!(
            versions[0].control.description.as_deref(),
            Some(description)
        );
    }
}

#[test]
fn local_deb_does_not_shadow_an_indexed_architecture() {
    let mut state = state("amd64", &["amd64", "i386"]);
    add(&mut state, "foo", "1", "i386");

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("foo_2_amd64.deb");
    std::fs::write(
        &path,
        crate::deb::test_util::build_deb(
            "Package: foo\nVersion: 2\nArchitecture: amd64\nDescription: local native\n",
        ),
    )
    .unwrap();
    state.insert_deb(&path).unwrap();

    // The local native record is not an indexed native package: a plain query
    // falls back to the indexed i386 package instead of selecting it.
    let plain = PackageResolver::new(&state).resolve(vec!["foo".into()]);
    assert_eq!(plain.resolved.len(), 1);
    assert_eq!(plain.resolved[0].key.arch.as_str(), "i386");
    assert_eq!(plain.resolved[0].versions[0].version(), Some("1"));
    assert!(
        plain.resolved[0]
            .versions
            .iter()
            .all(|version| !version.is_local_only())
    );

    // An explicit native query must not match the local-only native arch.
    assert_eq!(
        PackageResolver::new(&state)
            .resolve(vec!["foo:native".into()])
            .no_match,
        vec!["foo:native"]
    );
}

#[test]
fn repository_suite_named_local_deb_is_still_a_repository() {
    let mut state = state("amd64", &["amd64"]);
    add_pair(
        &mut state,
        control("foo", "1", "amd64", "from a suite named local-deb"),
        source("amd64", "local-deb"),
    );

    let resolution = PackageResolver::new(&state).resolve(vec!["foo".into()]);
    assert_eq!(resolution.resolved.len(), 1);
    let versions = &resolution.resolved[0].versions;
    assert_eq!(versions.len(), 1);
    assert!(!versions[0].is_local_only());
    assert_eq!(versions[0].sources[0].kind, SourceKind::Repository);
}
