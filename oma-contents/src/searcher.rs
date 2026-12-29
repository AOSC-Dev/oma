use std::{
    fs,
    io::{BufReader, Read, Seek},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
};

#[cfg(test)]
use std::sync::Mutex;

use flate2::bufread::GzDecoder;
use grep_matcher::LineTerminator;
use grep_regex::RegexMatcherBuilder;
use grep_searcher::{BinaryDetection, SearcherBuilder, Sink, SinkError, SinkMatch};
use lzzzz::lz4f::BufReadDecompressor;
use oma_logger::{debug, trace};
use rayon::iter::{IntoParallelRefIterator, ParallelIterator};
use zstd::Decoder;

use crate::{OmaContentsError, parser::parse_contents_single_line};

const ZSTD_MAGIC: &[u8] = &[40, 181, 47, 253];
const LZ4_MAGIC: &[u8] = &[0x04, 0x22, 0x4d, 0x18];
const GZIP_MAGIC: &[u8] = &[0x1F, 0x8B];

#[derive(Debug, Clone, Copy)]
/// Mode
///
/// `Mode` is an enumeration that represents different search modes for the package manager.
/// Each variant corresponds to a specific type of search operation.
pub enum Mode {
    /// Search for packages that provides the specified file patterns.
    Provides,
    /// Search for files within a package.
    Files,
    /// Search for source packages that provides the specified file patterns.
    ProvidesSrc,
    /// Search for files within a source package.
    FilesSrc,
    /// Search for packages that provides the specified executables patterns.
    BinProvides,
    /// Search for executables within a package.
    BinFiles,
}

#[cfg(not(feature = "aosc"))]
const BIN_PREFIX_WITH_PREFIX: &str = "/usr/bin";

impl Mode {
    fn paths(&self, dir: &Path) -> Result<Vec<PathBuf>, OmaContentsError> {
        use std::fs;

        #[cfg(feature = "aosc")]
        let contains_name = match self {
            Mode::FilesSrc | Mode::ProvidesSrc => |x: &str| x.contains("_Contents-source"),
            Mode::Provides | Mode::Files => {
                |x: &str| x.contains("_Contents-") && !x.contains("_Contents-source")
            }
            Mode::BinProvides | Mode::BinFiles => |x: &str| x.contains("_BinContents-"),
        };

        #[cfg(not(feature = "aosc"))]
        let contains_name = match self {
            Mode::FilesSrc | Mode::ProvidesSrc => |x: &str| x.contains("_Contents-source"),
            Mode::Provides | Mode::Files | Mode::BinFiles | Mode::BinProvides => {
                |x: &str| x.contains("_Contents-") && !x.contains("_Contents-source")
            }
        };

        let mut paths = vec![];

        for i in fs::read_dir(dir)
            .map_err(|e| OmaContentsError::FailedToOperateDirOrFile(dir.display().to_string(), e))?
            .flatten()
        {
            if i.file_name().to_str().is_some_and(contains_name) {
                paths.push(i.path());
            }
        }

        if paths.is_empty() {
            return Err(OmaContentsError::ContentsNotExist);
        }

        Ok(paths)
    }
}

/// Search Contents files with ripgrep's `grep` crates.
///
/// This searches all matching uncompressed and compressed Contents files in
/// parallel. The results are delivered to `cb` as `(package, file)` pairs.
///
/// The matcher is explicitly built in line mode with `\n` as the line
/// terminator. This keeps the fast line searcher and literal prefilter in
/// `grep-searcher` enabled; without both settings `^` and `$` compile to
/// haystack anchors and every line is matched with the slow path.
///
/// # Arguments
///
/// * `dir` - Path reference that specifies the directory to search in.
/// * `mode` - `Mode` enum that specifies the type of search operation to perform.
/// * `input` - Query string to search for.
/// * `cb` - Callback function that takes the tuple of two strings (the matched line and the matched part) as its argument.
///
/// # Returns
///
/// Returns a `Result` - `Ok(())` if the search is successful, `OmaContentsError` if not.
pub fn search(
    dir: impl AsRef<Path>,
    mode: Mode,
    input: &str,
    mut cb: impl FnMut((String, String)),
) -> Result<(), OmaContentsError> {
    let paths = mode.paths(dir.as_ref())?;
    let query = regex::escape(input);
    let query = strip_path_prefix(&query);

    let (pattern, is_list) = match mode {
        Mode::Provides | Mode::ProvidesSrc | Mode::BinProvides => {
            (format!(r"^(.*?{query}(?:.*[^\s])?)\s+(\S+)\s*$"), false)
        }
        Mode::Files | Mode::FilesSrc | Mode::BinFiles => (
            format!(r"^\s*(.*?)\s+((?:\S*[,/])?{query}(?:,\S*|))\s*$"),
            true,
        ),
    };

    let matcher = RegexMatcherBuilder::new()
        .multi_line(true)
        .case_insensitive(false)
        .line_terminator(Some(b'\n'))
        .build(&pattern)?;

    let (tx, rx) = mpsc::sync_channel(1024);
    let has_result = AtomicBool::new(false);

    std::thread::scope(|scope| -> Result<(), OmaContentsError> {
        let has_result = &has_result;
        let worker = scope.spawn(move || {
            let result = paths.par_iter().try_for_each(|path| {
                search_contents(path, &matcher, mode, query, is_list, has_result, &tx)
            });
            drop(tx);
            result
        });

        for item in rx {
            cb(item);
        }

        worker
            .join()
            .expect("contents search worker thread panicked")
    })?;

    if !has_result.load(Ordering::Relaxed) {
        return Err(OmaContentsError::NoResult);
    }

    Ok(())
}

fn search_contents(
    path: &Path,
    matcher: &grep_regex::RegexMatcher,
    mode: Mode,
    query: &str,
    is_list: bool,
    has_result: &AtomicBool,
    tx: &mpsc::SyncSender<(String, String)>,
) -> Result<(), OmaContentsError> {
    let reader = open_contents_reader(path)?;

    let mut searcher = SearcherBuilder::new()
        .line_terminator(LineTerminator::byte(b'\n'))
        .line_number(false)
        .binary_detection(BinaryDetection::quit(b'\x00'))
        .build();

    #[cfg(not(feature = "aosc"))]
    let only_bin = matches!(mode, Mode::BinProvides | Mode::BinFiles);
    #[cfg(feature = "aosc")]
    let _ = mode;

    let sink = ContentsSink {
        tx,
        query,
        is_list,
        has_result,
        #[cfg(not(feature = "aosc"))]
        only_bin,
    };

    searcher
        .search_reader(matcher, reader, sink)
        .map_err(|e| match e {
            OmaContentsError::FailedToOperateDirOrFile(_, e) => {
                OmaContentsError::FailedToOperateDirOrFile(path.display().to_string(), e)
            }
            e => e,
        })
}

struct ContentsSink<'a> {
    tx: &'a mpsc::SyncSender<(String, String)>,
    query: &'a str,
    is_list: bool,
    has_result: &'a AtomicBool,
    #[cfg(not(feature = "aosc"))]
    only_bin: bool,
}

impl Sink for ContentsSink<'_> {
    type Error = OmaContentsError;

    fn matched(
        &mut self,
        _searcher: &grep_searcher::Searcher,
        mat: &SinkMatch<'_>,
    ) -> Result<bool, Self::Error> {
        let line = std::str::from_utf8(mat.bytes())
            .map_err(|e| OmaContentsError::InvalidContents(e.to_string()))?;

        for item in rg_filter_line(line, self.is_list, self.query)? {
            #[cfg(not(feature = "aosc"))]
            if self.only_bin && !item.1.starts_with(BIN_PREFIX_WITH_PREFIX) {
                continue;
            }

            self.tx.send(item).map_err(|_| {
                OmaContentsError::InvalidContents("search result receiver closed".to_string())
            })?;
            self.has_result.store(true, Ordering::Relaxed);
        }

        Ok(true)
    }
}

impl SinkError for OmaContentsError {
    fn error_message<T: std::fmt::Display>(message: T) -> Self {
        OmaContentsError::InvalidContents(message.to_string())
    }

    fn error_io(err: std::io::Error) -> Self {
        OmaContentsError::FailedToOperateDirOrFile(String::new(), err)
    }
}

fn open_contents_reader(path: &Path) -> Result<BufReader<Box<dyn Read>>, OmaContentsError> {
    let mut f = fs::File::open(path)
        .map_err(|e| OmaContentsError::FailedToOperateDirOrFile(path.display().to_string(), e))?;

    let mut buf = [0; 4];
    f.read_exact(&mut buf).ok();
    f.rewind().map_err(|e| {
        debug!("{e}");
        OmaContentsError::IllegalFile(path.display().to_string())
    })?;

    let ext = path.extension().and_then(|x| x.to_str());

    let reader: Box<dyn Read> = match ext {
        Some("zst") => {
            check_file_magic_4bytes(buf, path, ZSTD_MAGIC)?;
            // https://github.com/gyscos/zstd-rs/issues/281
            Box::new(Decoder::new(BufReader::new(f)).map_err(|e| {
                OmaContentsError::FailedToOperateDirOrFile(path.display().to_string(), e)
            })?)
        }
        Some("lz4") => {
            check_file_magic_4bytes(buf, path, LZ4_MAGIC)?;
            Box::new(BufReadDecompressor::new(BufReader::new(f))?)
        }
        Some("gz") => {
            if buf[..2] != *GZIP_MAGIC {
                return Err(OmaContentsError::IllegalFile(path.display().to_string()));
            }
            Box::new(GzDecoder::new(BufReader::new(f)))
        }
        _ => Box::new(f),
    };

    Ok(BufReader::new(reader))
}

fn strip_path_prefix(query: &str) -> &str {
    if Path::new(query).is_absolute() {
        query.strip_prefix('/').unwrap_or(query)
    } else {
        query
    }
}

#[inline]
fn check_file_magic_4bytes(
    buf: [u8; 4],
    path: &Path,
    magic: &[u8],
) -> Result<(), OmaContentsError> {
    if buf != magic {
        return Err(OmaContentsError::IllegalFile(path.display().to_string()));
    }

    Ok(())
}

fn rg_filter_line(
    line: &str,
    is_list: bool,
    query: &str,
) -> Result<Vec<(String, String)>, OmaContentsError> {
    let (file, pkgs) = parse_contents_single_line(line)?;

    trace!("file: {file}, pkgs: {pkgs:?}");

    if pkgs.len() != 1 {
        let mut res = vec![];
        for pkg in pkgs {
            let pkg = pkg_name(pkg).unwrap_or(pkg);
            if pkg == query || !is_list {
                let file = prefix(file);
                res.push((pkg.to_string(), file));
            }
        }

        Ok(res)
    } else {
        // 比如 /usr/bin/apt admin/apt
        let pkg = pkgs[0];
        let pkg = pkg_name(pkg).unwrap_or(pkg);
        let file = prefix(file);

        Ok(vec![(pkg.to_string(), file)])
    }
}

fn pkg_name(pkg: &str) -> Option<&str> {
    pkg.split('/').next_back()
}

#[inline]
fn prefix(s: &str) -> String {
    if s.starts_with('/') {
        s.to_string()
    } else {
        "/".to_owned() + s
    }
}

#[test]
fn test_rg_filter_line() {
    let s = "usr/bin/yakuake   Trinity/yakuake-trinity,utils/yakuake";
    let res = rg_filter_line(s, false, "yakuake");
    assert_eq!(
        res.unwrap(),
        vec![
            (
                "yakuake-trinity".to_string(),
                "/usr/bin/yakuake".to_string()
            ),
            ("yakuake".to_string(), "/usr/bin/yakuake".to_string())
        ]
    );

    let s = "usr/bin/yakuake   Trinity/yakuake-trinity";
    let res = rg_filter_line(s, false, "yakuake");
    assert_eq!(
        res.unwrap(),
        vec![(
            "yakuake-trinity".to_string(),
            "/usr/bin/yakuake".to_string()
        )]
    );
}

#[cfg(test)]
fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("oma-contents-{}-{}", std::process::id(), name));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[cfg(test)]
fn assert_files_search(contents: &str, file_name: &str) {
    let dir = temp_dir(file_name);
    fs::write(dir.join(file_name), contents).unwrap();

    let results = Mutex::new(Vec::new());
    search(&dir, Mode::Files, "apt", |line| {
        results.lock().unwrap().push(line)
    })
    .unwrap();

    let mut results = results.into_inner().unwrap();
    results.sort();

    assert_eq!(
        results,
        vec![
            ("apt".to_string(), "/usr/bin/apt".to_string()),
            ("apt".to_string(), "/usr/bin/apt-get".to_string()),
        ]
    );

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn test_search_files() {
    assert_files_search(
        "usr/bin/apt   admin/apt\nusr/bin/apt-get   admin/apt\netc/foo   misc/foo\n",
        "mirror_Contents-amd64",
    );
}

#[test]
fn test_search_compressed_files() {
    let contents = "usr/bin/apt   admin/apt\nusr/bin/apt-get   admin/apt\netc/foo   misc/foo\n";
    let compressed = zstd::encode_all(contents.as_bytes(), 0).unwrap();
    let path = std::env::temp_dir().join(format!(
        "oma-contents-{}-mirror_Contents-amd64.zst",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).unwrap();
    fs::write(path.join("mirror_Contents-amd64.zst"), compressed).unwrap();

    let results = Mutex::new(Vec::new());
    search(&path, Mode::Files, "apt", |line| {
        results.lock().unwrap().push(line)
    })
    .unwrap();

    let mut results = results.into_inner().unwrap();
    results.sort();

    assert_eq!(
        results,
        vec![
            ("apt".to_string(), "/usr/bin/apt".to_string()),
            ("apt".to_string(), "/usr/bin/apt-get".to_string()),
        ]
    );

    fs::remove_dir_all(&path).unwrap();
}
