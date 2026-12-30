//! Prints what Windows tells of the apps, or, with words given, the files it finds by them.
fn main() {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let started = std::time::Instant::now();
    if !words.is_empty() {
        for file in paw_win32::usage::find_files(&[words.join(" ")], 40) {
            println!("{}", file.display());
        }
        println!("found in {:?}", started.elapsed());
        return;
    }
    let installed = paw_win32::usage::installed();
    println!("{} apps in {:?}", installed.apps.len(), started.elapsed());
    let again = std::time::Instant::now();
    paw_win32::usage::installed();
    println!("the second time in {:?}", again.elapsed());
    let mut used: Vec<_> = (installed.apps.iter())
        .filter_map(|app| Some((*installed.usage.get(&app.target)?, &app.name)))
        .collect();
    used.sort_by(|a, b| b.0.total_cmp(&a.0));
    for (score, name) in used.iter().take(20) {
        println!("{score:8.2} {name}");
    }
    for category in paw_core::catalog::Category::ALL {
        let of_it: Vec<&str> = (installed.apps.iter())
            .filter(|a| installed.categories.get(&a.target) == Some(&category))
            .map(|a| a.name.as_str())
            .collect();
        println!(
            "{} ({}): {}",
            category.name(),
            of_it.len(),
            of_it.join(", ")
        );
    }
    println!("{} can be uninstalled:", installed.removals.len());
    for app in &installed.apps {
        match installed.removals.get(&app.target) {
            Some(removal) => println!("- {} = {} by {:?}", app.name, removal.name, removal.by),
            None => println!("- {} stays", app.name),
        }
    }
    let mut folders: Vec<_> = installed.folders.values().map(|f| f.join("/")).collect();
    folders.sort();
    println!("{} apps in folders", folders.len());
    folders.dedup();
    println!("{}", folders.join(", "));
}
