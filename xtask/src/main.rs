//! PawShell's project tasks, the same commands on every platform:
//!
//! ```text
//! cargo xtask install [--no-session]   release build, installed for this user
//! cargo xtask uninstall                back to the system's own shell
//! cargo xtask dist                     an installer, in target/dist
//! ```
//!
//! Windows: the programs go to `%LOCALAPPDATA%\Programs\PawShell` (no admin
//! needed). Running copies are renamed out of the way (Windows cannot
//! overwrite a running program), so installing works from inside PawShell;
//! restart it from the paw menu to run the new one. Unless `--no-session`,
//! `pawsession --install` then makes the session chooser this user's shell
//! (from the next sign-in).
//!
//! Linux and BSD: `packaging/install.sh` does the work (an X11 session for
//! the display manager); its options and `PREFIX` apply.
//!
//! `dist` makes what `install` does into one file to hand out:
//! - Windows: an MSI (`packaging/windows/PawShell.wxs`, WiX 5: `wix` on
//!   PATH, or `PAWSHELL_WIX`: GitHub's runners set `WIX` to WiX 3), for this user, no administrator;
//! - Linux: `pawshell-<version>-<arch>.run`, a script with a zip archive
//!   appended (`packaging/linux/run-header.sh`): run, it installs; `unzip`
//!   opens it. Needs `zip`.

use std::path::Path;
#[cfg(windows)]
use std::path::PathBuf;
use std::process::Command;

use anyhow::{Context as _, bail};

fn main() {
    if let Err(err) = run() {
        eprintln!("error: {err:#}");
        std::process::exit(1);
    }
}

fn run() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let task = args.next().unwrap_or_default();
    let rest: Vec<String> = args.collect();
    // The workspace root: xtask lives one level below it.
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .context("workspace root")?
        .to_path_buf();
    std::env::set_current_dir(&root)?;
    match task.as_str() {
        "install" => install(&root, &rest),
        "uninstall" => uninstall(&root, &rest),
        "dist" => dist(&root),
        _ => {
            eprintln!(
                "usage:\n  cargo xtask install [--no-session]\n  cargo xtask uninstall\n  cargo xtask dist"
            );
            std::process::exit(2);
        }
    }
}

/// Runs a command, failing on a non-zero exit.
fn run_cmd(cmd: &mut Command) -> anyhow::Result<()> {
    let status = cmd
        .status()
        .with_context(|| format!("cannot run {cmd:?}"))?;
    if !status.success() {
        bail!("{cmd:?} failed: {status}");
    }
    Ok(())
}

#[cfg(unix)]
fn install(root: &Path, rest: &[String]) -> anyhow::Result<()> {
    run_cmd(
        Command::new("sh")
            .arg(root.join("packaging/install.sh"))
            .args(rest),
    )
}

#[cfg(unix)]
fn uninstall(root: &Path, _rest: &[String]) -> anyhow::Result<()> {
    run_cmd(
        Command::new("sh")
            .arg(root.join("packaging/install.sh"))
            .arg("--uninstall"),
    )
}

/// Where PawShell is installed for this user.
#[cfg(windows)]
fn install_dir() -> anyhow::Result<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA is not set")?;
    Ok(PathBuf::from(local).join("Programs").join("PawShell"))
}

/// The programs installed, with their debug symbols (crash backtraces).
#[cfg(windows)]
const PROGRAMS: [&str; 2] = ["pawshell", "pawsession"];

#[cfg(windows)]
fn install(root: &Path, rest: &[String]) -> anyhow::Result<()> {
    let session = !rest.iter().any(|a| a == "--no-session");
    if let Some(unknown) = rest.iter().find(|a| *a != "--no-session") {
        bail!("unknown option {unknown}");
    }
    run_cmd(Command::new(env!("CARGO")).args([
        "build",
        "--release",
        "-p",
        "paw-shell",
        "-p",
        "paw-session",
    ]))?;

    let dir = install_dir()?;
    std::fs::create_dir_all(&dir)?;
    clear_old_copies(&dir);
    let built = root.join("target").join("release");
    // Programs that were running, moved aside.
    let mut replaced_running: Vec<&str> = Vec::new();
    for name in PROGRAMS {
        for file in [format!("{name}.exe"), format!("{name}.pdb")] {
            let from = built.join(&file);
            let to = dir.join(&file);
            if !from.exists() {
                if file.ends_with(".pdb") {
                    continue;
                }
                bail!("{} was not built", from.display());
            }
            if to.exists() && std::fs::remove_file(&to).is_err() {
                // In use (the shell that is running): move it aside.
                let aside = aside_name(&dir, &file);
                std::fs::rename(&to, &aside)
                    .with_context(|| format!("cannot move {} aside", to.display()))?;
                if file.ends_with(".exe") {
                    replaced_running.push(name);
                }
            }
            std::fs::copy(&from, &to)
                .with_context(|| format!("cannot copy to {}", to.display()))?;
        }
    }
    set_manifest(&dir.join("pawshell.exe"))?;
    println!("Installed to {}.", dir.display());

    if session {
        run_cmd(Command::new(dir.join("pawsession.exe")).arg("--install"))?;
    }
    if replaced_running.contains(&"pawshell") {
        println!(
            "PawShell is running: restart it (paw menu > Restart PawShell) to use the new one."
        );
    }
    if replaced_running.contains(&"pawsession") {
        println!("The session chooser in use is replaced from the next sign-in.");
    }
    Ok(())
}

#[cfg(windows)]
fn uninstall(_root: &Path, _rest: &[String]) -> anyhow::Result<()> {
    let dir = install_dir()?;
    let session = dir.join("pawsession.exe");
    if session.exists() {
        // Explorer again from the next sign-in.
        run_cmd(Command::new(&session).arg("--uninstall"))?;
    }
    let mut left = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            if std::fs::remove_file(entry.path()).is_err() {
                left.push(entry.file_name().to_string_lossy().into_owned());
            }
        }
    }
    if left.is_empty() {
        let _ = std::fs::remove_dir(&dir);
        println!("PawShell removed.");
    } else {
        // Still running: they go once the session ends.
        println!(
            "PawShell removed; still in use, delete after signing out: {} in {}",
            left.join(", "),
            dir.display()
        );
    }
    Ok(())
}

/// Copies moved aside by earlier installs: gone once nothing runs them.
#[cfg(windows)]
fn clear_old_copies(dir: &Path) {
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().contains(".old") {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

/// PawShell's manifest (resources/windows/paw.manifest): GPUI's, which
/// `gpui_platform` always embeds, with `maxversiontested` added. Without it
/// Windows' XAML-based shell components hosted in pawshell.exe (the
/// immersive shell's snap layouts flyout, for one) fail, and twinui then
/// ends the process.
#[cfg(windows)]
const MANIFEST: &[u8] = include_bytes!("../../resources/windows/paw.manifest");

/// Replaces an executable's manifest (resource 1, as GPUI's is embedded).
#[cfg(windows)]
fn set_manifest(exe: &Path) -> anyhow::Result<()> {
    use windows::Win32::System::LibraryLoader::{
        BeginUpdateResourceW, EndUpdateResourceW, UpdateResourceW,
    };
    use windows::core::{HSTRING, PCWSTR};
    const RT_MANIFEST: u16 = 24;
    const ENGLISH_US: u16 = 0x0409;
    let path = HSTRING::from(exe.as_os_str());
    unsafe {
        let update = BeginUpdateResourceW(&path, false)
            .with_context(|| format!("cannot open {} to update", exe.display()))?;
        // MAKEINTRESOURCE: the type and the name as small integers.
        let put = UpdateResourceW(
            update,
            PCWSTR(std::ptr::without_provenance(RT_MANIFEST as usize)),
            PCWSTR(std::ptr::without_provenance(1)),
            ENGLISH_US,
            Some(MANIFEST.as_ptr() as *const _),
            MANIFEST.len() as u32,
        );
        if let Err(err) = put {
            let _ = EndUpdateResourceW(update, true);
            return Err(err).context("cannot replace the manifest");
        }
        EndUpdateResourceW(update, false).context("cannot write the manifest")?;
    }
    Ok(())
}

/// A free name to move a file in use to: `pawshell.exe.old-1`, ...
#[cfg(windows)]
fn aside_name(dir: &Path, file: &str) -> PathBuf {
    (1..)
        .map(|n| dir.join(format!("{file}.old-{n}")))
        .find(|p| !p.exists())
        .expect("a free name")
}

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// A clean folder in target/dist.
fn fresh_dir(path: &Path) -> anyhow::Result<()> {
    if path.exists() {
        std::fs::remove_dir_all(path)
            .with_context(|| format!("cannot clear {}", path.display()))?;
    }
    std::fs::create_dir_all(path)?;
    Ok(())
}

#[cfg(windows)]
fn dist(root: &Path) -> anyhow::Result<()> {
    run_cmd(Command::new(env!("CARGO")).args([
        "build",
        "--release",
        "-p",
        "paw-shell",
        "-p",
        "paw-session",
    ]))?;
    let dist = root.join("target").join("dist");
    let stage = dist.join("windows");
    fresh_dir(&stage)?;
    let built = root.join("target").join("release");
    for name in PROGRAMS {
        for file in [format!("{name}.exe"), format!("{name}.pdb")] {
            std::fs::copy(built.join(&file), stage.join(&file))
                .with_context(|| format!("cannot copy {file}"))?;
        }
    }
    set_manifest(&stage.join("pawshell.exe"))?;
    let msi = dist.join(format!("PawShell-{VERSION}-x64.msi"));
    let wix = std::env::var_os("PAWSHELL_WIX").unwrap_or_else(|| "wix".into());
    let status = Command::new(&wix)
        .args(["build", "-arch", "x64", "-ext", "WixToolset.UI.wixext", "-d"])
        .arg(format!("Version={VERSION}"))
        .arg("-d")
        .arg(format!("SourceDir={}", stage.display()))
        .arg("-o")
        .arg(&msi)
        .arg(root.join("packaging").join("windows").join("PawShell.wxs"))
        .status();
    match status {
        Ok(s) if s.success() => {
            println!("{}", msi.display());
            Ok(())
        }
        Ok(s) => bail!("wix build failed: {s}"),
        Err(err) => bail!(
            "cannot run {} ({err}); install WiX 5: \
             dotnet tool install --global wix --version 5.0.2 && \
             wix extension add --global WixToolset.UI.wixext/5.0.2",
            wix.to_string_lossy()
        ),
    }
}

#[cfg(unix)]
fn dist(root: &Path) -> anyhow::Result<()> {
    run_cmd(Command::new(env!("CARGO")).args(["build", "--release", "-p", "paw-shell"]))?;
    let dist = root.join("target").join("dist");
    let stage = dist.join("linux");
    fresh_dir(&stage)?;
    // As in the sources: install.sh finds target/release/pawshell.
    std::fs::create_dir_all(stage.join("target/release"))?;
    std::fs::copy(
        root.join("target/release/pawshell"),
        stage.join("target/release/pawshell"),
    )?;
    copy_tree(&root.join("packaging"), &stage.join("packaging"))?;
    let name = format!("pawshell-{VERSION}-{}", std::env::consts::ARCH);
    let zip = dist.join(format!("{name}.zip"));
    let _ = std::fs::remove_file(&zip);
    run_cmd(
        Command::new("zip")
            .current_dir(&stage)
            .args(["-qr", "-X"])
            .arg(&zip)
            .args(["target", "packaging"]),
    )?;
    let header = std::fs::read_to_string(root.join("packaging/linux/run-header.sh"))?
        .replace("@NAME@", &name);
    let run = dist.join(format!("{name}.run"));
    let mut bytes = header.into_bytes();
    bytes.extend(std::fs::read(&zip)?);
    std::fs::write(&run, bytes)?;
    std::fs::remove_file(&zip)?;
    // The archive's offsets made right for the script before it.
    run_cmd(Command::new("zip").arg("-qA").arg(&run))?;
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o755))?;
    println!("{}", run.display());
    Ok(())
}

/// Copies a folder and everything in it.
#[cfg(unix)]
fn copy_tree(from: &Path, to: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}
