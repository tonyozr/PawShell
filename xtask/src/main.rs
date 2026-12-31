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
//! `dist` makes what `install` does into one file to hand out, named
//! `PawShell-<version>-<system>-<processor>.<kind>` on every platform:
//! - Windows: `PawShell-<version>-windows-<arch>.msi`
//!   (`packaging/windows/PawShell.wxs`, WiX 5: `wix` on PATH, or
//!   `PAWSHELL_WIX`: GitHub's runners set `WIX` to WiX 3), for this user,
//!   no administrator;
//! - Linux: `PawShell-<version>-linux-<arch>.run`, a script with a zip
//!   archive appended (`packaging/linux/run-header.sh`): run, it installs;
//!   `unzip` opens it. Needs `zip`.
//! - FreeBSD: `PawShell-<version>-freebsd<major>-<arch>.pkg`, a pkg(8)
//!   package with what the port in `packaging/freebsd` installs;
//!   `pkg install ./PawShell-….pkg`.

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
const PROGRAMS: [&str; 7] = [
    "pawshell",
    "pawsession",
    "paw-widgets",
    "paw-theme",
    "paw-corners",
    "paw-desktopfiles",
    "xstage",
];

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
        "-p",
        "paw-widgets",
        "-p",
        "paw-theme",
        "-p",
        "paw-corners",
        "-p",
        "paw-desktopfiles",
        "-p",
        "paw-xstage",
    ]))?;

    let dir = install_dir()?;
    std::fs::create_dir_all(&dir)?;
    clear_old_copies(&dir);
    let built = root.join("target").join("release");
    // Programs that were running, moved aside.
    let mut replaced_running: Vec<&str> = Vec::new();
    for name in PROGRAMS {
        for file in [
            format!("{name}.exe"),
            format!("{}.pdb", name.replace('-', "_")),
        ] {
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

/// An installer's file name, the same on every platform: what, which
/// version, for which system and processor, then the kind of file
/// (`PawShell-0.1.4-linux-x86_64.run`).
fn dist_name(platform: &str, extension: &str) -> String {
    let arch = std::env::consts::ARCH;
    format!("PawShell-{VERSION}-{platform}-{arch}.{extension}")
}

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
        "-p",
        "paw-widgets",
        "-p",
        "paw-theme",
        "-p",
        "paw-corners",
        "-p",
        "paw-desktopfiles",
        "-p",
        "paw-xstage",
    ]))?;
    let dist = root.join("target").join("dist");
    let stage = dist.join("windows");
    fresh_dir(&stage)?;
    let built = root.join("target").join("release");
    for name in PROGRAMS {
        for file in [
            format!("{name}.exe"),
            format!("{}.pdb", name.replace('-', "_")),
        ] {
            std::fs::copy(built.join(&file), stage.join(&file))
                .with_context(|| format!("cannot copy {file}"))?;
        }
    }
    set_manifest(&stage.join("pawshell.exe"))?;
    let msi = dist.join(dist_name("windows", "msi"));
    let wix = std::env::var_os("PAWSHELL_WIX").unwrap_or_else(|| "wix".into());
    let status = Command::new(&wix)
        .args([
            "build",
            "-arch",
            "x64",
            "-ext",
            "WixToolset.UI.wixext",
            "-d",
        ])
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

#[cfg(all(unix, not(target_os = "freebsd")))]
fn dist(root: &Path) -> anyhow::Result<()> {
    run_cmd(Command::new(env!("CARGO")).args([
        "build",
        "--release",
        "-p",
        "paw-shell",
        "-p",
        "paw-widgets",
        "-p",
        "paw-theme",
        "-p",
        "paw-corners",
        "-p",
        "paw-desktopfiles",
        "-p",
        "paw-xstage",
    ]))?;
    build_split_screen(root)?;
    let dist = root.join("target").join("dist");
    let stage = dist.join("linux");
    fresh_dir(&stage)?;
    // As in the sources: install.sh finds target/release/pawshell.
    std::fs::create_dir_all(stage.join("target/release"))?;
    for program in [
        "pawshell",
        "paw-widgets",
        "paw-theme",
        "paw-corners",
        "paw-desktopfiles",
        "xstage",
        "pawsplit",
    ] {
        std::fs::copy(
            root.join("target/release").join(program),
            stage.join("target/release").join(program),
        )?;
    }
    if build_compositor(root)? {
        std::fs::copy(
            root.join("target/release/pawland"),
            stage.join("target/release/pawland"),
        )?;
    }
    copy_tree(&root.join("packaging"), &stage.join("packaging"))?;
    let name = dist_name("linux", "run")
        .trim_end_matches(".run")
        .to_string();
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

/// Split Screen (`pawsplit`), a project of its own with its own lock file
/// (experiments/split-screen), into target/release beside the others.
#[cfg(unix)]
fn build_split_screen(root: &Path) -> anyhow::Result<()> {
    run_cmd(
        Command::new(env!("CARGO"))
            .args(["build", "--release", "--manifest-path"])
            .arg(root.join("experiments/split-screen/Cargo.toml"))
            .arg("--target-dir")
            .arg(root.join("target")),
    )
}

/// The Wayland session's compositor (`pawland`), where the libraries it needs
/// are there to build with; it is an option. False without them.
#[cfg(unix)]
fn build_compositor(root: &Path) -> anyhow::Result<bool> {
    const LIBRARIES: [&str; 6] = [
        "libinput",
        "libseat",
        "libudev",
        "gbm",
        "libdrm",
        "xkbcommon",
    ];
    let there = Command::new("pkg-config")
        .arg("--exists")
        .args(LIBRARIES)
        .status()
        .is_ok_and(|s| s.success());
    if !there {
        eprintln!(
            "no Wayland session: it needs the development files of {}",
            LIBRARIES.join(", ")
        );
        return Ok(false);
    }
    run_cmd(Command::new(env!("CARGO")).current_dir(root).args([
        "build",
        "--release",
        "-p",
        "paw-compositor",
    ]))?;
    Ok(true)
}

/// FreeBSD: a pkg(8) package, `PawShell-<version>-freebsd<major>-<arch>.pkg`,
/// with what the port
/// (`packaging/freebsd`) puts in it: `install.sh` stages the files under
/// `/usr/local`, and `pkg create` packs them, owned by root, with the
/// port's description and post-install message. Its dependencies: the
/// packages of the libraries `pawshell` links (as `ldd` finds them), and
/// the programs the session runs; each as installed here, else as the
/// repository has it. `pkg install ./PawShell-….pkg` installs it
/// and fetches what it depends on.
#[cfg(target_os = "freebsd")]
fn dist(root: &Path) -> anyhow::Result<()> {
    const PREFIX: &str = "/usr/local";
    run_cmd(Command::new(env!("CARGO")).args([
        "build",
        "--release",
        "-p",
        "paw-shell",
        "-p",
        "paw-widgets",
        "-p",
        "paw-theme",
        "-p",
        "paw-corners",
        "-p",
        "paw-desktopfiles",
        "-p",
        "paw-xstage",
    ]))?;
    build_split_screen(root)?;
    // install.sh takes the one it finds: not one of an earlier build.
    let _ = std::fs::remove_file(root.join("target/release/pawland"));
    let wayland = build_compositor(root)?;
    let dist = root.join("target").join("dist");
    let work = dist.join("freebsd");
    fresh_dir(&work)?;
    let stage = work.join("root");
    run_cmd(
        Command::new("sh")
            .arg(root.join("packaging/install.sh"))
            .arg("--prebuilt")
            .env("DESTDIR", &stage)
            .env("PREFIX", PREFIX)
            .env("SESSIONS", format!("{PREFIX}/share/xsessions")),
    )?;

    // Every file staged, relative to the prefix; root's, whoever builds.
    let mut files = Vec::new();
    list_files(&stage.join(&PREFIX[1..]), "", &mut files)?;
    files.sort();
    let plist = work.join("plist");
    std::fs::write(
        &plist,
        format!("@owner root\n@group wheel\n{}\n", files.join("\n")),
    )?;

    let binary = stage.join(&PREFIX[1..]).join("bin/pawshell");
    let mut deps = linked_packages(&binary)?;
    if wayland {
        for dep in linked_packages(&stage.join(&PREFIX[1..]).join("bin/pawland"))? {
            if !deps.contains(&dep) {
                deps.push(dep);
            }
        }
        // What gives the user the display and the input devices.
        if !deps.iter().any(|(n, _, _)| n == "seatd") {
            deps.push(package("seatd")?);
        }
    }
    // What the session runs (RUN_DEPENDS and the default options in the
    // port's Makefile), and what GPUI loads at run time rather than links:
    // Vulkan, and EGL (libglvnd) for its GL fallback.
    for name in [
        "dbus",
        "openbox",
        "setxkbmap",
        "xdg-utils",
        "picom",
        "vulkan-loader",
        "libglvnd",
    ] {
        if !deps.iter().any(|(n, _, _)| n == name) {
            deps.push(package(name)?);
        }
    }
    deps.sort();

    let freebsd = root.join("packaging/freebsd");
    let descr = std::fs::read_to_string(freebsd.join("pkg-descr"))?;
    let message = std::fs::read_to_string(freebsd.join("pkg-message"))?;
    let abi = command_output(Command::new("pkg").args(["config", "abi"]))?;
    // UCL, as the ports' manifests; the message is the port's pkg-message.
    let mut manifest = String::new();
    for (key, value) in [
        ("name", "pawshell"),
        ("version", VERSION),
        ("origin", "x11/pawshell"),
        (
            "comment",
            "Minimal desktop shell with a global menu bar and a dock",
        ),
        ("desc", descr.trim_end()),
        ("maintainer", "tony.ozr@gmail.com"),
        ("www", "https://github.com/tonyozr/PawShell"),
        ("abi", abi.as_str()),
        ("prefix", PREFIX),
        ("licenselogic", "single"),
    ] {
        manifest.push_str(&format!("{key}: {}\n", ucl_string(value)));
    }
    manifest.push_str("categories: [\"x11\"]\nlicenses: [\"MIT\"]\ndeps: {\n");
    for (name, origin, version) in &deps {
        manifest.push_str(&format!(
            "  {}: {{ origin: {}, version: {} }},\n",
            ucl_string(name),
            ucl_string(origin),
            ucl_string(version)
        ));
    }
    manifest.push_str("}\nmessages: ");
    manifest.push_str(&message);
    let manifest_path = work.join("manifest");
    std::fs::write(&manifest_path, manifest)?;

    run_cmd(
        Command::new("pkg")
            .arg("create")
            .arg("-M")
            .arg(&manifest_path)
            .arg("-p")
            .arg(&plist)
            .arg("-r")
            .arg(&stage)
            .arg("-o")
            .arg(&dist),
    )?;
    // pkg names it name-version.pkg; renamed as the other installers are,
    // with FreeBSD's major version (FreeBSD:15:amd64): it installs there.
    let major = abi.split(':').nth(1).unwrap_or_default();
    let pkg = dist.join(dist_name(&format!("freebsd{major}"), "pkg"));
    std::fs::rename(dist.join(format!("pawshell-{VERSION}.pkg")), &pkg)?;
    println!("{}", pkg.display());
    Ok(())
}

/// The files under `dir`, as paths relative to it (`bin/pawshell`).
#[cfg(target_os = "freebsd")]
fn list_files(dir: &Path, prefix: &str, files: &mut Vec<String>) -> anyhow::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = format!("{prefix}{}", entry.file_name().to_string_lossy());
        if entry.file_type()?.is_dir() {
            list_files(&entry.path(), &format!("{name}/"), files)?;
        } else {
            files.push(name);
        }
    }
    Ok(())
}

/// The packages whose libraries `binary` links itself (its `NEEDED`
/// entries, not what those pull in): (name, origin, version). The base
/// system's own (/lib, /usr/lib) are no package's.
#[cfg(target_os = "freebsd")]
fn linked_packages(binary: &Path) -> anyhow::Result<Vec<(String, String, String)>> {
    let dynamic = command_output(Command::new("readelf").arg("-d").arg(binary))?;
    let needed: Vec<&str> = dynamic
        .lines()
        .filter(|l| l.contains("(NEEDED)"))
        .filter_map(|l| l.split_once('[')?.1.split_once(']').map(|(n, _)| n))
        .collect();
    // Where each is found: `name => path`.
    let found = command_output(Command::new("ldd").args(["-f", "%o %p\n"]).arg(binary))?;
    let libraries = found.lines().filter_map(|l| {
        let (name, path) = l.split_once(' ')?;
        needed.contains(&name).then_some(path)
    });
    let mut deps: Vec<(String, String, String)> = Vec::new();
    for library in libraries.filter(|l| l.starts_with("/usr/local/")) {
        // `pkg which -q` names the owner as name-version.
        let owner = command_output(Command::new("pkg").args(["which", "-q", library]))
            .with_context(|| format!("no installed package has {library}"))?;
        let dep = installed(&owner)?;
        if !deps.contains(&dep) {
            deps.push(dep);
        }
    }
    Ok(deps)
}

/// A package by name, as installed, else as the repository has it.
#[cfg(target_os = "freebsd")]
fn package(name: &str) -> anyhow::Result<(String, String, String)> {
    installed(name).or_else(|_| {
        let line = command_output(Command::new("pkg").args(["rquery", "-U", "%n\t%o\t%v", name]))
            .with_context(|| {
            format!("package {name}: neither installed nor in a repository")
        })?;
        split_package(line.lines().next().unwrap_or_default(), name)
    })
}

/// An installed package (`name` or `name-version`): (name, origin, version).
#[cfg(target_os = "freebsd")]
fn installed(name: &str) -> anyhow::Result<(String, String, String)> {
    let line = command_output(Command::new("pkg").args(["query", "%n\t%o\t%v", name]))?;
    split_package(&line, name)
}

#[cfg(target_os = "freebsd")]
fn split_package(line: &str, name: &str) -> anyhow::Result<(String, String, String)> {
    let mut fields = line.split('\t').map(str::to_string);
    match (fields.next(), fields.next(), fields.next()) {
        (Some(n), Some(o), Some(v)) if !n.is_empty() => Ok((n, o, v)),
        _ => bail!("package {name}: unexpected pkg output {line:?}"),
    }
}

/// A double-quoted UCL (JSON) string.
#[cfg(target_os = "freebsd")]
fn ucl_string(value: &str) -> String {
    let mut out = String::from('"');
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Runs a command and returns its standard output, trimmed; fails on a
/// non-zero exit or no output.
#[cfg(target_os = "freebsd")]
fn command_output(cmd: &mut Command) -> anyhow::Result<String> {
    let out = cmd
        .output()
        .with_context(|| format!("cannot run {cmd:?}"))?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() || text.is_empty() {
        bail!(
            "{cmd:?} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(text)
}

/// Copies a folder and everything in it.
#[cfg(all(unix, not(target_os = "freebsd")))]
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
