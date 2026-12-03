use std::borrow::Cow;

use oma_contents::searcher::{Mode, ripgrep_search};

/// Termux prefix captured at build time.
const PREFIX: Option<&str> = match option_env!("TERMUX__PREFIX") {
    Some(prefix) => Some(prefix),
    None => option_env!("PREFIX"),
};

/// Resolve a host path below the build-time Termux prefix.
fn prefix_path(path: &'static str) -> Cow<'static, str> {
    match PREFIX {
        Some(prefix) => Cow::Owned(format!("{prefix}{path}")),
        None => Cow::Borrowed(path),
    }
}

fn main() {
    let lists = prefix_path("/var/lib/apt/lists");
    ripgrep_search(lists.as_ref(), Mode::Files, "apt", |(pkg, file)| {
        println!("{pkg}: {file}")
    })
    .unwrap();
}
