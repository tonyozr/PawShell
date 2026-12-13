# PawShell architecture

## Principles

1. **Minimal.** A menu bar and a dock. Everything else must earn its place.
2. **Immaterial chrome.** Neither surface reserves screen space; windows can
   use the whole screen. The menu bar lives *under* windows, the dock *above*.
3. **Native underneath, one look on top.** GPUI draws everything; each
   platform is reached through its own classic APIs (Win32, X11/EWMH), not
   through a lowest-common-denominator toolkit.
4. **Backends are peers.** Several windowing systems can feed the same dock at
   once: on Windows, X11 apps (VcXsrv, Xming, Cygwin/X) sit next to native ones.
5. **A shell, not a window manager.** Moving, snapping and tiling windows is
   the platform's business, and differs between platforms. PawShell does not
   reimplement it; it hosts the platform's own services so that they keep
   working. On Windows, hosting the immersive shell brought back Snap (drag a
   window to an edge, the preview of where it lands) with no code of ours.

## Data flow

```
 ┌─────────────┐   ShellEvent    ┌──────────────┐  observe  ┌──────────────┐
 │ paw-win32   │ ──────────────▶ │              │ ────────▶ │ DesktopView  │
 │ tracker thr │                 │  ShellState  │           │ (menu bar)   │
 ├─────────────┤  async channel  │  (GPUI       │           ├──────────────┤
 │ paw-x11     │ ──────────────▶ │   entity)    │ ────────▶ │ DockView     │
 │ event thr   │                 │              │           │              │
 └─────────────┘                 └──────────────┘           └──────────────┘
        ▲            WindowBackend::activate / close / menu_items / invoke_menu ...  │
        └──────────────────────────────────────────────────────────────┘
```

- Each backend runs its own thread and reports `ShellEvent`s
  (`WindowUpserted`, `WindowRemoved`, `ActiveChanged`, `AppearanceChanged`).
- `ShellState` merges them, groups windows into apps (`AppId`), matches apps to
  pins, and caches icons (fetched on background threads).
- Commands go back through the `WindowBackend` trait, routed by the
  `BackendKind` in each `WindowId`.

## Shell surfaces

Both surfaces are ordinary GPUI windows that are then given a *role* by the
platform layer (`paw-shell/src/platform.rs`):

| role    | Win32                                                                  | X11                                  |
|---------|------------------------------------------------------------------------|--------------------------------------|
| Desktop | tool window, `WS_EX_NOACTIVATE`, subclassed to stay at the bottom of the z-order (just above Explorer's desktop in companion mode), `MA_NOACTIVATE` | `_NET_WM_WINDOW_TYPE_DESKTOP`, below |
| Dock    | topmost tool window, `WS_EX_NOACTIVATE`; larger than the pill (room above for names, hops, magnification), its window region cut down to the pill while nothing happens there, so it never catches clicks meant for windows beneath | `_NET_WM_WINDOW_TYPE_DOCK`, above   |
| Menu    | topmost tool window, rounded and shadowed by DWM, activated (menus, Apps, sound panel) | override-redirect pop-up |
| Banner  | like Menu, but `WS_EX_NOACTIVATE`: never takes the keyboard (notifications) | override-redirect pop-up |

No strut / app-bar registration, by design.

### Glass

The system's blur cannot be used: without Explorer, accent-policy blur and
acrylic come out as a black or grey slab (checked on Windows 11 26300 with
every window style combination), and DWM system backdrops sample the
wallpaper texture Explorer provides. So the glass is drawn: the blurred
wallpaper beneath (`frost.rs`), a tint, a sheen and a rim. Windows under the
dock do not show through it. A live blur would mean capturing the screen
under the dock (Windows.Graphics.Capture, with the dock excluded from
capture) and blurring it ourselves: possible, not done.

### Folders and the Trash

Past a second line at the end of the dock: folders (`dock.folders`,
Downloads by default) and the Trash (`dock.trash`). A click on a folder
lists what is in it, newest first, in an ordinary menu (a stack, but as a
list), with "Open" at the bottom. The Trash shows the system's own icon,
empty or full (Windows: `SHGetStockIconInfo` + `SHQueryRecycleBin`, checked
every two seconds; freedesktop: `~/.local/share/Trash/files`). Folders are
added from the dock's own menu (a right click on the dock), with the
system's folder dialog.

### Full-screen apps

The dock slides away while a full-screen app is in front on its screen,
as the taskbar does. Windows: the foreground window covers its whole
monitor and has no title bar (maximized windows keep theirs and, with no
taskbar, cover the screen too), or `SHQueryUserNotificationState` reports a
Direct3D full-screen app or presentation mode. freedesktop: the active
window has `_NET_WM_STATE_FULLSCREEN`. Checked four times a second; the
menu bar lives in the desktop window at the bottom of the z-order, so
full-screen windows cover it anyway.

### Drag and drop between windows

GPUI's drag and drop stays inside one window, so moving things between
the shell's windows is the shell's own (`drag.rs`): the window a drag
starts in holds the pointer (moves and the release come to it, also
outside its bounds, through a window-wide listener), reports them to the
shared `Drags` entity, and a small ghost window carries the picture under
the pointer. The dock observes it: room opens where the app would land, and
it takes the drop. Dock icons reorder by dragging, leave the dock when
dragged off it ("Remove", then a puff), and running apps are pinned by
dropping them among the pinned ones; apps from the Apps window are pinned
by their `shell:AppsFolder` id and matched to their windows by the
executable behind it (a shortcut's target, a known-folder path, or a Store
package's manifest). Control Center items go back to the menu bar when
dragged out of the panel.

## Windows specifics

- **Window tracking**: `SetWinEventHook` (out of context) on foreground,
  minimize, create/show/hide/destroy, name change and cloak events. Works with
  and without Explorer. Taskbar rules: visible, unowned or `WS_EX_APPWINDOW`,
  not a tool window, not DWM-cloaked. UWP frames are resolved to the real app
  process through their `CoreWindow` child.
- **Identity**: `AppId` = image path. Pins also match by executable file name
  (System32 `notepad.exe` launches the packaged Notepad).
- **Icons**: `IShellItemImageFactory` (large alpha icons); packaged apps via
  their AppUserModelID in `shell:AppsFolder`; `WM_GETICON` as a fallback.
- **Global menu**: `GetMenu` of the active window. Before reading a submenu,
  PawShell sends `WM_INITMENU`/`WM_INITMENUPOPUP` to the app so it can update
  the enabled and checked state. The submenu is then read into
  `paw_core::MenuItem` and drawn by GPUI (`paw-shell/src/menu.rs`). The
  chosen id is posted back as `WM_COMMAND`. A low-level mouse hook, active
  only while a menu is open, closes the menu on clicks in other apps.
  The bar is never empty: besides the app's own menus the shell adds
  (`desktop.rs`, `bar_titles`) a Window menu before Help when the app has
  none (Minimize, Zoom, the app's window-menu commands, its windows, Bring
  All to Front), and a Help menu when it has none (the app's help through
  F1, a web search). Help, the app's own or ours, holds menu search, which
  finds the commands of every menu, the shell's included, and About (the
  version resource, Show in File Explorer). The app menu (its bold name)
  gets the jump list's tasks and categories, Hide, Hide Others, Show All,
  Quit. A right click on the desktop opens the same menus as one menu at
  the pointer, as NeXTSTEP did (`AppMenus::as_one_menu`; the app's titles
  come whole from `WindowBackend::menu_all`). What it needs besides the menu bar comes from
  `WindowBackend::menu_extras`, read in the background when a window gets
  the focus (`paw_win32::menu_extras`): the window ("system") menu's
  non-standard commands, sent back as `WM_SYSCOMMAND` (Chrome puts "New
  tab", "Task manager" there); the jump list in
  `Recent\CustomDestinations` whose links start the app's executable (the
  newest such file), run with ShellExecute; and the executable's version
  resource. Their command ids carry a tag above 32 bits.
- **Shell mode** (no Explorer): `SetShellWindow`, `ARW_HIDE` for minimized
  windows, full-screen work area.
- **Notification area** (shell mode): our own `Shell_TrayWnd` receives
  `Shell_NotifyIcon` (`WM_COPYDATA`). Icons are drawn from a 32 px copy where
  one exists (the icon's resource, or the executable's icon when the tray
  icon is just that), toned down until hovered. Each icon has a stable key
  (`exe#uid` / `exe#{guid}`); the order of status items is kept in
  `menubar.status_order` and changed by dragging them.
- **Sound** (`paw-win32/src/audio.rs`): Core Audio for volume and mute of the
  default output; the output is switched through `IPolicyConfig` (the
  undocumented interface Windows' own settings use).
- **Control Center** (`paw-shell/src/control.rs`): radios (Wi-Fi,
  Bluetooth) through `Windows.Devices.Radios`, the network in use through
  `NetworkInformation`, now playing through the system media transport
  controls (`paw-win32/src/controls.rs`); Do Not Disturb holds back banners.
  App icons dragged onto its menu bar icon become tiles of their own (round
  icon, app name, tooltip; a click is the icon's click), listed in
  `menubar.control_center`; small tiles are reordered by dragging
  (`menubar.tile_order`) and dropped on the strip shown while dragging to go
  back to the menu bar. WinRT and COM
  reads run on threads of their own (MTA): GPUI's pool threads may be STA.
- **UWP apps without Explorer**: CoreWindow (UWP) apps, Settings included,
  cannot be activated while Explorer is not the shell: ShellExecute fails
  with `0x80070483`, the activation manager with `0x80040900` (their window
  management is hosted by Explorer). Desktop and full-trust packaged apps
  start fine. With `windows.immersive_shell` (on by default; used only when
  PawShell owns the shell window and Explorer does not provide it) PawShell hosts Windows' own
  immersive shell (`paw_win32::immersive`), and they start. Two things it
  needs besides owning the shell window (`SetShellWindow`): a Taskman
  window forwarding SHELLHOOK messages (as explorer7 does), and
  `CreateWindowInBand` redirected in its modules (`paw_win32::window_bands`):
  window bands above `ZBID_DESKTOP` are refused (`ERROR_ACCESS_DENIED`) to
  any process Windows does not sign as its own, and the immersive shell
  ends the process on that failure. Refused windows become ordinary tool
  windows. A start that ended the process anyway is not retried until a
  newer PawShell is installed (marker `immersive-starting`); what the
  components report goes to `immersive-debug.log`. Without the option,
  "System Settings…" falls back to the Control Panel
  (`platform::open_system_settings`).
- **Appearance**: light/dark (`Themes\Personalize\SystemUsesLightTheme`),
  accent colour (`DWM\AccentColor`), transparency (`EnableTransparency`)
  and high contrast (`SPI_GETHIGHCONTRAST`) are read into
  `paw_core::Appearance` (`paw_win32::appearance`), watched together with
  the wallpaper, and adopted by every surface through `theme`
  (`theme::appearance(window)`, `theme::accent()`, `theme::glass`). Where
  freedesktop (XDG portal `org.freedesktop.appearance`) and macOS keep the
  same is noted in `paw_core::appearance`; not read yet.
- **Wallpaper**: read from `HKCU\Control Panel\Desktop` (`WallPaper`,
  `WallpaperStyle`, `TileWallpaper`; Windows' `TranscodedWallpaper` copy
  when the file is gone) and the colour from `Control Panel\Colors`
  (`paw_win32::wallpaper`). A thread (`paw_win32::appearance::watch`)
  watches those keys, the appearance keys, PawShell's
  per-display key and the folders of the pictures shown (some sources
  rewrite the same file), and reports `AppearanceChanged`. The desktop
  decodes the picture itself (keyed by file and modification time, so a
  rewritten file is shown anew) and places it by its fit; a display may
  have a picture of its own. In shell mode PawShell also registers
  `IDesktopWallpaper` (CLSID_DesktopWallpaper), which Explorer otherwise
  provides and which Settings and apps such as WinDynamicDesktop use
  (`paw_win32::wallpaper_service`): the common picture goes through
  `SPI_SETDESKWALLPAPER`, a single display's to
  `HKCU\Software\PawShell\Wallpapers`. Slideshows are not supported yet.
- **Notifications**: the shell draws its own banners (`paw-shell/src/notify.rs`)
  from `ShellEvent::Notification`, the same on every platform. Windows feeds
  them, in shell mode only, from tray balloons (`NIF_INFO`; a click sends
  `NIN_BALLOONUSERCLICK`) and from the user's toasts, polled with
  `UserNotificationListener` (a click starts the app by its AppUserModelID).
  Unix: the freedesktop notification service, next.

## X11 specifics

- EWMH when a window manager provides `_NET_CLIENT_LIST`; otherwise (VcXsrv in
  multiwindow mode) root children that are viewable and not override-redirect.
- `AppId` = `WM_CLASS` class. Icons from `_NET_WM_ICON`.
- On Unix, GPUI is forced onto X11 (`WAYLAND_DISPLAY` is cleared).
- On Windows, the X server's mirror windows are hidden from the Win32 backend
  while X11 is connected (`x11.server_processes` in the config).

## Platform support

What each feature rests on, per platform. "—" means not there yet; the
roadmap below has the plan. Anything drawn by GPUI (menus, panels, the dock,
banners, Notification Center) looks and behaves the same everywhere; what
differs is where the data comes from and how the shell talks to the system.

| Feature | Windows | freedesktop / X11 |
|---|---|---|
| Hide the dock for full-screen apps | foreground window covers its monitor without a title bar, or `SHQueryUserNotificationState` (D3D full screen, presentation) | active window's `_NET_WM_STATE_FULLSCREEN` (polled; untested) |
| Force Quit (Alt in the dock menu), "Not Responding" | `TerminateProcess` on the window's program (the app behind `ApplicationFrameHost`); `IsHungAppWindow` | — `_NET_WM_PID` + `kill -9`; hang detection by `_NET_WM_PING` |
| Task Manager in the paw menu | `taskmgr.exe` | first found: gnome-system-monitor, plasma-systemmonitor, xfce4-taskmanager, mate-system-monitor, lxtask, a terminal with `top` |
| Ctrl+Shift+Esc opens Task Manager | low-level keyboard hook (shell mode: Explorer is not there to do it) | — passive grab (`XGrabKey`) on the root window |
| Small icons on a plate | shell's 128 px "small icon in a frame" is detected and its frame cut off | — (icon themes give real sizes) |
| Folders in the dock: list (stack), icons in it | `std::fs` + shell icons (`IShellItemImageFactory`) | list works; — icons: icon theme by MIME type |
| Add a folder to the dock | system folder dialog (`IFileOpenDialog`) | — XDG Desktop Portal `FileChooser` (directory) |
| Drag a file out of a folder's list | `SHDoDragDrop` with the shell's data object | — XDND source (needs GPUI's X11 connection) |
| Files dropped on the dock (Trash, folder, app, pin a folder) | OLE drop target (GPUI) | XDND drop target (GPUI) — untested |
| Trash: full/empty icon | `SHQueryRecycleBin` + stock icons `SIID_RECYCLER(FULL)` | state from `~/.local/share/Trash/files`; — icons `user-trash` / `user-trash-full` from the icon theme |
| Trash: open, empty, move files to it | `shell:RecycleBinFolder`, `SHEmptyRecycleBin` (asks), `SHFileOperation` with undo | `xdg-open trash:///`, empties `~/.local/share/Trash` (no question yet), `gio trash` |
| Move files into a dock folder | `SHFileOperation` (move on one drive, copy across; undo) | `mv -n` |
| Notification banners and Notification Center (history, unseen dot) | toasts via `UserNotificationListener` (polled), tray balloons | — sources: our own `org.freedesktop.Notifications` service |
| Theme's background (Settings → Themes) | read from the applied `.theme` file (`Themes\CurrentTheme`) and set, as Explorer would | not applicable (desktops set the background themselves) |
| See-through menus, panels and dock | transparent DirectComposition windows | needs a compositing manager (ARGB visual); without one the background is opaque |
| Pointer left the dock after an external drag | `GetCursorPos` | — `QueryPointer` |

Platform-only fixes worth knowing when porting: banners must be placed
before they are shown (Windows shows a hidden GPUI window at the default
size otherwise); GPUI pop-ups on Windows need the menu role's DWM rounding.

## Roadmap

Near term
- [x] GPUI-drawn menus with the same look on every platform; hover-to-switch
      between menu titles; keyboard navigation; close on outside click.
- [x] Session chooser `pawsession` (see SESSION.md); logon-screen provider later.
- [x] Tray: own `Shell_TrayWnd` in shell mode, `Shell_NotifyIcon`, balloons;
      drag to reorder. StatusNotifierItem/XEmbed on X11 next.
- [x] Volume and output device in the menu bar (Windows).
- [x] Control Center: radios, network, Do Not Disturb, keyboard, sound, now
      playing; app icons as tiles, reorderable. Next: Wi-Fi network list,
      Bluetooth devices, display brightness, album art.
- [x] Notification banners; Windows toasts and balloons as sources.
- [x] Start UWP (CoreWindow) apps in shell mode (Settings, Calculator):
      `windows.immersive_shell` (on by default) hosts Windows' own immersive
      shell (`paw_win32::immersive`: CImmersiveShellBuilder from
      twinui.pcshell.dll → IImmersiveShellController::Start, which requires
      the process owning the shell window).
- [ ] Immersive shell: the frame's positioner still reports access denied
      (window sizing/snapping of UWP frames).
- [ ] Appearance and wallpaper on freedesktop (XDG portal Settings:
      `org.freedesktop.appearance`; wallpaper from the desktop's settings or
      the root window pixmap) and macOS.
- [ ] Windows wallpaper slideshow and Spotlight through our
      `IDesktopWallpaper`.
- [ ] Notifications on Unix: `org.freedesktop.Notifications` service.
- [x] Notification history (Notification Center behind the clock).
- [ ] Notification actions and replies; history kept across restarts.
- [x] Dock: names on hover, launch feedback, drag to reorder/pin, folders
      and Trash, file drops, hiding for full-screen apps, Force Quit.
- [ ] Dock on Unix: the "—" rows of the platform table above (Force Quit,
      folder picker, drag out, Trash icons, file icons, Ctrl+Shift+Esc).
- [ ] Dock autohide (a setting); reveal at the screen edge in full screen.
- [ ] Real "liquid glass": Windows.UI.Composition backdrop brush with a
      rounded clip, instead of the accent-policy blur.
- [ ] Global menu for X11: `com.canonical.dbusmenu` / AppMenu registrar.
- [ ] Global menu for non-HMENU apps via UI Automation (menu bars of
      WinForms/WPF/WinUI/UWP, Office); jump lists of packaged apps; recent
      documents (AutomaticDestinations) by AppUserModelID.
- [ ] Multi-monitor polish, display hot-plug, DPI changes.
- [ ] Session menu: lock, sign out, restart, shut down.
- [ ] Freedesktop `.desktop` + icon theme lookup for pins on Unix.

Own X server (later, decided)
- PawShell will embed its **own minimal X server in Rust** instead of
  bundling VcXsrv/XWin: only the functionality real apps need, but fully
  integrated. Rootless: every X top-level window becomes a native window of
  the host (Win32 first), drawn by us; clipboard, focus, DPI and the global
  menu are shared with the host. The existing `paw-x11` client backend stays
  for Unix hosts and as a test harness for the server.

Widgets (later)
- Widgets are small views placed in the menu bar's status area or on the
  desktop. Proposal: each widget is a **WebAssembly component** (WIT
  interface: `render() -> tree`, `on-event`, timers, a narrow host API for
  data sources). The host turns the returned tree into GPUI elements, so
  widgets look native, are sandboxed, and work on every platform. Built-in
  widgets (clock, battery, volume, network) are plain Rust behind the same
  interface.
