//! Minimal CLI helper to import an OPML file into Superapp v2's unified `superapp.db`
//! through the exact same `parse_opml` + `SyncTx` pipeline used by the UI (`rss.import`).

use std::path::PathBuf;

use chrono::Utc;
use superapp_rss::{RssDb, load_opml_input};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args.len() > 2 {
        eprintln!("Usage: import_opml <opml_path> [superapp_db_path]");
        std::process::exit(2);
    }
    let opml_path = &args[0];
    let db_path = if let Some(p) = args.get(1) {
        PathBuf::from(p)
    } else {
        let home = std::env::var_os("HOME").ok_or("HOME env var not set")?;
        PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("dev.superapp.v2")
            .join("superapp.db")
    };

    let doc = load_opml_input(opml_path)?;
    let db = RssDb::open(&db_path)?;
    let now_ms = Utc::now().timestamp_millis();
    let res = db.import_opml_subscriptions(&doc.feeds, doc.skipped, now_ms)?;
    println!(
        "Imported OPML into {}: {} (added={}, existing={}, skipped={})",
        db_path.display(),
        res.summary(),
        res.added,
        res.existing,
        res.skipped
    );
    Ok(())
}
