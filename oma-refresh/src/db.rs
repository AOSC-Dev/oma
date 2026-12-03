use std::{
    borrow::Cow,
    fs::DirEntry,
    path::{Path, PathBuf},
    sync::Arc,
};

use ahash::{AHashMap, HashSet, HashSetExt};
use aho_corasick::BuildError;
use bon::Builder;
use jiff::Timestamp;

use flume::Sender;
use oma_apt_pkg::AptConfig;
use oma_apt_sources_lists::SourcesListError;
use oma_fetch::{
    CompressType, DownloadEntry, DownloadManager, DownloadSource, DownloadSourceType,
    checksum::{Checksum, ChecksumError},
    download::{BuilderError, SuccessSummary},
    mirror::{MirrorCandidate, MirrorList, MirrorTarget, MirrorTransport, TargetKind},
    reqwest::{
        Response,
        header::{CONTENT_LENGTH, HeaderValue},
    },
};

use oma_fetch::{SingleDownloadError, Summary};
#[cfg(feature = "aosc")]
use oma_topics::TopicManager;

#[cfg(feature = "aosc")]
use oma_fetch::reqwest::StatusCode;

use oma_logger::{debug, warn};
use oma_utils::{GetLockError, get_file_lock};
use reqwest_middleware::ClientWithMiddleware;
use serde::{Deserialize, Serialize};
use url::Url;

use oma_apt_pkg::apt_sources::{SourceLookup, scan_sources_list_paths};
use oma_repo_verify::PolicyPaths;

use crate::sourceslist::{MirrorSource, MirrorSources};
use crate::{
    config::{ChecksumDownloadEntry, IndexTargetConfig},
    inrelease::{
        ChecksumItem, InReleaseChecksum, InReleaseError, Release, file_is_compress,
        split_ext_and_filename, verify_inrelease,
    },
    sourceslist::{OmaSourceEntry, OmaSourceEntryFrom},
    util::url_to_list_filename,
};

#[derive(Debug, thiserror::Error)]
pub enum RefreshError {
    #[error("Failed to create tokio runtime")]
    CreateTokioRuntime(std::io::Error),
    #[error("Invalid URL: {0}")]
    InvalidUrl(String),
    #[error("Scan sources.list failed: {0}")]
    ScanSourceError(SourcesListError),
    #[error("Unsupported Protocol: {0}")]
    UnsupportedProtocol(String),
    #[error(transparent)]
    Mirror(#[from] oma_fetch::mirror::MirrorError),
    #[error("Mirror list for {0} could not be loaded")]
    MirrorListNotLoaded(String),
    #[error("Release.gpg for {0} could not be fetched")]
    ReleaseSignatureMissing(String),
    #[error("Failed to download some metadata")]
    DownloadFailed(Option<SingleDownloadError>),
    #[cfg(feature = "aosc")]
    #[error(transparent)]
    TopicsError(#[from] oma_topics::OmaTopicsError),
    #[error("Failed to download InRelease from URL {0}: Remote file not found (HTTP 404).")]
    NoInReleaseFile(String),
    #[error(transparent)]
    JoinError(#[from] tokio::task::JoinError),
    #[error(transparent)]
    ChecksumError(#[from] ChecksumError),
    #[error("Failed to operate dir or file {0}: {1}")]
    FailedToOperateDirOrFile(String, tokio::io::Error),
    #[error("Failed to parse InRelease file: {0}")]
    InReleaseParseError(PathBuf, InReleaseError),
    #[error("Failed to read download dir: {0}")]
    ReadDownloadDir(String, std::io::Error),
    #[error(transparent)]
    AhoCorasickBuilder(#[from] BuildError),
    #[error("stream_replace_all failed")]
    ReplaceAll(std::io::Error),
    #[error(transparent)]
    SetLock(GetLockError),
    #[error("duplicate components")]
    DuplicateComponents(Box<str>, String),
    #[error("sources.list is empty")]
    SourceListsEmpty,
    #[error("Failed to operate file: {0}")]
    OperateFile(PathBuf, std::io::Error),
    #[error("thread count is not illegal: {0}")]
    WrongThreadCount(usize),
    #[error("Failed to build download manager")]
    DownloadManagerBuilderError(BuilderError),
    #[error("No metadata file to download")]
    NoMetadataToDownload,
}

type Result<T> = std::result::Result<T, RefreshError>;

#[derive(Builder)]
pub struct OmaRefresh {
    source: PathBuf,
    #[builder(default = 4)]
    threads: usize,
    arch: String,
    download_dir: PathBuf,
    client: ClientWithMiddleware,
    #[cfg(feature = "aosc")]
    refresh_topics: bool,
    #[cfg(feature = "aosc")]
    topic_msg: Cow<'static, str>,
    sources_lists_paths: Option<Vec<PathBuf>>,
    /// Signature policy files; defaults to the non-Termux layout below `source`.
    policy_paths: Option<PolicyPaths>,
    /// An externally-supplied APT configuration, shared via [`Arc`]. When
    /// omitted, a fresh one is built from the system defaults inside
    /// [`OmaRefresh`].
    apt_config: Option<Arc<AptConfig>>,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Event {
    DownloadEvent(oma_fetch::Event),
    ScanningTopic,
    ClosingTopic(String),
    TopicNotInMirror { topic: String, mirror: String },
    RunInvokeScript,
    SourceListFileNotSupport { path: PathBuf },
    Done,
}

impl OmaRefresh {
    pub fn start(
        mut self,
        mut callback: impl FnMut(Event) + 'static,
    ) -> Result<Vec<SuccessSummary>> {
        if self.threads == 0 || self.threads > 255 {
            return Err(RefreshError::WrongThreadCount(self.threads));
        }

        let apt_cfg = self.init_apt_config();

        let ignores = crate::sourceslist::ignores(&apt_cfg);

        let paths: Vec<PathBuf> = if let Some(ref p) = self.sources_lists_paths {
            p.clone()
        } else {
            let list_file =
                PathBuf::from(apt_cfg.get_file("Dir::Etc::sourcelist", "etc/apt/sources.list"));
            let list_dir =
                PathBuf::from(apt_cfg.get_dir("Dir::Etc::sourceparts", "etc/apt/sources.list.d"));

            debug!("sources.list is: {}", list_file.display());
            debug!("sources.list.d is: {}", list_dir.display());

            scan_sources_list_paths(&list_file, &list_dir)
        };

        let source_lookup = SourceLookup::from_paths(&paths, |path| {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if ignores.iter().any(|re| re.is_match(name).unwrap_or(false)) {
                return;
            }
            callback(Event::SourceListFileNotSupport {
                path: path.to_path_buf(),
            });
        });

        let sourcelist: Vec<OmaSourceEntry> = source_lookup
            .entries()
            .iter()
            .map(|entry| OmaSourceEntry::new(entry.clone(), Arc::from(self.arch.as_str())))
            .collect();

        if !self.download_dir.is_dir() {
            std::fs::create_dir_all(&self.download_dir).map_err(|e| {
                RefreshError::FailedToOperateDirOrFile(self.download_dir.display().to_string(), e)
            })?;
        }

        // Create `apt update` file lock
        let _fd = get_file_lock(&self.download_dir.join("lock")).map_err(RefreshError::SetLock)?;

        detect_duplicate_repositories(&sourcelist)?;

        let mut download_list = HashSet::new();

        let self_arc = Arc::new(self);
        let sc = self_arc.clone();

        let (tx, rx) = flume::unbounded::<Event>();

        let _async_rt_keep_alive;
        let async_rt_handle = if let Ok(h) = tokio::runtime::Handle::try_current() {
            h
        } else {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .map_err(RefreshError::CreateTokioRuntime)?;
            let h = rt.handle().clone();
            _async_rt_keep_alive = Some(rt);
            h
        };

        let mirror_sources = MirrorSources::from_sourcelist(&sourcelist)?;
        let (mut mirror_sources, not_found) =
            run_task_with_pump(&async_rt_handle, &rx, &mut callback, async move {
                sc.download_releases(mirror_sources, tx).await
            })?;

        self_arc.refresh_topics(not_found, &mut mirror_sources, &mut callback)?;

        download_list.extend(
            mirror_sources
                .0
                .iter()
                .flat_map(|x| x.file_name().map(|s| s.to_string())),
        );

        let (tasks, total, optional_index_files) =
            self_arc.collect_all_release_entry(&apt_cfg, mirror_sources)?;

        debug!("oma will download source metadata: {tasks:#?}");

        if tasks.is_empty() {
            return Err(RefreshError::NoMetadataToDownload);
        }

        for i in &tasks {
            download_list.insert(i.filename.clone());
        }

        // 退出 topic / 移除源时，列表状态的变化可能只是清理掉失效的列表文件
        // （不涉及任何下载）。记录是否真的删了文件，供下面的 success invoke
        // 判断使用——否则下游（如 amo 的搜索索引）永远不会得知源集合变了。
        let removed_unused =
            remove_unused_db(&self_arc.download_dir, download_list).unwrap_or(false);

        let sc2 = self_arc.clone();
        let (tx, rx) = flume::unbounded::<Event>();
        let res = run_task_with_pump(&async_rt_handle, &rx, &mut callback, async move {
            sc2.download_release_data(tx, tasks, total, optional_index_files)
                .await
        })?;

        // 有元数据更新、或清理了失效的列表文件（如退出 topic），
        // 才执行 success invoke；否则列表状态虽然变了，下游缓存
        // （如 amo 的搜索索引）却收不到失效通知。
        let should_run_invoke = res.has_wrote() || removed_unused;

        if should_run_invoke {
            callback(Event::RunInvokeScript);
            self_arc.run_success_post_invoke(&apt_cfg);
        }

        callback(Event::Done);

        Ok(res.success)
    }

    fn policy_paths(&self) -> Cow<'_, PolicyPaths> {
        match &self.policy_paths {
            Some(paths) => Cow::Borrowed(paths),
            None => Cow::Owned(PolicyPaths::for_rootfs(&self.source)),
        }
    }

    fn init_apt_config(&mut self) -> AptConfig {
        // 调用方传入的 Arc 配置在需要写入（Dir、压缩顺序）时按写时复制 clone
        // 一份，调用方本身无需深拷贝；未传入时新建一份并初始化默认值与系统配置。
        let mut cfg = match self.apt_config.take() {
            Some(arc) => Arc::unwrap_or_clone(arc),
            None => {
                let mut cfg = AptConfig::new();
                cfg.init_defaults()
                    .expect("failed to initialize APT configuration");
                let _ = cfg.load_system();
                cfg
            }
        };

        cfg.set("Dir", &self.source.to_string_lossy());

        // AOSC 仓库默认优先 zst；非 aosc 构建沿用系统配置，不强加默认顺序。
        #[cfg(feature = "aosc")]
        {
            let has_order = cfg
                .keys_under("Acquire::CompressionTypes::Order")
                .next()
                .is_some();
            if !has_order {
                for c in crate::config::DECODABLE_COMPRESSION_FORMATS {
                    cfg.set_list("Acquire::CompressionTypes::Order", c);
                }
            }
        }

        cfg
    }

    async fn download_release_data(
        &self,
        tx: Sender<Event>,
        tasks: Vec<DownloadEntry>,
        total: u64,
        optional_index_files: HashSet<String>,
    ) -> Result<Summary> {
        let dm = DownloadManager::builder()
            .client(self.client.clone())
            .download_list(tasks.into())
            .threads(self.threads)
            .total_size(total)
            .build();

        let optional_index_files = Arc::new(optional_index_files);
        let optional_files_ref = optional_index_files.clone();

        let res = dm
            .start_download(move |event| {
                let tx = tx.clone();
                let optional_files_ref = optional_files_ref.clone();
                async move {
                    let mut optional = false;

                    if let oma_fetch::Event::Failed { file_name, .. } = &event
                        && optional_files_ref.contains(file_name)
                    {
                        optional = true;
                    }

                    if !optional {
                        let _ = tx.send_async(Event::DownloadEvent(event)).await;
                    }
                }
            })
            .await
            .map_err(RefreshError::DownloadManagerBuilderError)?;

        let mut raise_err = false;

        for fail in &res.failed {
            if optional_index_files.contains(fail) {
                debug!("Failed to download optional metadata file {fail}, ignoring.");
            } else {
                raise_err = true;
            }
        }

        if raise_err {
            return Err(RefreshError::DownloadFailed(None));
        }

        Ok(res)
    }

    fn run_success_post_invoke(&self, cfg: &AptConfig) {
        // 本 crate 的配置解析器把列表项存为 `KEY::{item}`（见
        // `config_parser::handle_list_value`），不是 apt 的 `KEY#N` 约定，
        // 因此要像 `sourceslist::ignores` 一样用 `keys_under` + `get(KEY::{k})`
        // 读取，否则永远取不到任何命令。
        let cmds: Vec<String> = cfg
            .keys_under("APT::Update::Post-Invoke-Success")
            .map(|k| cfg.get(&format!("APT::Update::Post-Invoke-Success::{k}"), ""))
            .filter(|s| !s.is_empty())
            .collect();

        for cmd in &cmds {
            use std::process::Command;

            debug!("Running post-invoke script: {cmd}");
            let output = Command::new("sh").arg("-c").arg(cmd).output();

            match output {
                Ok(output) => {
                    if !output.status.success() {
                        warn!(
                            "Command {cmd} returned non-zero exit code: {}",
                            output.status.code().unwrap_or(1)
                        );
                        continue;
                    }
                    debug!("Command {cmd} completed successfully.");
                }
                Err(e) => {
                    warn!("Command {cmd} exited with error: {e}");
                }
            }
        }
    }

    async fn download_releases(
        &self,
        mut mirror_sources: MirrorSources,
        sender: Sender<Event>,
    ) -> Result<(MirrorSources, Vec<Url>)> {
        #[cfg(feature = "aosc")]
        let mut not_found = vec![];

        #[cfg(not(feature = "aosc"))]
        let not_found = vec![];

        // Load each mirror list once per refresh and attach it to every source
        // group sharing that list. Release and index downloads then resolve
        // their own per-file targets from it.
        let mut loaded_lists: AHashMap<String, Arc<MirrorList>> = AHashMap::new();
        for source in &mirror_sources.0 {
            if !source.is_mirror() {
                continue;
            }

            let uri = source.url().to_string();
            let list = match loaded_lists.get(&uri) {
                Some(list) => list.clone(),
                None => {
                    let list = Arc::new(MirrorList::load(&uri, &self.client).await?);
                    loaded_lists.insert(uri, list.clone());
                    list
                }
            };

            source.set_mirror_list(list);
        }

        let results = mirror_sources
            .fetch_all_release(
                self.client.clone(),
                Arc::from(self.download_dir.as_ref()),
                self.threads,
                sender.clone(),
            )
            .await;

        debug!("download_releases returned: {:?}", results);

        #[cfg(feature = "aosc")]
        for result in results {
            if let Err(e) = result {
                match e {
                    RefreshError::DownloadFailed(Some(
                        SingleDownloadError::ReqwestMiddlewareError { source },
                    )) if source
                        .status()
                        .map(|x| x == StatusCode::NOT_FOUND)
                        .unwrap_or(false)
                        && self.refresh_topics =>
                    {
                        let url = source.url().map(|x| x.to_owned());
                        not_found.push(url.unwrap());
                    }
                    _ => return Err(e),
                }
            }
        }

        #[cfg(not(feature = "aosc"))]
        results.into_iter().collect::<Result<Vec<_>>>()?;

        Ok((mirror_sources, not_found))
    }

    #[cfg(feature = "aosc")]
    fn refresh_topics(
        &self,
        not_found: Vec<url::Url>,
        sources: &mut MirrorSources,
        callback: &mut (impl FnMut(Event) + 'static),
    ) -> Result<()> {
        use std::cell::RefCell;

        if !self.refresh_topics || not_found.is_empty() {
            return Ok(());
        }

        let mut tm = TopicManager::new(
            self.client.clone(),
            &self.source,
            self.arch.to_string(),
            false,
        )?;

        tm.refresh()?;
        let removed_suites = tm.remove_closed_topics()?;

        debug!("Removed suites: {:?}", removed_suites);

        for url in not_found {
            let suite = url
                .path_segments()
                .and_then(|mut x| x.nth_back(1).map(|x| x.to_string()))
                .ok_or_else(|| RefreshError::InvalidUrl(url.to_string()))?;

            if !removed_suites.contains(&suite)
                && !tm.enabled_topics().iter().any(|x| x.name == suite)
            {
                return Err(RefreshError::NoInReleaseFile(url.to_string()));
            }

            let pos = sources.0.iter().position(|x| x.suite() == suite).unwrap();
            sources.0.remove(pos);

            callback(Event::ClosingTopic(suite));
        }

        tm.write_enabled(false)?;

        let cb_cell = RefCell::new(&mut *callback);

        tm.write_sources_list(&self.topic_msg, false, |topic, mirror| {
            let mut cb = cb_cell.borrow_mut();
            cb(Event::TopicNotInMirror { topic, mirror });
        })?;

        callback(Event::DownloadEvent(oma_fetch::Event::ProgressDone(1)));

        Ok(())
    }

    #[cfg(not(feature = "aosc"))]
    fn refresh_topics(
        &self,
        _not_found: Vec<url::Url>,
        _sources: &mut MirrorSources,
        _callback: &mut (impl FnMut(Event) + 'static),
    ) -> Result<()> {
        Ok(())
    }

    fn collect_all_release_entry(
        &self,
        apt_cfg: &AptConfig,
        mirror_sources: MirrorSources,
    ) -> Result<(Vec<DownloadEntry>, u64, HashSet<String>)> {
        let mut total = 0;
        let mut tasks = vec![];

        let index_target_config = IndexTargetConfig::new_from_apt_config(apt_cfg, &self.arch);

        let dpkg_arch = dpkg_arch_path(apt_cfg);

        let archs_from_file = std::fs::read_to_string(&dpkg_arch)
            .ok()
            .map(|file| file.lines().map(|x| x.to_string()).collect::<Vec<_>>())
            .filter(|res| !res.is_empty());

        let mut flat_repo_no_release = vec![];
        let mut optional_index_files = HashSet::with_hasher(ahash::RandomState::new());

        for m in &mirror_sources.0 {
            if m.file_name().is_none() {
                flat_repo_no_release.push(m);
            }
        }
        for i in flat_repo_no_release {
            collect_flat_repo_no_release(i, &self.download_dir, &mut tasks)?;
        }

        for m in &mirror_sources.0 {
            let Some(file_name) = m.file_name() else {
                continue;
            };
            let inrelease_path = self.download_dir.join(file_name);
            let mut handle = HashSet::with_hasher(ahash::RandomState::new());

            let inrelease = std::fs::read_to_string(&inrelease_path).map_err(|e| {
                RefreshError::FailedToOperateDirOrFile(inrelease_path.display().to_string(), e)
            })?;

            let policy_paths = self.policy_paths();

            let inrelease = verify_inrelease(
                &inrelease,
                m.signed_by(),
                &self.source,
                &policy_paths,
                &inrelease_path,
                m.trusted(),
            )
            .map_err(|e| RefreshError::InReleaseParseError(inrelease_path.clone(), e))?;

            let release: Release = inrelease
                .parse()
                .map_err(|e| RefreshError::InReleaseParseError(inrelease_path.clone(), e))?;

            if !m.is_flat() {
                let now = Timestamp::now();
                release
                    .check_date(&now)
                    .map_err(|e| RefreshError::InReleaseParseError(inrelease_path.clone(), e))?;
                release
                    .check_valid_until(&now)
                    .map_err(|e| RefreshError::InReleaseParseError(inrelease_path.clone(), e))?;
            }

            let checksums = &release
                .get_or_try_init_checksum_type_and_list()
                .map_err(|e| RefreshError::InReleaseParseError(inrelease_path.clone(), e))?
                .1;

            // 仓库在 `Architectures:` 字段中声明的架构；若字段缺失则视为支持全部架构。
            let supported_archs = release.supported_architectures();

            let arch_from_local_configure = if let Some(ref f) = archs_from_file {
                f.iter().map(|x| x.as_str()).collect::<Vec<_>>()
            } else {
                vec![self.arch.as_str()]
            };

            for ose in &m.sources {
                let archs = if let Some(archs) = ose.archs()
                    && !archs.is_empty()
                {
                    let archs = archs.iter().map(|x| x.as_str()).collect::<Vec<_>>();
                    if arch_from_local_configure.iter().all(|x| !archs.contains(x))
                        && !archs.contains(&"all")
                        && !archs.contains(&"any")
                    {
                        warn!(
                            "Mirror {} does not contain architectures enabled in local configuration...",
                            ose.url()
                        );
                    }
                    archs
                } else {
                    arch_from_local_configure.clone()
                };

                let download_list = index_target_config.get_download_list(
                    ose.suite(),
                    checksums,
                    ose.is_source(),
                    ose.is_flat(),
                    archs,
                    ose.components(),
                    supported_archs.as_deref(),
                )?;
                get_all_need_db_from_config(download_list, &mut total, checksums, &mut handle);
            }

            for c in &handle {
                collect_download_task(
                    c,
                    m,
                    &self.download_dir,
                    &mut tasks,
                    &release,
                    &mut optional_index_files,
                )?;
            }
        }

        Ok((tasks, total, optional_index_files))
    }
}

pub fn content_length(resp: &Response) -> u64 {
    let content_length = resp
        .headers()
        .get(CONTENT_LENGTH)
        .map(Cow::Borrowed)
        .unwrap_or(Cow::Owned(HeaderValue::from(0)));

    content_length
        .to_str()
        .ok()
        .and_then(|x| x.parse::<u64>().ok())
        .unwrap_or_default()
}

fn detect_duplicate_repositories(sourcelist: &[OmaSourceEntry]) -> Result<()> {
    let mut map = AHashMap::new();

    for i in sourcelist {
        if !map.contains_key(&(i.url(), i.suite())) {
            map.insert((i.url(), i.suite()), vec![i]);
        } else {
            map.get_mut(&(i.url(), i.suite())).unwrap().push(i);
        }
    }

    // 查看源配置中是否有重复的源
    // 重复的源的定义：源地址相同 源类型相同 源 component 有重复项
    // 比如：
    // deb https://mirrors.bfsu.edu.cn/anthon/debs stable main
    // deb https://mirrors.bfsu.edu.cn/anthon/debs stable main contrib
    // 重复的项为：deb https://mirrors.bfsu.edu.cn/anthon/debs stable main
    for ose_list in map.values() {
        let mut no_dups_components = HashSet::with_hasher(ahash::RandomState::new());

        for ose in ose_list {
            for c in ose.components() {
                if !no_dups_components.contains(&(c, ose.is_source())) {
                    no_dups_components.insert((c, ose.is_source()));
                } else {
                    return Err(RefreshError::DuplicateComponents(
                        ose.url().into(),
                        c.to_string(),
                    ));
                }
            }
        }
    }

    Ok(())
}

fn get_all_need_db_from_config(
    filter_checksums: Vec<ChecksumDownloadEntry>,
    total: &mut u64,
    checksums: &[ChecksumItem],
    handle: &mut HashSet<ChecksumDownloadEntry>,
) {
    for i in filter_checksums {
        if handle.contains(&i) {
            continue;
        }

        // Only the preferred (first) compression variant will actually be
        // downloaded; the rest are fallbacks tried on failure. Count only its
        // size toward the total so the progress bar reflects the expected
        // download size.
        let item = &i.items[0];

        if i.keep_compress {
            *total += item.size;
        } else {
            let size = if file_is_compress(&item.name) {
                let (_, name_without_compress) = split_ext_and_filename(&item.name);

                checksums
                    .iter()
                    .find_map(|x| {
                        if x.name == name_without_compress {
                            Some(x.size)
                        } else {
                            None
                        }
                    })
                    .unwrap_or(item.size)
            } else {
                item.size
            };

            *total += size;
        }

        handle.insert(i);
    }
}

/// Remove lists files no longer produced by any configured source (e.g.
/// after opting out of a topic), returning whether anything was removed.
fn remove_unused_db(download_dir: &Path, download_list: HashSet<String>) -> Result<bool> {
    let download_dir = std::fs::read_dir(download_dir)
        .map_err(|e| RefreshError::ReadDownloadDir(download_dir.display().to_string(), e))?;

    fn should_keep(entry: &DirEntry, download_list: &HashSet<String>) -> bool {
        if let Some(s) = entry.file_name().to_str() {
            download_list.contains(s)
        } else {
            download_list.contains(&entry.file_name().to_string_lossy().into_owned())
        }
    }

    let mut removed = false;
    for x in download_dir {
        if let Ok(x) = x
            && x.path().is_file()
            && !should_keep(&x, &download_list)
            && x.file_name() != "lock"
        {
            debug!("Removing {:?}", x.file_name());
            if let Err(e) = std::fs::remove_file(x.path()) {
                debug!("Failed to remove file {:?}: {e}", x.file_name());
            } else {
                removed = true;
            }
        }
    }

    Ok(removed)
}

fn collect_flat_repo_no_release(
    mirror_source: &MirrorSource,
    download_dir: &Path,
    tasks: &mut Vec<DownloadEntry>,
) -> Result<()> {
    let msg = mirror_source.get_human_download_message(Some("Packages"))?;

    let dist_url = mirror_source.dist_path();
    let download_url = format!("{dist_url}/Packages");
    let file_path = format!("{dist_url}Packages");

    let mut sources = vec![];

    if let Some(list) = mirror_source.mirror_list() {
        let target = MirrorTarget {
            kind: TargetKind::Index,
            ..Default::default()
        };

        for candidate in list.resolve(mirror_source.url(), &download_url, &target)? {
            sources.push(mirror_download_source(
                candidate,
                mirror_source.is_flat(),
                CompressType::None,
            ));
        }
    } else {
        let from = match mirror_source.from()? {
            OmaSourceEntryFrom::Http => DownloadSourceType::Http,
            OmaSourceEntryFrom::Local => DownloadSourceType::Local(mirror_source.is_flat()),
        };

        sources.push(DownloadSource {
            url: download_url.clone(),
            source_type: from,
            file_type: CompressType::None,
        });
    }

    let task = DownloadEntry::builder()
        .source(sources)
        .filename(url_to_list_filename(&file_path)?)
        .dir(download_dir.to_path_buf())
        .allow_resume(false)
        .preserve_source_order(mirror_source.is_mirror())
        .msg(msg.into())
        .build();

    tasks.push(task);

    Ok(())
}

fn collect_download_task(
    c: &ChecksumDownloadEntry,
    mirror_source: &MirrorSource,
    download_dir: &Path,
    tasks: &mut Vec<DownloadEntry>,
    release: &Release,
    optional_set: &mut HashSet<String>,
) -> Result<()> {
    // The preferred (first) compression variant drives the message, filename,
    // checksum and primary file type; the remaining variants are fallbacks
    // tried in order if the preferred one is unavailable.
    let item = &c.items[0];

    let file_type = &c.msg;

    let msg = mirror_source.get_human_download_message(Some(file_type))?;

    let local_as_symlink = mirror_source.is_flat()
        && (!file_is_compress(&item.name) || (file_is_compress(&item.name) && c.keep_compress));

    let not_compress_filename_before = if file_is_compress(&item.name) {
        Cow::Owned(split_ext_and_filename(&item.name).1)
    } else {
        Cow::Borrowed(&item.name)
    };

    let checksum = if c.keep_compress {
        Some(&item.checksum)
    } else {
        release
            .checksum_type_and_list()
            .1
            .iter()
            .find(|x| x.name == *not_compress_filename_before)
            .as_ref()
            .map(|c| &c.checksum)
    };

    // Build one source per compression variant, ordered best-first. The
    // download manager tries the sources in order and falls back to the next
    // one on failure (e.g. HTTP 404), matching apt's
    // `Acquire::CompressionTypes::Order` behavior. Each source carries its own
    // `file_type` so the correct decompressor is used for whichever variant
    // actually succeeds.
    //
    // When `keep_compress` is set the stored filename embeds the compression
    // extension and the checksum is that of the compressed file, so a
    // transparent fallback to a different compression format is impossible;
    // in that case only the preferred variant is tried.
    let variants: &[ChecksumItem] = if c.keep_compress {
        &c.items[..1]
    } else {
        &c.items
    };

    let mut sources = vec![];

    if let Some(list) = mirror_source.mirror_list() {
        let target = MirrorTarget {
            arch: c.target.target_arch(),
            component: c.target.target_component(),
            language: c.target.target_language(),
            release: (!mirror_source.is_flat())
                .then(|| mirror_source.sources.first().unwrap().suite()),
            kind: TargetKind::Index,
            ..Default::default()
        };

        for variant in variants {
            // KeepCompressed means the downloaded bytes must be stored as-is.
            // The checksum in that mode is for the compressed variant, so
            // passing its decompressor here would corrupt the stored file and
            // make checksum verification fail.
            let variant_file_type = if c.keep_compress {
                CompressType::None
            } else {
                compress_type_of(&variant.name)
            };

            let by_name_url = mirror_source.get_download_url(&variant.name);
            let by_name = list.resolve(mirror_source.url(), &by_name_url, &target)?;

            // When `Acquire-By-Hash: yes` is set, prefer the by-hash path, but
            // fall back to the traditional by-name path on the same mirror.
            if release.acquire_by_hash() {
                let path = Path::new(&variant.name);
                let parent = path.parent().unwrap_or(path);
                let dir = match release.checksum_type_and_list().0 {
                    InReleaseChecksum::Sha256 => "SHA256",
                    InReleaseChecksum::Sha512 => "SHA512",
                    InReleaseChecksum::Md5 => "MD5Sum",
                };

                let path = parent.join("by-hash").join(dir).join(&variant.checksum);
                let by_hash_url = mirror_source.get_download_url(&path.display().to_string());
                let by_hash = list.resolve(mirror_source.url(), &by_hash_url, &target)?;

                debug_assert_eq!(
                    by_hash.len(),
                    by_name.len(),
                    "mirror selection must be stable for one target"
                );

                for (hash, name) in by_hash.into_iter().zip(by_name) {
                    sources.push(mirror_download_source(
                        hash,
                        local_as_symlink,
                        variant_file_type,
                    ));
                    sources.push(mirror_download_source(
                        name,
                        local_as_symlink,
                        variant_file_type,
                    ));
                }
            } else {
                sources.extend(by_name.into_iter().map(|candidate| {
                    mirror_download_source(candidate, local_as_symlink, variant_file_type)
                }));
            }
        }
    } else {
        let from = match mirror_source.from()? {
            OmaSourceEntryFrom::Http => DownloadSourceType::Http,
            OmaSourceEntryFrom::Local => DownloadSourceType::Local(local_as_symlink),
        };

        for variant in variants {
            let variant_file_type = if c.keep_compress {
                CompressType::None
            } else {
                compress_type_of(&variant.name)
            };

            if release.acquire_by_hash() {
                let path = Path::new(&variant.name);
                let parent = path.parent().unwrap_or(path);
                let dir = match release.checksum_type_and_list().0 {
                    InReleaseChecksum::Sha256 => "SHA256",
                    InReleaseChecksum::Sha512 => "SHA512",
                    InReleaseChecksum::Md5 => "MD5Sum",
                };

                let path = parent.join("by-hash").join(dir).join(&variant.checksum);

                sources.push(DownloadSource {
                    url: mirror_source.get_download_url(&path.display().to_string()),
                    source_type: from.clone(),
                    file_type: variant_file_type,
                });
            }

            sources.push(DownloadSource {
                url: mirror_source.get_download_url(&variant.name),
                source_type: from.clone(),
                file_type: variant_file_type,
            });
        }
    }

    let file_name = if c.keep_compress {
        mirror_source.get_download_file_name(Some(&item.name))?
    } else {
        mirror_source.get_download_file_name(Some(&not_compress_filename_before))?
    };

    if c.optional {
        optional_set.insert(file_name.clone());
    }

    let task = DownloadEntry::builder()
        .source(sources)
        .filename(file_name)
        .dir(download_dir.join("partial"))
        .allow_resume(false)
        .preserve_source_order(mirror_source.is_mirror())
        .msg(msg.into())
        .final_dir(download_dir.to_path_buf())
        .by_hash_fallback(release.acquire_by_hash())
        .maybe_hash(if let Some(checksum) = checksum {
            match release.checksum_type_and_list().0 {
                InReleaseChecksum::Sha256 => Some(Checksum::from_sha256_str(checksum)?),
                InReleaseChecksum::Sha512 => Some(Checksum::from_sha512_str(checksum)?),
                InReleaseChecksum::Md5 => Some(Checksum::from_md5_str(checksum)?),
            }
        } else {
            None
        })
        .build();

    tasks.push(task);

    Ok(())
}

fn mirror_download_source(
    candidate: MirrorCandidate,
    local_as_symlink: bool,
    file_type: CompressType,
) -> DownloadSource {
    DownloadSource {
        url: candidate.url,
        source_type: match candidate.transport {
            MirrorTransport::Http => DownloadSourceType::Http,
            MirrorTransport::File => DownloadSourceType::Local(local_as_symlink),
        },
        file_type,
    }
}

/// Map a file name to its [`CompressType`], used to pick the correct
/// decompressor for a downloaded source.
fn compress_type_of(name: &str) -> CompressType {
    match Path::new(name).extension().and_then(|x| x.to_str()) {
        Some("gz") => CompressType::Gzip,
        Some("xz") => CompressType::Xz,
        Some("bz2") => CompressType::Bz2,
        Some("zst") => CompressType::Zstd,
        Some("lzma") => CompressType::Lzma,
        Some("lz4") => CompressType::Lz4,
        _ => CompressType::None,
    }
}

fn run_task_with_pump<Fut, T>(
    handle: &tokio::runtime::Handle,
    rx: &flume::Receiver<Event>,
    callback: &mut (impl FnMut(Event) + 'static),
    task: Fut,
) -> Result<T>
where
    Fut: std::future::Future<Output = Result<T>> + Send + 'static,
    T: Send + 'static,
{
    let (result_tx, result_rx) = flume::bounded(1);
    handle.spawn(async move {
        let res = task.await;
        let _ = result_tx.send(res);
    });

    while let Ok(event) = rx.recv() {
        callback(event);
    }

    result_rx
        .recv()
        .map_err(|_| RefreshError::DownloadFailed(None))?
}

fn dpkg_arch_path(apt_cfg: &AptConfig) -> PathBuf {
    // dpkg's `arch` file lives next to the status file, whose path apt
    // exposes as `Dir::State::status`.
    let status = apt_cfg.get_file("Dir::State::status", "var/lib/dpkg/status");
    Path::new(&status)
        .parent()
        .map(|dir| dir.join("arch"))
        .unwrap_or_else(|| PathBuf::from(status))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::MatchResult;
    use crate::sourceslist::{MirrorSources, OmaSourceEntry};
    use oma_apt_sources_lists::SourceEntry;

    #[test]
    fn dpkg_arch_path_follows_apt_config() {
        let mut cfg = AptConfig::new();
        cfg.init_defaults().unwrap();
        cfg.set("Dir", "/prefix");
        assert_eq!(
            super::dpkg_arch_path(&cfg),
            PathBuf::from("/prefix/var/lib/dpkg/arch")
        );

        cfg.set("Dir::State::status", "/custom/status");
        assert_eq!(super::dpkg_arch_path(&cfg), PathBuf::from("/custom/arch"));
    }

    #[test]
    fn remove_unused_db_reports_and_removes_stale_files() {
        let dir =
            std::env::temp_dir().join(format!("oma-remove-unused-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // 需要保留的（仍在 download_list 里）
        std::fs::write(dir.join("stable_Packages"), b"x").unwrap();
        // 需要删除的（不在 download_list 里）
        std::fs::write(dir.join("core-14-preview_Packages"), b"x").unwrap();
        // lock 文件永远保留
        std::fs::write(dir.join("lock"), b"x").unwrap();

        let keep: HashSet<String> = ["stable_Packages".to_string()].into_iter().collect();
        let removed = remove_unused_db(&dir, keep).unwrap();

        assert!(removed, "should report that stale files were removed");
        assert!(!dir.join("core-14-preview_Packages").exists());
        assert!(dir.join("stable_Packages").exists());
        assert!(dir.join("lock").exists());

        // 再次调用：没有可删的文件了，必须返回 false
        let keep: HashSet<String> = ["stable_Packages".to_string()].into_iter().collect();
        let removed_again = remove_unused_db(&dir, keep).unwrap();
        assert!(!removed_again, "nothing left to remove");

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn collect_download_task_expands_mirror_indexes() {
        let entry: SourceEntry =
            "deb [trusted=yes] mirror+file:/etc/apt/mirrors.list bookworm main"
                .parse()
                .unwrap();
        let ose = OmaSourceEntry::new(entry, Arc::from("amd64"));
        let sources = MirrorSources::from_sourcelist(&[ose]).unwrap();
        let source = &sources.0[0];

        let list = MirrorList::parse(
            source.url(),
            "http://m1.example.com/debian/\tpriority:1\nfile:/srv/repo\tpriority:2\n",
            false,
        )
        .unwrap();
        source.set_mirror_list(Arc::new(list));

        let release: Release = format!(
            "SHA256:\n {} 1 main/binary-amd64/Packages.xz\n",
            "0".repeat(64)
        )
        .parse()
        .unwrap();

        let c = ChecksumDownloadEntry {
            items: vec![ChecksumItem {
                name: "main/binary-amd64/Packages.xz".to_string(),
                size: 1,
                checksum: "0".repeat(64),
            }],
            keep_compress: false,
            msg: "Packages".to_string(),
            optional: false,
            config_key: "Packages".to_string(),
            fallback_of: None,
            target: MatchResult {
                arch: "amd64".to_string(),
                component: "main".to_string(),
                language: String::new(),
            },
        };

        let mut tasks = vec![];
        let mut optional = HashSet::new();

        collect_download_task(
            &c,
            source,
            Path::new("/tmp/oma-refresh-index-test"),
            &mut tasks,
            &release,
            &mut optional,
        )
        .unwrap();

        assert_eq!(tasks.len(), 1);
        let task = &tasks[0];
        assert_eq!(task.source.len(), 2);
        assert_eq!(
            task.source[0].url,
            "http://m1.example.com/debian/dists/bookworm/main/binary-amd64/Packages.xz"
        );
        assert_eq!(task.source[0].source_type, DownloadSourceType::Http);
        assert_eq!(
            task.source[1].url,
            "file:/srv/repo/dists/bookworm/main/binary-amd64/Packages.xz"
        );
        assert_eq!(task.source[1].source_type, DownloadSourceType::Local(false));
    }

    #[test]
    fn refresh_local_mirror_end_to_end() {
        let root = std::env::temp_dir().join(format!(
            "oma-refresh-e2e-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));

        let repo = root.join("repo");
        let dist = repo.join("dists/bookworm");
        let packages_dir = dist.join("main/binary-amd64");
        std::fs::create_dir_all(&packages_dir).unwrap();

        let packages = packages_dir.join("Packages");
        std::fs::write(
            &packages,
            "Package: test\nVersion: 1\nArchitecture: amd64\nDescription: test\n\n",
        )
        .unwrap();
        let size = std::fs::metadata(&packages).unwrap().len();
        let hash = {
            let output = std::process::Command::new("sha256sum")
                .arg(&packages)
                .output()
                .unwrap();
            String::from_utf8(output.stdout)
                .unwrap()
                .split_whitespace()
                .next()
                .unwrap()
                .to_string()
        };

        std::fs::write(
            dist.join("InRelease"),
            format!(
                "Date: Mon, 01 Jan 2024 00:00:00 +0000\n\
                 Architectures: amd64\n\
                 SHA256:\n {hash} {size} main/binary-amd64/Packages\n"
            ),
        )
        .unwrap();

        let mirrors = root.join("mirrors.list");
        std::fs::write(&mirrors, format!("file:{}\n", repo.display())).unwrap();

        let sources = root.join("sources.list");
        std::fs::write(
            &sources,
            format!(
                "deb [trusted=yes] mirror+file:{} bookworm main\n",
                mirrors.display()
            ),
        )
        .unwrap();

        let lists = root.join("lists");
        std::fs::create_dir_all(&lists).unwrap();

        let mut apt_cfg = AptConfig::new();
        apt_cfg.init_defaults().unwrap();
        let client = oma_fetch::reqwest::ClientBuilder::new().build().unwrap();

        let refresh = OmaRefresh::builder()
            .client(client.into())
            .arch("amd64".to_string())
            .download_dir(lists.clone())
            .source(root.clone())
            .sources_lists_paths(vec![sources])
            .apt_config(Arc::new(apt_cfg));

        #[cfg(feature = "aosc")]
        let refresh = refresh.refresh_topics(false).topic_msg("test".into());

        refresh.build().start(|_| {}).unwrap();

        let names: Vec<String> = std::fs::read_dir(&lists)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();

        assert!(
            names
                .iter()
                .any(|name| name.ends_with("_dists_bookworm_InRelease")),
            "{names:?}"
        );
        assert!(
            names
                .iter()
                .any(|name| name.ends_with("_dists_bookworm_main_binary-amd64_Packages")),
            "{names:?}"
        );

        std::fs::remove_dir_all(&root).ok();
    }
}
