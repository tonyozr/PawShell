# PawShell 🐾

A minimal, cross-platform desktop shell: a menu bar on top, a dock at the
bottom, and nothing else. Drawn with [GPUI](https://gpui.rs), integrated with
each platform through its native APIs. X11 is the common protocol across
platforms; Windows is the platform the project grew up on.

- **Menu bar**: immaterial. It is painted on the desktop, *under* every
  window, takes no screen space, and clicking it never steals focus from the
  active app. It shows the active app's name, its **global menu** (classic
  Win32 `HMENU` menus today), and a clock.
- **Dock**: pinned and running apps, a dot under running ones, floating above
  all windows without reserving space. Click to focus (or cycle windows),
  middle-click for a new instance, right-click for windows / pin / hide / quit.

## Run

Requires the Rust toolchain pinned in `rust-toolchain.toml` (rustup installs
it automatically).

```sh
cargo run              # debug build of `pawshell`
cargo run --release
```

On Windows, while Explorer is running, PawShell starts in **companion mode**:
it puts its desktop just above Explorer's and adds the menu bar and dock.
Without Explorer it switches to **shell mode** (registers as the shell
window, hides minimized-window icons, gives windows the whole screen).

To try shell mode for your user only:

```bat
reg add "HKCU\Software\Microsoft\Windows NT\CurrentVersion\Winlogon" /v Shell /d "C:\path\to\pawshell.exe"
```

Sign out and back in. To undo: `Ctrl+Shift+Esc` → *Run new task* →
`explorer`, then `reg delete "HKCU\Software\Microsoft\Windows NT\CurrentVersion\Winlogon" /v Shell`.

## Configure

`%APPDATA%\PawShell\config.toml` (`~/.config/PawShell/config.toml` on Unix)
is written on first start. Edit it, then *🐾 → Reload Settings*.

```toml
[menubar]
# Status items, left to right (drag them in the menu bar to change this).
status_order = ["pawshell:volume", "pawshell:keyboard"]
# Status items kept in Control Center as tiles (drag them onto its icon),
# and the order of its small tiles (drag them around in it).
control_center = []
tile_order = []

[desktop]
# A picture of your own instead of the platform's background (Windows:
# Settings > Personalization), and how it covers the display: fill, fit,
# stretch, tile, center or span.
# wallpaper = 'C:\Pictures\paw.png'
wallpaper_fit = "fill"

[windows]
# Host Windows' immersive shell, which UWP apps (Settings, Calculator,
# Clock) need to start while PawShell is the shell (not when Explorer is).
immersive_shell = true
notifications = true

[dock]
icon_size = 48.0
# Icons grow under the pointer when above 1.0 (off by default, as on
# current macOS).
magnification = 1.0
# Folders at the end of the dock (a click lists what is in them; drop files
# on one to move them there), and the Trash after them.
folders = ['C:\Users\me\Downloads']
trash = true

[[dock.pinned]]
name = "Terminal"
command = "wt.exe"
```

Not every feature exists on every platform yet: see *Platform support* in
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Layout

| crate        | what                                                                      |
|--------------|---------------------------------------------------------------------------|
| `paw-core`   | platform-independent model: windows, apps, events, backend trait, config  |
| `paw-win32`  | Win32 backend: WinEvent hooks, icons, global menu, shell roles, shell mode |
| `paw-x11`    | X11/EWMH backend, pure Rust; works on Unix and against X servers on Windows |
| `paw-ui`     | shared GPUI bits: embedded assets (paw animation), icon conversion        |
| `paw-shell`  | the GPUI app: desktop + menu bar (GPUI-drawn menus), dock                 |
| `paw-session`| `pawsession`: session chooser started instead of Explorer, see docs/SESSION.md |

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for how it fits together
and what comes next.

## Session chooser

`cargo build --workspace`, then `target\debug\pawsession.exe --install` makes the chooser
(PawShell / Explorer / Sign Out) your shell from the next sign-in; `--uninstall` undoes it,
`--preview` just shows it. Details and recovery: [docs/SESSION.md](docs/SESSION.md).

## License

MIT: see [LICENSE](LICENSE).
