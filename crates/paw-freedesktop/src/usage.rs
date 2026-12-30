//! What the user opens often, and finding files, from what the desktop
//! around keeps: GNOME Shell's scores of apps, and the index of the
//! desktop's file search.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use paw_core::usage;

/// How much apps are used, by their desktop entry's path. (Plasma keeps it
/// in a database of `kactivitymanagerd`: not read.)
pub fn of_apps() -> HashMap<PathBuf, f32> {
    let Some(text) = dirs::data_dir()
        .and_then(|d| std::fs::read_to_string(d.join("gnome-shell/application_state")).ok())
    else {
        return HashMap::new();
    };
    let scores = usage::gnome_scores(&text);
    crate::apps::entries()
        .iter()
        .filter_map(|e| Some((e.path.clone(), *scores.get(&format!("{}.desktop", e.id))?)))
        .collect()
}

/// Files that may match one of the queries, by name mostly: what the first
/// of the known search programs that is here finds.
pub fn find_files(queries: &[String], limit: usize) -> Vec<PathBuf> {
    queries.iter().flat_map(|q| search(q, limit)).collect()
}

fn search(query: &str, limit: usize) -> Vec<PathBuf> {
    let limit = limit.to_string();
    let programs: [(&str, &[&str]); 5] = [
        // GNOME's index, by its new name and the old one.
        (
            "localsearch",
            &["search", "--files", "--disable-snippets", "--limit", &limit],
        ),
        (
            "tracker3",
            &["search", "--files", "--disable-snippets", "--limit", &limit],
        ),
        // Plasma's.
        ("baloosearch6", &["-l", &limit]),
        ("baloosearch", &["-l", &limit]),
        (
            "plocate",
            &["--ignore-case", "--basename", "--limit", &limit],
        ),
    ];
    for (program, args) in programs {
        let output = Command::new(program)
            .args(args)
            .arg("--")
            .arg(query)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output();
        if let Ok(output) = output
            && output.status.success()
        {
            return usage::printed_files(&String::from_utf8_lossy(&output.stdout));
        }
    }
    Vec::new()
}
