use std::path::{Path, PathBuf};

use oma_history::History;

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
    let db = prefix_path("/var/lib/oma/history.db");
    let conn = History::new(db.as_path(), false, false).unwrap();
    let n = conn.last_upgrade_timestamp().unwrap();

    println!(
        "Last upgrade system date: {}",
        jiff::Timestamp::from_second(n).unwrap()
    );
}
