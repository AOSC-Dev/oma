use std::path::{Path, PathBuf};

use oma_contents::searcher::{Mode, ripgrep_search};

/// Termux prefix captured at build time.
const PREFIX: Option<&str> = match option_env!("TERMUX__PREFIX") {
    Some(prefix) => Some(prefix),
    None => option_env!("PREFIX"),
};

/// Resolve a host path below the build-time Termux prefix.
fn prefix_path(path: &'static str) -> PathBuf {
    match PREFIX {
        Some(prefix) => Path::new(prefix).join(path.trim_start_matches('/')),
        None => PathBuf::from(path),
    }
}

fn main() {
    let lists = prefix_path("/var/lib/apt/lists");
    ripgrep_search(lists.as_path(), Mode::Files, "apt", |(pkg, file)| {
        println!("{pkg}: {file}")
    })
    .unwrap();
}
