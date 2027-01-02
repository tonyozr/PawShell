# PawShell 🐾

A minimal, cross-platform desktop shell: a menu bar on top, a dock at the
bottom, and nothing else. Drawn with [GPUI](https://gpui.rs), integrated with
each platform through its native APIs. X11 is the common protocol across
platforms; Windows is the platform the project grew up on.

- **Menu bar**: immaterial. It is painted on the desktop, *under* every
  window, takes no screen space, and clicking it never steals focus from the
  active app. It shows the active app's name, its **global menu** (classic
  Win32 `HMENU` menus today), and a clock.
- **App activity**: when a program looks at the screen or into another
  program's window, follows what is typed, or types and clicks for you (an AI
  agent, a recorder), or, on Windows, uses the camera or the microphone, a
  coloured pill lights up in the menu bar, left of the status icons. It goes
  quiet, like the other icons, when that is over. Rest on it or click it to
  see who does what to whom, all since the start or the last "Clear". Nobody
  is hindered; PawShell's own programs and widgets are not listed. On Windows
  not every way to copy the screen can be seen: Discord sharing it from a
  sandbox is not.
- **Dock**: pinned and running apps, a dot under running ones (pinned apps
  that run without a window too, on Windows), floating above
  all windows without reserving space. Click to focus (or cycle windows),
  middle-click for a new instance, right-click for windows / pin / hide / quit
  and what the app itself offers ("New Incognito window"; Windows). Hold Alt
  there for Force Quit and to open as administrator.
- **Apps**: every installed app in one grid, those you use more first. Type
  to find apps and files, or pick a category. Right-click an app to keep it
  in the dock, show it in its folder, or hide it, alone or with everything in
  its menu folder.

## Run

Requires the Rust toolchain pinned in `rust-toolchain.toml` (rustup installs
it automatically).

```sh
cargo run              # debug build of `pawshell`
cargo run --release
```

For Desktop Files, build `cargo build -p paw-desktopfiles` in the same profile
as the shell, and for [XStage](https://github.com/tonyozr/XStage), the stage
manager in Control Center, `cargo build -p paw-xstage`; for hot corners,
`cargo build -p paw-corners`. Installers include them all. Click **Desktop Files** in Control Center
to show or hide icons on the primary display. Right-click the tile to choose
files, folders, local disks, external disks, optical media and network volumes.
Enable **Show Hidden Files** to see hidden items at half opacity. Choose
**Unhide** on an item to restore it. For names beginning with a dot,
PawShell remembers a visibility exception and keeps the original name.
Double-click an icon to open it. An expanding copy of the icon confirms the
launch request. Right-click for file actions, the path,
settings or a reset of a manually placed icon. **Add Folder** in the Desktop
menu creates a folder. Right-click a file or folder to rename it or choose
**Move to Folder**. Drag onto a highlighted folder to move into it, or onto
empty space to reposition the icon. The Windows folder action copies across drives.

Drop files from the file manager onto the desktop or a folder. PawShell
tries to move them and skips name collisions. Drag out to another app to
offer a file to it. Drop a folder on the **+** at the right of the dock or on empty
dock space to pin it. You can also choose **Pin to Dock** in its context menu. Drop files
on a dock folder to move them, on an application to open them, or on Trash
to recycle them. Dragging a pinned folder from the dock to Trash only
removes its shortcut. The folder and its contents stay on disk.
Press and hold **Hide** to set the Windows hidden attribute or the FreeBSD
`UF_HIDDEN` flag. Both preserve the name. On FreeBSD, use `chflags nohidden`
with the file path to show it again. Linux keeps the original name and adds
it to the desktop directory’s `.hidden` file. Remove its line to show it again.
Positions are saved relative to the upper-right corner. Returning an icon
to its automatic cell clears its saved position. Hiding or removing
an item clears its saved position. Turning off Desktop Files clears all positions.
Unix shows mounted volumes.

The companion publishes an unmapped X11 window per item on the widget
display. It sends window IDs over stdout and exits when its parent closes
stdin. The GPUI compositor reads titles and previews from X11 and places
icons in free cells beside the widgets.

## Install

The same command everywhere (`cargo xtask`, the Rust way of `make install`):

```sh
cargo xtask install      # release build, installed and set up as a session
cargo xtask uninstall    # back to the system's own shell
```

With make, the same as shortcuts: `make` / `make build` (debug, no run),
`make release` (release build, no run), `make run`, `make install`,
`make uninstall`, `make check` (format, clippy, tests).

- **Windows**: into `%LOCALAPPDATA%\Programs\PawShell` (no admin needed),
  then the session chooser becomes this user's shell from the next sign-in
  (`--no-session`: files only). Run it from inside PawShell too: the running
  copy is moved aside; restart PawShell from the paw menu.
- **Linux/BSD**: runs `packaging/install.sh` (see below; `PREFIX` and
  `--no-session` apply).

### Installers

`cargo xtask dist` (or `make dist`) makes what `make install` does into one
file, in `target/dist`; the *Installers* GitHub workflow builds each, and a
`v*` tag publishes them as a release:

- Windows: `PawShell-<version>-windows-x86_64.msi`, for the current user, no
  administrator. Installs to `%LOCALAPPDATA%\Programs\PawShell` and makes
  the session chooser the user's shell; removing it gives the shell back to
  Explorer. Needs WiX 5 to build (`dotnet tool install --global wix --version 5.0.2`).
- Linux: `PawShell-<version>-linux-x86_64.run`, a shell script with a zip archive
  appended. `sh PawShell-….run` installs (the options of
  `packaging/install.sh` apply, `--uninstall` too); `--extract [DIR]`,
  `unzip` or an archive manager unpacks it.
- FreeBSD: `PawShell-<version>-freebsd15-x86_64.pkg`, an ordinary pkg(8) package (see
  *FreeBSD* under *X11 session* below).

### X11 session (Linux, BSD)

PawShell runs as an X11 session next to a window manager (Openbox by
default) and takes its look, background, icons and apps from the
freedesktop/GNOME settings.

The menu bar and Control Center share a system tray. PawShell hosts
StatusNotifierItem icons on the session bus and legacy XEmbed icons on
the selected X11 screen (Composite, Damage and XFixes required). Right-click
an icon for its menu. Each host starts only if its role is free. Set
`PAWSHELL_COMPANION=1` to leave both roles to another desktop.

The battery comes from UPower, Sleep and the display's brightness from
logind (or ConsoleKit2 for Sleep). What is missing there is not shown.

On Linux (Fedora):

```sh
sudo dnf install gcc gcc-c++ libxcb-devel libxkbcommon-devel libxkbcommon-x11-devel \
  fontconfig-devel freetype-devel wayland-devel vulkan-loader-devel alsa-lib-devel \
  openssl-devel xorg-x11-server-Xorg openbox picom
sudo dnf install xss-lock xsecurelock   # optional: lock on suspend and idle
cargo xtask install                     # = packaging/install.sh: release build in /usr/local
```

Then sign out and pick **PawShell** in the login screen's session list (GDM:
the gear button). `packaging/install.sh --uninstall` removes it.

What the session starts around the shell is in `packaging/pawshell-session`:

- **Openbox** with its own configuration and a theme in the colours of
  GNOME's Adwaita, following light/dark mode. The configuration is copied
  to `~/.config/PawShell/openbox/rc.xml` on first start; edit it there.
- **picom**: rounded window corners, shadows, and see-through dock, menus
  and panels. Without it, everything still works but windows are square
  and nothing is see-through. Its settings: `packaging/picom.conf`; copy it
  to `~/.config/PawShell/picom.conf` to change them.
- The GNOME settings daemon for GTK's look (`gsd-xsettings`), a polkit
  agent, the keyboard layouts from GNOME's settings (Super+Space switches),
  and `xss-lock` if installed.
- The session's systemd target, `pawshell-session.target`: user services
  of a graphical session start with it, among them the desktop portal,
  through which apps learn about dark mode (`pawshell-portals.conf` picks
  its GTK backend).

The session goes with the user's *home desktop* (docs/DESKTOP-SETTINGS.md),
the desktop environment whose settings PawShell follows: as
`config.toml` says (`[desktop] home = "kde"`, `"gnome"`, `"none"`), else
the installed one whose session ran last. With KDE Plasma it calls itself
`KDE:PawShell` (`XDG_CURRENT_DESKTOP`): apps are as in Plasma (its portal
backends, Qt apps with KDE's platform theme), and the background is
Plasma's, changed with System Settings. Otherwise `PawShell:GNOME`: GNOME's
default apps, GNOME Settings and its background apply.

Settings for the session go in `~/.config/PawShell/session.env`, one
`NAME=value` per line:

| Setting | Effect |
|---|---|
| `PAWSHELL_WM=xfwm4` | Another window manager instead of Openbox. |
| `QT_QPA_PLATFORMTHEME=kde` | Qt apps with KDE's platform theme (needs `plasma-integration`) instead of the portal's; the default with KDE Plasma as the home desktop. |
| `PAWSHELL_COMPOSITOR=off` | No compositor (square windows), e.g. if picom misbehaves with your graphics driver. |
| `PAWSHELL_PICOM_BACKEND=glx` | picom's backend. By default GLX (`picom.conf`); `xrender` when the OpenGL is software, as `glxinfo` (mesa-demos) reports, or, without it, when there is no GPU driver: no render node in `/dev/dri`, no `/dev/nvidiactl` (virtual machines): GLX there leaves windows black. In that case picom also repaints the whole screen (`--no-use-damage`): repainting only what changed leaves black patches on some drivers. |
| `PAWSHELL_XRANDR="--output HDMI-1 --mode 2560x1440"` | Display modes at session start, as xrandr's arguments. Without it, KDE Plasma's saved display layout (KScreen) is applied when there is one. |

In a virtual machine, turn on 3D acceleration for the display if you can:
everything is drawn on the CPU otherwise, slowly.

To try it without signing out, nested in a window (a debug build is much
slower than the installed release build):

```sh
cargo build --release -p paw-shell -p paw-desktopfiles
Xephyr :5 -screen 1440x900 &
DISPLAY=:5 GDK_BACKEND=x11 PATH=$PWD/target/release:$PATH \
  env -u WAYLAND_DISPLAY -u DBUS_SESSION_BUS_ADDRESS PAWSHELL_COMPOSITOR=off \
  packaging/pawshell-session
```

In Xephyr picom does not show windows opened after it starts, so the
command above leaves it off.

### Wayland session (Linux, experimental)

An option beside the X11 session, which stays as it is. PawShell brings its
own compositor, `pawland`: no window manager and no picom are needed; title
bars, round corners and shadows are its work. X11 programs run through
PawShell's own X server, as on Windows, not Xwayland: simple ones do,
those that need OpenGL over X do not.

It is built when these are there too:

```sh
sudo dnf install libinput-devel libdrm-devel mesa-libgbm-devel libseat-devel \
  systemd-devel
# optional: lock, lock on suspend, share the screen, pick an area for a screenshot
sudo dnf install swaylock swayidle xdg-desktop-portal-wlr slurp
```

`cargo xtask install` then also adds **PawShell (Wayland)** to the login
screen's session list. To try it in a window of the desktop there is:

```sh
cargo build --release -p paw-shell -p paw-widgets -p paw-compositor
PATH=$PWD/target/release:$PATH packaging/pawshell-wayland-session --window 1440x900
```

Keyboard layouts, the pointer's theme and the touchpad's settings are
GNOME's (from Plasma: layouts and the pointer). In `session.env`:

| Setting | Effect |
|---|---|
| `PAWLAND_SCALE=1.5` | Scale of all displays (0.5 to 4). |
| `PAWLAND_TAP=0`, `PAWLAND_NATURAL_SCROLL=0`, `PAWLAND_MOUSE_NATURAL_SCROLL=1` | Touchpad and mouse, instead of GNOME's settings. |
| `PAWLAND_GPU=/dev/dri/card1` | The graphics card to use. |
| `PAWLAND_NO_PLANES=1` | Everything is drawn in one picture, if the pointer or windows flicker. |

Browsers, OBS and the like share the screen or one window through the desktop
portal when `xdg-desktop-portal-wlr` is installed: PawShell asks what to
share. `grim`, `wf-recorder` and other tools of wlroots' desktops work too.

Not there yet: input methods, choosing modes and places of displays (each gets its preferred mode, side by side).

#### FreeBSD

The same X11 session, with what FreeBSD has in place of
Linux's services: ConsoleKit2 instead of logind (restart and shut down;
shutdown(8) for the `operator` group otherwise), ifconfig(8) instead of
NetworkManager, the kernel's OSS mixer when no PulseAudio or PipeWire
server runs, `kern.proc.pathname` instead of procfs. Everything lives
under `/usr/local`, as packages do.

The FreeBSD way is a package, which pkg(8) tracks, updates and removes:

```sh
pkg install rustup-init pkgconf libxcb libxkbcommon vulkan-loader libglvnd \
  dbus openbox picom setxkbmap xdg-utils \
  libinput libudev-devd seatd mesa-libs libdrm   # these for the Wayland session
rustup-init -y --profile minimal --default-toolchain none   # as yourself
cargo xtask dist                         # = make dist: target/dist/PawShell-<version>-freebsd15-x86_64.pkg
pkg install ./target/dist/PawShell-*.pkg # as root; pkg delete pawshell removes it
```

The Wayland session is there too, but has not been tried on FreeBSD yet. It
needs a KMS graphics driver (drm-kmod), `seatd_enable="YES"` in
`/etc/rc.conf`, and the user in the `video` group; it locks after ten idle
minutes with swaylock and swayidle.

A release build takes about 2 GB of memory per job: with less than that
per CPU, limit the jobs (`export CARGO_BUILD_JOBS=4`), or rustc fails with
"the compiler unexpectedly panicked" once swap runs out.

The package needs from the system (the same text is shown after
installing):

```sh
sysrc dbus_enable=YES                 # D-Bus system bus
sysrc sddm_enable=YES                 # or lightdm, gdm, slim
pw groupmod operator -m <user>        # shutdown(8) without ConsoleKit2
pkg install xautolock i3lock          # optional: lock after ten idle minutes
```

Then pick **PawShell** in the login screen's session list, or run
`startx /usr/local/bin/pawshell-session`. `cargo xtask install` (the
`install.sh` route) works too, asking for root once (`doas`, `sudo` or
`su`), but pkg(8) does not know of what it installs; over an installed
package it stops and says so (`pkg delete pawshell` first).

The port for the ports tree and poudriere is in `packaging/freebsd`; its
README says how to build from it.

### Windows

While Explorer is running, PawShell starts in **companion mode**:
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
# The battery is there on computers that have one.
status_order = ["pawshell:battery", "pawshell:volume", "pawshell:keyboard"]
# The charge in percent beside the battery (also in the battery's menu).
battery_percent = false
# Status items kept in Control Center as tiles (drag them onto its icon),
# and the order of its small tiles (drag them around in it). A tray icon
# moved in is also recorded as [[tray]] (how to start it again); the shell
# starts those that are not already up after sign-in. Its `title` is the
# tile's name: the program's own at first, change it to rename the tile.
# Appearance (paw-theme), XStage (a stage manager) and Hot Corners
# (paw-corners), the last two off until their tiles are clicked, are put
# here once; drag them out to remove them.
control_center = []
tile_order = []
# Drag a status item onto the plus that shows up left of them: a group, with
# a panel of its own. A click on its name or icon there (or a right click on
# it in the menu bar) changes them; items dragged out go back to the menu
# bar, and the last one out removes the group. The corner of a tile resizes
# it; an icon dropped in the middle of another shares its tile. All of it is
# kept as [[menubar.group]], [[menubar.stack]] and [menubar.tile_sizes].

[desktop]
show_files = false
show_hidden_files = false
hidden_categories = [] # files, folders, local, external, optical, network
# A picture of your own instead of the platform's background (Windows:
# Settings > Personalization), and how it covers the display: fill, fit,
# stretch, tile, center or span. HEIC works too, macOS' dynamic wallpapers
# included, wherever the picture was chosen.
# wallpaper = 'C:\Pictures\paw.png'
wallpaper_fit = "fill"
# Of a dynamic wallpaper: automatic (light or dark, as the system is),
# dynamic (by the time of day or the sun), light or dark. Unset, dynamic
# where the file and what is known here allow it.
# wallpaper_mode = "automatic"
# Where you are, in degrees (north and east positive), for wallpapers that
# follow the sun. It is only calculated with, here on this computer.
# location = { latitude = 59.44, longitude = 24.75 }

[pointer]
# Shake the mouse, and the cursor grows until it cannot be missed. Not
# while a mouse button is held, nor in games and other full-screen apps.
shake_to_find = true

[shortcuts]
# Super (the Windows key) as the main key: Super+C copies, Super+Q quits.
# "off" for none. Settings > Keyboard lists them all.
profile = "super"
# Super with other letters and digits goes to the app as Ctrl.
rest_to_app = true
# Programs that get every key as it is.
except = ["vmware", "mstsc"]

# What differs from the profile; empty for none.
[shortcuts.keys]
# minimize-all = "Super+Shift+M"
# hide = ""

[windows]
# Host Windows' immersive shell, which Microsoft Store (UWP) apps need to
# start while PawShell is the shell (not when Explorer is).
immersive_shell = true
# Mica, Windows' window material tinted by the wallpaper, while PawShell is
# the shell; off, it is plain grey.
mica = true
notifications = true

[dock]
icon_size = 48.0
# Icons grow under the pointer when above 1.0 (off by default, as on
# current macOS).
magnification = 1.0
# Blur what is under the dock (Windows only).
blur = true
# Folders at the end of the dock (a click lists what is in them; drop files
# on one to move them there), and the Trash after them.
folders = ['C:\Users\me\Downloads']
trash = true

[apps]
# Put the apps used more first (else all are by name), as the system counts
# them, and find files too.
frequent = true
files = true
# Hidden from the Apps window: apps, by what starts them, and whole folders
# of the menu. A right click there does both, and brings them back.
hidden = []
hidden_folders = ['Administrative Tools']

[[dock.pinned]]
name = "Terminal"
command = "wt.exe"

[x11]
# PawShell's own X server (proof of concept): its windows are the
# platform's, so X clients see, capture and move native windows. "auto"
# starts it when there is no X display; apps started from PawShell get its
# DISPLAY (the default on Windows). "widgets" (the default on Linux and
# BSD) runs it for widgets and Control Center's tray apps only.
server = "auto"
# On Linux and BSD, PawShell's session tells X apps (GTK) the look it
# follows through XSETTINGS: "auto" unless a desktop's own daemon does.
xsettings = "auto"
```

Not every feature exists on every platform yet: see *Platform support* in
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Several monitors

PawShell is designed for a single display. Setups with several monitors work in
a basic way, but they were never a goal: they got little attention and have
hardly been tested on real hardware.

- Every monitor has a wallpaper and a menu bar. The bar shows the app that is,
  or last was, active on that monitor; the status items are the same on all.
- There is one dock. Bring the pointer to the place at the bottom edge of
  another monitor where a hidden dock would come out, and it moves there.
- The overview of a hot corner opens on all monitors at once, each with its own
  windows and virtual desktops. Windows can be dragged from one to another.
- XStage keeps scenes of its own for each monitor.
- Notifications come on the primary monitor.

Known limitation: on Windows a virtual desktop spans all monitors, so they
change desktops together. That is how Windows does it, and PawShell does not
work around it. On X11 each monitor has desktops of its own, and so has each
area of a split screen: PawShell shares out the window manager's, unless that
does it by itself (i3, for one).

## Layout

| crate             | what |
|-------------------|---------------------------------------------------------------------------|
| `paw-core`        | platform-independent model: windows, apps, events, backend trait, config |
| `paw-win32`       | Win32 backend: WinEvent hooks, icons, global menu, shell roles, shell mode |
| `paw-x11`         | X11/EWMH backend, pure Rust; works on Unix and against X servers on Windows |
| `paw-wayland`     | Wayland backend: the client of our compositor, over its socket |
| `paw-compositor`  | `pawland`: the compositor of the Wayland session (Smithay) |
| `paw-xserver`     | own minimal X server whose windows are the platform's (proof of concept) |
| `paw-freedesktop` | freedesktop services: desktop entries, icon themes, notifications, sound, appearance, session |
| `paw-wallpaper`   | wallpaper files: HEIC, macOS' dynamic wallpapers, which picture shows when |
| `paw-pointer`     | shake to find the pointer: what a shake is, how the cursor grows, its picture; the shell's, on any platform |
| `paw-ui`          | shared GPUI bits: embedded assets (paw animation), icon conversion |
| `paw-shell`       | the GPUI app: desktop + menu bar (GPUI-drawn menus), dock |
| `paw-desktopfiles` | desktop directory and volume watcher, X11 previews |
| `paw-xstage`      | `xstage`: the stage manager, from its own repository |
| `paw-corners`     | hot corners and touchpad swipes: a tile, its settings and an overview of windows and virtual desktops (windows are dragged between them), an X client |
| `paw-session`     | `pawsession`: session chooser started instead of Explorer, see docs/SESSION.md |
| `xtask`           | `cargo xtask install` / `uninstall`: the project's tasks |

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for how it fits together
and what comes next.

## Session chooser

`cargo xtask install` makes the chooser (PawShell / Explorer / Sign Out)
your shell from the next sign-in; `cargo xtask uninstall` undoes it.
`pawsession --preview` just shows it. Details and recovery: [docs/SESSION.md](docs/SESSION.md).

## License

MIT: see [LICENSE](LICENSE).
