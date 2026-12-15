# Desktop settings: what PawShell follows, and what it tells apps

On Windows there is one place for the look (the registry) and PawShell
follows it. On freedesktop systems (Linux, the BSDs) the same things live in
several places at once: the XDG desktop portal, the stores of whatever
desktop environments are installed (GNOME's GSettings, KDE's `kdeglobals`,
Xfce's xfconf), toolkit files (`gtk-3.0/settings.ini`), the X server's own
configuration. This document is the plan for choosing among them with no
configuration at all, and for telling X apps the result.

Background research: `docs/research/xsettings-appearance.md` (branch
`research/xsettings-appearance`; written before `paw-xserver` got its
XSETTINGS manager, so its "current state" section is out of date).

## Principles

1. **Zero configuration.** Installed, it looks and behaves the way the user
   already has their desktop: their theme, icons, fonts, background,
   keyboard layouts, display modes, terminal, the apps they pinned.
2. **The user's explicit setting wins.** Anything set in PawShell's
   `config.toml` (or `session.env`) is used as it is; what follows is only
   what `auto`, the default, does.
3. **The most encompassing source first.** For each setting, `auto` takes
   the first source, in this order, that has a value:
   1. the platform's own setting (Windows' registry; on freedesktop systems
      the X server's configuration: keyboard layouts, display modes);
   2. a freedesktop/XDG standard (the portal's `org.freedesktop.appearance`,
      `mimeapps.list`, `xdg-terminal-exec`, the icon and cursor theme
      specifications);
   3. the store of the user's *home desktop* (below);
   4. toolkit files (`gtk-3.0/settings.ini`, written by KDE's
      kde-gtk-config, lxappearance, nwg-look);
   5. PawShell's defaults.

   "No preference" is not a value: the portal's `color-scheme` 0, an accent
   colour out of range, a key that is not set, all fall through to the next
   source.
4. **Changed where it comes from.** Each value is followed from a level
   where the user can change it, and PawShell's own commands open that
   level: *Change Wallpaper…*, *System Settings…*, the file manager, the
   terminal are the tools of the source being followed (KDE's when KDE is
   the home desktop, PawShell's `config.toml` when the value is set
   there). The user sees what PawShell follows by what it opens, with no
   documentation, and a change made there shows up at once.
5. **Rarely wrong, rarely configured.** Most machines have one or two
   desktops and it is clear which is used; the setting is for the rest (a
   self-made session, a platform with no such level).
6. **One place.** Finding things and choosing among them is one module;
   nothing else in the project knows of KDE, GNOME or their files (see
   *Code*).

## The home desktop

The desktop environment the user actually works in, whose settings PawShell
follows where there is no standard. `config.toml`: `home = "auto"` (the
default), or `kde`, `gnome`, `xfce`, `none`.

`auto`:

1. **Candidates**: desktops with traces of *their session* having run,
   files written by the session manager or the desktop's shell only, not by
   its apps:
   - KDE Plasma: `~/.config/ksmserverrc` (written at logout),
     `~/.config/plasma-org.kde.plasma.desktop-appletsrc`,
     `~/.local/share/kactivitymanagerd/`;
   - GNOME: `~/.local/share/gnome-shell/`;
   - Xfce: `~/.cache/sessions/xfce4-session-*`,
     `~/.config/xfce4/xfconf/xfce-perchannel-xml/xfce4-panel.xml`;
   - Cinnamon, MATE, LXQt: the same kind of file, added when needed.
2. **The most recent one** of those wins. While the user is in PawShell
   these traces do not move, so the choice is stable; if they spend a
   session in GNOME and come back, GNOME's traces are newer and PawShell
   follows GNOME from then on.
3. **No traces** (a new user): the one desktop installed (its session files
   in `xsessions`/`wayland-sessions`), if exactly one; otherwise `none`.
4. The choice and its reason are logged ("home desktop: KDE, ksmserverrc
   2026-12-14 22:17") and shown by `pawshell --inventory`.

What does not work, and why it is not used:
- the display manager's last session: once PawShell is installed, it is
  PawShell;
- modification times of `kdeglobals` or `~/.config/dconf/user`: any KDE or
  GTK app rewrites them while saving its own state, also inside PawShell.

## What comes from where

| Setting | Sources, in `auto`'s order |
|---|---|
| Light or dark, accent, contrast, reduced motion | portal `org.freedesktop.appearance` → home desktop → `gtk-application-prefer-dark-theme` → light, `paw_core::DEFAULT_ACCENT` |
| GTK theme, icon theme, font, cursor theme and size | home desktop (through the portal's namespace for it where its backend answers: `org.gnome.desktop.interface`, `org.kde.kdeglobals.*`) → `gtk-3.0/settings.ini` → Adwaita, `hicolor`, fontconfig's `sans-serif` |
| DPI, font smoothing | X server (`Xft.dpi` set by the user, RandR) → home desktop → 96 |
| Background | home desktop (GNOME `org.gnome.desktop.background`, Plasma's `appletsrc`, Xfce's `xfce4-desktop`) → a colour |
| Keyboard layouts | X server configuration (left alone when it sets them) → home desktop (GNOME `input-sources`, KDE `kxkbrc`, Xfce) |
| Display modes | X server → home desktop (KScreen, GNOME `monitors.xml`, Xfce `displays.xml`) |
| Default apps | `mimeapps.list`, with the home desktop's `<desktop>-mimeapps.list` |
| Terminal | `xdg-terminal-exec` → home desktop's setting → its own terminal, if installed → any |
| Settings app, polkit agent | the home desktop's → any installed |
| Dock, first start only | the home desktop's panel (GNOME `favorite-apps`, Plasma's task manager launchers or its defaults) → most used apps (`kactivitymanagerd`, `gnome-shell/application_state`) |
| Power, network, sound | logind → ConsoleKit2 → shutdown(8); NetworkManager → ifconfig; PulseAudio/PipeWire → OSS (done) |

## What PawShell tells apps

Toolkits listen on different channels (research, section 2): GTK on X11
reads XSETTINGS only (not the portal); Qt and Chromium read the portal; Qt,
winit and GPUI read DPI from `RESOURCE_MANAGER` and XSETTINGS.

- **XSETTINGS.** PawShell owns `_XSETTINGS_S0` in its session, as
  `paw-xserver` does on Windows, and publishes the resolved values. Only
  keys with a real source are published: a key left out lets GTK take its
  own (`settings.ini`), where a made-up default would override it. Dark
  mode for GTK on X11 is a theme name (`Adwaita-dark`, `Breeze-Dark`), so
  the theme is paired with its dark variant when one is installed.
  Configurable (`x11.xsettings`): `auto` owns the selection when no one
  else does (a desktop's own daemon started from `session.env` keeps it),
  `on` takes it over, `off` never.
- **`RESOURCE_MANAGER`.** `Xft.*` and `Xcursor.*`, merged into what `xrdb`
  loaded: a key the user set in `~/.Xresources` is theirs and stays.
- **`XDG_CURRENT_DESKTOP`** after the home desktop (the session script
  asks `pawshell --desktop`): `KDE:PawShell` with Plasma, KDE first so
  that the portal takes Plasma's `kde-portals.conf` and Qt KDE's platform
  theme; `PawShell:GNOME` otherwise, with `pawshell-portals.conf` (GTK's
  backends). `xdg-mime` takes its `mimeapps.list` from it, apps their
  `OnlyShowIn`.
- **The window manager's look**: Openbox's theme from the same values, not
  from a separate `gsettings monitor` in the script *(done: the theme
  `PawShell` written by the shell in the home desktop's frame colours, its
  title buttons and font)*.

Changes: the portal's `SettingChanged`; the home desktop's files and
`settings.ini` by modification time, polled cheaply (as the Trash is).

## Code

- `paw-x11::xsettings`: the XSETTINGS and `RESOURCE_MANAGER` encoding
  (moved from `paw-xserver`, which uses it from there) and the selection
  owner on a real X server.
- One module for freedesktop desktops (`paw-freedesktop::home`), in two
  layers:
  - **Inventory**: facts only. Desktops installed, their session traces and
    when, their stores; services that answer (portal and its backends,
    logind or ConsoleKit2, NetworkManager, a PulseAudio server, hardware or
    software OpenGL); programs found per role (terminals, settings apps,
    polkit agents, screen lockers, compositors, window managers).
  - **Choice**: a pure function of the inventory and the user's settings:
    the home desktop and why, the resolved settings each with its source,
    the programs to run.
  Its interface is the inventory, the choice and a watcher that reports
  changes of resolved values. Everything else reads the choice; adding a
  desktop is a file inside the module.
- Tests build a temporary `HOME` (and `PATH`) with trace files of chosen
  ages and check the choice: only KDE; GNOME newer than KDE; no traces and
  one desktop installed; no traces and several.
- `pawshell --inventory` prints both layers, each value with its source.

## Steps

1. *(Done.)* XSETTINGS encoding into `paw-x11`; `Look`'s values optional; PawShell
   owns `_XSETTINGS_S0` in its session and publishes the appearance it
   reads today. *(The script still starts `gsd-xsettings` where it is
   installed; `auto` then leaves the selection to it.)*
2. *(Done.)* Reading through the portal (`org.freedesktop.appearance`, then the home
   desktop's namespace), before `gsettings`. Seen on FreeBSD without a
   Plasma session: KDE's backend announced a new colour scheme in its own
   namespace (`org.kde.kdeglobals.General`) but kept `color-scheme` at its
   old value; any change makes PawShell read the standard keys again, and
   step 3 derives light or dark from KDE's scheme itself when KDE is home.
3. The home desktop *(done: KDE and GNOME, `desktop.home`)*; settings
   from its store *(done: KDE's colour scheme, accent and font come before
   the portal, whose KDE backend misses changes outside Plasma)* and
   `settings.ini`; `XDG_CURRENT_DESKTOP` *(done)*; the script stops
   starting `gsd-xsettings`; GNOME's packages optional *(done for the
   FreeBSD package)*.
4. Background *(done: Plasma's `appletsrc`; PawShell answers
   `org.kde.plasmashell` where Plasma's shell does not run, so System
   Settings' Wallpaper page and `plasma-apply-wallpaperimage` work)*,
   keyboard, display modes, terminal and dock from the home desktop;
   Openbox's theme *(done)*.

Open questions: Linux (GNOME's traces, Wayland sessions, systemd's user
services) gets its own testing session.
