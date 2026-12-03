use std::borrow::Cow;

use oma_history::History;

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
    let db = prefix_path("/var/lib/oma/history.db");
    let conn = History::new(db.as_ref(), false, false).unwrap();
    let n = conn.last_upgrade_timestamp().unwrap();

    println!(
        "Last upgrade system date: {}",
        jiff::Timestamp::from_second(n).unwrap()
    );
}
