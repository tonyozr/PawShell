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
| Desktop | tool window, `WS_EX_NOACTIVATE`, subclassed to stay at the bottom of the z-order (just above Explorer's desktop in companion mode), `MA_NOACTIVATE` | managed by the window manager: `_NET_WM_WINDOW_TYPE_DESKTOP`, below, `WM_HINTS` input off |
| Dock    | topmost tool window, `WS_EX_NOACTIVATE`; larger than the pill (room above for names, hops, magnification), its window region cut down to the pill while nothing happens there, so it never catches clicks meant for windows beneath | managed: `_NET_WM_WINDOW_TYPE_DOCK`, above, input off; input shape cut to the pill (SHAPE), and its visible shape too without a compositor |
| Menu    | topmost tool window, rounded and shadowed by DWM, activated (menus, Apps, sound panel) | override-redirect pop-up that takes the keyboard (`SetInputFocus`) and gives it back when it goes |
| Banner  | like Menu, but `WS_EX_NOACTIVATE`: never takes the keyboard (notifications) | override-redirect pop-up |

No strut / app-bar registration, by design.

### Glass

The system's ready-made blur cannot be used: without Explorer, accent-policy
blur and acrylic come out as a black or grey slab (checked on Windows 11
26300 with every window style combination), and DWM system backdrops sample
the wallpaper texture Explorer provides. So menus and panels draw theirs: the
blurred wallpaper beneath (`frost.rs`), a tint, a sheen and a rim.

The dock has live glass on Windows (`paw-win32/src/glass.rs`): a
click-through window right below the dock's, over the same place, in which
Windows.UI.Composition blurs what is under it with a backdrop brush. That
needs neither Explorer nor a screen capture. The edge gathers light in the
colours beneath; the rim, tint and icons are the dock's own, drawn by GPUI.
The pane moves inside its window as the pill does in the dock's, and the
window is hidden when the dock is away for a full-screen app. If it cannot be
made, or `dock.blur` is off, the dock is the plain tinted pane it is on X11.

Known limits: DWM refreshes a backdrop about 40 times a second, whatever the
display does (measured at 240 Hz; nothing in the app changes it), and
backdrop brushes cannot be moved or copied, so the edge does not really
refract. The ways around that which were tried are listed in `glass.rs`; one
of them ran DWM out of memory.

Mica, Windows' window material, is made by DWM from the wallpaper, which
Explorer blurs and hands to it. As the shell PawShell does that
itself (`paw-win32/src/mica.rs`, off with `windows.mica`), through
undocumented calls found on Windows 11 26300; where they are missing, Mica
stays grey. It is redone when a background or the displays change, from the
picture the desktop shows, so it goes with a dynamic wallpaper.

### Wallpapers

Platform code only says *which file* each display shows and how it is laid
out (`paw_core::Wallpaper`), always the original file if there is one. It
does not matter whether it was chosen in PawShell, in Windows, GNOME, Plasma
or through `org.kde.plasmashell`. The rest is shared:

- `paw_wallpaper::Source` opens a file by its content, not its name. HEIC is
  decoded by `heifer` (pure Rust: no system libraries, no codecs from the
  Microsoft Store, the same on FreeBSD), with orientation and colour profile
  applied; the other formats by `image`. Pictures are numbered as Apple's
  metadata does, by their order in the file, which is not the HEIF item ID.
  What a file may ask for is limited (`heif.rs`); if a picture cannot be
  read, the file's primary one shows, else the background colour.
- `metadata.rs` reads macOS' dynamic wallpapers: the XMP properties `apr`
  (light and dark), `h24` (time of day) and `solar` (the sun's height and
  direction) of `http://ns.apple.com/namespace/1.0/`, each a property list
  in base64.
- `choice.rs` says which picture shows and until when, from nothing but the
  look, the time and the place passed to it. The mode the user chose
  (`desktop.wallpaper_mode`) is used if the file offers it.
- `paw-shell`'s `pictures.rs` decides what to read: only the pictures that
  show, each once however many displays show it, off the UI thread, and the
  previous one stays until the next is there. A result that is no longer
  wanted is dropped. The clock in the menu bar, which ticks anyway, looks
  whether the time has come, so waking from sleep, a changed clock or time
  zone need nothing of their own. One reduced copy of the picture serves
  frost, Mica and the menu bar's colour.
- A new background fades in over the old one: 0.8 s, or 2 s for another
  picture of the same dynamic wallpaper. A change during a fade goes on top
  of it; the old pictures are let go when the new one covers them. The glass
  of menus and panels fades along. Mica and the menu bar's text, which
  cannot, change half-way. The first background after the shell starts
  does not fade in: it is read while the rest of the shell starts, and the
  desktop's window opens with it (or without, if that takes over a second).
  Once it is on the screen the menu bar and the dock slide in; if it is not
  read in time they come at once.

Light and dark are the look PawShell itself has (`theme::is_dark`), the
toolkit's where the platform names none.

`solar` needs `desktop.location`; there is no lookup by network, and no
platform is asked for the position. Without it the wallpaper is light or
dark, or shows its primary picture if it has no `apr`. macOS takes a guess
from the time zone instead.

Apple documents none of this. Known from files and from what others found:

- The keys `ap` (`l`, `d`), `ti` (`i`, `t`: fraction of the day) and `si`
  (`i`, `a`, `z`). Not checked against a file of Apple's own by us.
- Which picture `solar` shows: the nearest height of the sun among those for
  this half of the day, measured on macOS 27 by
  [MacDynPaper](https://github.com/cafe-megabyte/MacDynPaper). What it does
  when a file has none for a half is not known; here the other half's serve.
- `h24` before the first entry shows the last one, as if from yesterday; on
  days when the clocks change, entries keep their hours. Both are our
  reading.

### Attention, progress, badges

Three events any backend may send about a window: `WindowAttention` (its
icon hops three times and its dot turns orange until the window is opened;
under Do Not Disturb only the dot), `WindowProgress` (a bar on the icon:
normal, busy, paused, failed) and `WindowBadge` (in the icon's corner, or
laid over the icon). The dock knows nothing of where they come from.

- **Windows** (`paw_win32::taskbar`, shell mode only): `ITaskbarList3`, whose
  calls arrive as messages at the window that the property `TaskbandHWND` of
  `Shell_TrayWnd` names; `FlashWindow` through the shell hook. Messengers that
  draw a count onto their window's icon are covered too: what differs from
  the plain icon is laid over the dock's sharper one; one that differs from
  edge to edge is another logo (ChatGPT's for light and dark), not a count. A window that already
  has a count when PawShell starts shows it only after the icon changes.
  Thumbnail toolbar buttons (`WindowButtons`: players, calls) are rows in the
  dock's menu of the app, by their tooltips; a press goes back as `WM_COMMAND`
  with `THBN_CLICKED`. "Share this window", which Windows 11 puts on other
  apps' windows during a call, is something else: `ShareWindowCommandSource`,
  open only to apps Microsoft allows (a limited access feature), and its
  shell side (`Windows.Internal.Shell.ShareWindow`) is undocumented. Not done.
- **X11, Linux, FreeBSD**: nothing sends them yet. Sources would be
  `_NET_WM_STATE_DEMANDS_ATTENTION` and the urgency hint of `WM_HINTS`,
  `_NET_WM_ICON`, and `com.canonical.Unity.LauncherEntry` on D-Bus (progress
  and counts).

### Apps without windows

A pinned app may run with no window to show: it went to the tray, or works
in the background. It has its dot all the same, and Quit in its menu; a
click starts it again, which brings most such apps' window back. Nothing
tells of such programs, so every two seconds the shell looks which pins'
programs run (`PinMatch::program`). On Windows (`paw_win32::programs`) that
is a process of this session with the program's file name, in its folder or
below (Discord starts the one in its version's folder). For a packaged app
any process from its package that has the app's id counts too (Files leaves
only `Files.App.Server.exe` running), but not for UWP apps, whose helpers
outlive them (the Store's). A pinned `…Starter.exe` or `…Launcher.exe` stands
for the program of that name next to it (`HueSync.exe`). Left out are
Explorer, console programs (the ones running are mostly somebody's tools)
and processes the system has suspended (closed Store apps). Quit closes the
program's windows, hidden as they are, and ends what is left after four
seconds, unless it has opened a window by then, perhaps to ask something.

### The Apps window

One grid without sections: only the order changes. Apps used more come
first, as many as there are, then the rest by name; a query sorts by how well
the name matches, then by use, and files found by name follow the apps. What
is used and found is the platform's to tell; its layout is not taken over,
and recent files are not shown. The chips under the search field filter by
category. An app can be hidden alone or with a folder of the menu, at any
level (`[apps]` in the config; `paw_core::catalog`). With Alt held its menu
is about the files behind the app: Properties of its shortcut (where that
leads) and the shortcut's own folder.

Reading all this takes seconds, so the list and icons are kept on disk
(`apps_cache`, in the user's cache folder): after a restart they are there at
once, and what has changed is replaced as the system answers, the apps used
most first.

On Windows (`paw_win32::usage`, `app_groups`):

- Use is what `UserAssist` in the registry counts: runs, halved every 30
  days since the last. Windows counts what is started with
  `SEE_MASK_FLAG_LOG_USAGE`, which the shell sets. With `Start_TrackProgs`
  off nothing is told.
- Files come from Windows Search, through its OLE DB provider.
- Apps have no categories there. They are guessed from the file types and
  links an app is recommended for, Game Bar's list of games, and Windows' own
  folders of the Start menu; the rest are under Other.
- Uninstall (`uninstall`) starts the uninstaller the app's program
  registered, or removes its package. The program is told by a web app's id,
  a Steam game's number, its folder or its name; where that is not certain,
  and for parts of Windows, the menu has no Uninstall.
- Explorer is what keeps `shell:AppsFolder` up to date. Without it, apps
  missing there are added from the Start menu, and those whose program or
  package is gone are left out. A Store app pinned by its program's path,
  which has the version in it, is followed to its new folder
  (`apps::moved_program`).

On freedesktop systems (`paw_freedesktop::usage`) use is GNOME Shell's
`application_state`, categories (which are the menu's folders too) are the
desktop entries' `Categories`, and files are found by the first there is of
`localsearch`, `tracker3`, `baloosearch6`, `baloosearch` and `plocate`.

### Media keys and players

Keys that no app took are the shell's to act on: Windows tells it with the
shell hook (`HSHELL_APPCOMMAND`), and `paw_win32::app_keys` does the rest:
play, pause, stop, next, previous, wind (or jump ten seconds) in the current
media session; volume and mute; the microphone's mute; mail, music player,
browser, This PC and calculator. Without Explorer not even the volume keys
work by themselves. Eject is no command of Windows': `paw_win32::eject_key`
reads it from the keyboard's reports and opens the optical drives.
Simulated keys come the same way, so remote
controls (HASS.Agent) depend on it. The dock's menu of the app that plays
shows the title with Play/Pause, Next and Previous, from the media session on
Windows and MPRIS elsewhere (`NowPlaying::is_from` finds the app).

On X11 the shell grabs the `XF86` keys (`paw_x11::input`): volume, player,
microphone, eject, brightness (brightnessctl, light, xbacklight or backlight),
overview (LaunchA) and Apps (LaunchB, Search). Untested.

What a key sends is up to the keyboard and its driver, not to PawShell: Apple's
keyboards send F1 to F12 and Fn apart, and the system's driver makes media keys
of them. Linux has it (`hid-apple`), FreeBSD since 15.1 (with Fn; without it by
`hw.hid.hkbd.apple_fn_mode=1`, or `hw.usb.ukbd.apple_fn_mode=1`), Windows with
Boot Camp's driver. Without one they are F1 to F12.

### Keyboard shortcuts

**Super** (shown as ❖) is the key's name here, as on Unix (X11: `Super_L`,
`Mod4`): the Windows key on PC keyboards. The shortcuts with it
(`paw_core::shortcuts`) make it the main key: Super+C copies, Super+Q
quits, Super+M minimizes. Settings > Keyboard lists them and records others;
config.toml (`[shortcuts]`) keeps only what differs from the profile. There is
one profile so far (`super`) besides `off`; the habits of GNOME, KDE Plasma and
Explorer may become others.

`Keymap::find` says what a combination comes to in the app in front: something
the shell does (`Deed`), keys for the app instead, or nothing. By the kind of
app:

- *Ordinary*: editing goes on as Ctrl+C and the like. Other letters and digits
  go as Ctrl as well (`rest_to_app`).
- *Tabbed* (browsers, editors): Super+W is Ctrl+W, elsewhere it closes the
  window.
- *Terminals*: Super+C is Ctrl+Shift+C (consoles: Ctrl+Insert), and what would
  do harm there (Ctrl+Z, S, D) goes nowhere.
- *Except* (`except`: virtual machines, remote desktops): every key as it is.

Combinations without Super are left to apps in full screen.

The platform's own combinations keep working, are not in the list, and are
what menus show where they did: on Windows Super with the arrows, Space, plus,
minus (en and em dash), L, period and Enter. Super+Tab is the platform's
window switcher there (Alt+Tab, held for as long as Super is).

Super tapped alone opens Apps. On Windows the hook (`paw_win32::win_key`, on a
thread of its own) makes the tap look like a combination, or the immersive
shell would open Start as well. It does not see the keys of windows run as
administrator. On X11 (`paw_x11::input`) they are passive grabs, a press that
is not ours is replayed, and keys for the app are typed with XTEST; what the
window manager has grabbed stays its own.

Overview, the app's windows and the desktop are Hot Corners' doing:
`paw-corners --do overview` asks the one that runs, or does it once.
`PAWSHELL_DEMO_SHORTCUTS` turns the shortcuts on in a shell that is not the
login one; the installed one's hook then sees the same keys.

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

### Shake to find the pointer

Shaking the mouse makes the cursor grow (`pointer.shake_to_find`, on by
default), as on macOS. It is a thread of the shell, not a program.

`paw-pointer` has what is the same everywhere. A shake is quick strokes, each
turning back on the one before (`shake.rs`); circles count. The first turn
already starts it, barely, and each next one makes it grow 1.7 times faster
(`growth.rs`): a mistake is hardly seen, six or seven strokes make it 220
logical px tall. The picture (`picture.rs`) starts as the cursor on the screen
and turns into a sharp one: the theme's SVG, a raster one of the theme that is
large enough, or our own arrow or text cursor in the colours of the one shown.

It must not get in the way. Nothing grows

- while a mouse button is held (drawing, dragging); a press sends a grown
  cursor back. Keys do not matter.
- while the cursor is hidden, whether at the start or in the middle of it.
- over a full-screen app, or where a game keeps the pointer to itself. A
  maximized window is not full-screen.

The platform's part draws a click-through window that follows the pointer, and
hides the real cursor meanwhile:

- X11 (`paw_x11::pointer`): XInput 2 raw motion wakes the thread, which then
  asks for the pointer until it rests. `XFixesHideCursor` ends with the
  connection, so a crash cannot leave the user without a cursor;
  `XFixesChangeCursor` would leave every program's cursor changed. A hidden
  cursor is an empty picture; one hidden with `XFixesHideCursor` by others
  cannot be told.
- Windows (`paw_win32::pointer`): `GetCursorPos`, 25 times a second
  at rest and with each frame while moving; no mouse hook. The cursor is hidden
  with `MagShowSystemCursor`, and large pictures come from the `.cur` files of
  the user's scheme. If the shell dies meanwhile, Windows shows the cursor
  again. `examples/shake.rs` tries it without the shell. `system::pointer_confined` tells of games in a window,
  too.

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
by their `shell:AppsFolder` id (or shortcut) and matched to their windows by the
executable behind it (a shortcut's target, a known-folder path, or a Store
package's manifest). Control Center items go back to the menu bar when
dragged out of the panel.

## Windows specifics

- **Window tracking**: `SetWinEventHook` (out of context) on foreground,
  minimize, create/show/hide/destroy, name change and cloak events. Works with
  and without Explorer. Taskbar rules: visible, unowned or `WS_EX_APPWINDOW`,
  not a tool window, not DWM-cloaked. UWP frames are resolved to the app by
  their AppUserModelID, there from the start; the `CoreWindow` child comes a
  second later and is gone while minimized, so it is only the fallback.
- **Identity**: `AppId` = image path. Pins also match by executable file name
  (System32 `notepad.exe` launches the packaged Notepad). A window that names
  another program for the taskbar (an AppUserModelID and a relaunch command)
  is that program's: Steam's windows are `steamwebhelper.exe`'s and say
  `steam.exe`. Only a command without arguments counts: with them it may be a
  launcher's (Sandboxie's `Start.exe /box:…`).
  A window with an id, a name and an icon of its own, started by a command
  that is not its program's, is an app inside another's program (Claude's
  installed artifacts, Chrome's web apps): its id is the AppUserModelID. The
  command is the program's when it starts it or tells a launcher to (Discord's
  `Update.exe`, Sandboxie's `Start.exe`). A web app's window may give the id
  alone: its Apps folder entry has the rest. Pins of Apps folder entries whose
  arguments name an app (`--app-id=…`) are matched by that id too. Force Quit closes such an app's
  window: the process is the other app's.
- **Icons**: `IShellItemImageFactory` (large alpha icons); packaged apps via
  their AppUserModelID in `shell:AppsFolder`; `WM_GETICON` as a fallback.
  Of a packaged app's logo for light and one for dark
  (`altform-lightunplated`, `altform-unplated`) Windows gives the same one
  whatever the theme is: those are read from the package. Icons are read
  again when the theme changes.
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
  `Recent\CustomDestinations`, whose file is named after a CRC-64 of the app's
  AppUserModelID (Chrome has one list for each profile), run with ShellExecute
  or, a Store app's, by activating it; and the executable's version
  resource. Their command ids carry a tag above 32 bits.
- **Shell mode** (no Explorer): `SetShellWindow`, `ARW_HIDE` for minimized
  windows, full-screen work area.
- **Notification area** (shell mode): our own `Shell_TrayWnd` receives
  `Shell_NotifyIcon` (`WM_COPYDATA`). Icons are drawn from a 32 px copy where
  one exists (the icon's resource, or the executable's icon when the tray
  icon is just that), toned down until hovered. Each icon has a stable key
  (`exe#uid` / `exe#{guid}`); the order of status items is kept in
  `menubar.status_order` and changed by dragging them.
  `Shell_NotifyIconGetRect` is answered with where the icon or its tile was
  last drawn, or the point of the click if that was elsewhere: Tauri apps
  ignore clicks on their icon without it. A menu that opens upwards, made
  for a taskbar at the bottom, is moved from the top of the screen to under
  the pointer (`paw-win32/src/popups.rs`).
- **Sound** (`paw-win32/src/audio.rs`): Core Audio for volume and mute of the
  default output; the output is switched through `IPolicyConfig` (the
  undocumented interface Windows' own settings use).
- **Battery** (`paw-shell/src/battery.rs`, `paw-core/src/power.rs`): the
  shell's own status item, there only with a battery, followed through the
  platform's notifications (no polling). Its banners come once at each level
  until the computer is plugged in, and only where nobody else warns:
  not next to Explorer, nor with a desktop's power manager running. The
  last one is shown in Do Not Disturb too. `PAWSHELL_DEMO_BATTERY=25,12,4+`
  pretends a battery at these levels one after another (plus: plugged in);
  with `PAWSHELL_DEMO_MENU=battery` its menu opens.
- **Brightness** (`paw-win32/src/brightness.rs`): a slider in Control
  Center for the monitor the panel opens on, if that answers. Asked once
  per opening, off the UI thread: DDC/CI takes its time.
- **Control Center** (`paw-shell/src/control.rs`): radios (Wi-Fi,
  Bluetooth) through `Windows.Devices.Radios`, the network in use through
  `NetworkInformation`, now playing through the system media transport
  controls (`paw-win32/src/controls.rs`); Do Not Disturb holds back banners
  and stays in step with Windows Focus Assist / Do Not Disturb through
  Quiet Hours Settings (`IQuietHoursSettings`, `paw-win32/src/dnd.rs`).
  App icons dragged onto its menu bar icon become tiles of their own (round
  icon, app name, tooltip; a click is the icon's click), listed in
  `menubar.control_center`; how to start each again is kept as `[[tray]]`
  (like `[[widget]]` for dockapps) and the shell starts them when they are
  not already up after sign-in (`paw-shell/src/companions.rs`). The shipped
  `paw-theme` (light/dark appearance), XStage (`paw-xstage`, a stage
  manager from its own repository) and `paw-corners` (hot corners) are
  pinned once. Small tiles
  are reordered by dragging (`menubar.tile_order`) and dropped outside the
  panel to go back to the menu bar. Tiles lie on a grid four cells wide
  (`paw-core/src/tiles.rs`: places, sizes, stacks, all without UI): an app's
  tile is resized by its corner (`menubar.tile_sizes`), and icons dropped on
  the middle of another share its tile (`[[menubar.stack]]`).
- **Virtual desktops** are the platform's: the shell follows them and has
  none of its own. A window of another desktop stays in the model, marked
  `WindowInfo::elsewhere`: its app keeps its place, menus and badge in the
  dock, and what acts on the windows in view (Bring All to Front, minimized
  windows, which one a dock click brings) leaves it out.
  On Windows (`paw-win32/src/desktops.rs`) the list, names and current one
  are read from Explorer's registry key, which is watched; a window's
  desktop comes from `IVirtualDesktopManager`, asked on an MTA thread of
  its own (on the tracker's STA thread the call pumps messages and
  re-enters it); switching is Win+Ctrl+arrow, as no documented call does
  it. Windows slides the whole screen sideways meanwhile, unless its
  animations setting (`SPI_SETCLIENTAREAANIMATION`) is off as the change
  starts: `without_sliding` turns it off for a moment, not saved and not
  announced. The user's own Win+Ctrl+arrow still slides. A window that got
  its taskbar button only after it was shown (Discord's) is on no desktop,
  so on all of them, until the taskbar sees to it: `desktops::settle` does,
  when `ITaskbarList::AddTab` tells of the button. Windows cloaks the
  windows of other desktops, which is how the
  tracker tells them from hidden ones. Without Explorer nobody gives the
  focus to a window after a switch, so the shell does. On X11 it is
  `_NET_CURRENT_DESKTOP` and `_NET_WM_DESKTOP`. To bring a window of another
  desktop forward, that desktop is asked for first: for
  `_NET_ACTIVE_WINDOW` alone Openbox stays and marks the window as urgent.
  Our X server passes them on to X clients by EWMH
  (`paw-xserver/src/server/desktops.rs`): `_NET_NUMBER_OF_DESKTOPS`,
  `_NET_DESKTOP_NAMES`, `_NET_CURRENT_DESKTOP`, `_NET_SHOWING_DESKTOP` and
  `_NET_WM_DESKTOP`, with the messages that change them. A client adds
  desktops by asking for a larger `_NET_NUMBER_OF_DESKTOPS`; a smaller one
  takes the last away. Any other is removed with `_PAW_REMOVE_DESKTOP` (its
  index), listed in `_NET_SUPPORTED` where the platform can do that; on
  other X displays with one monitor only the last one has a cross in the
  overview. Windows
  has Win+Ctrl+D and Win+Ctrl+F4 for it, which work on the desktop shown:
  the server goes there and back, looking after each key whether it took,
  as keys are lost while Windows is still changing desktops. A
  `_NET_WM_DESKTOP` message moves a window; `_NET_WM_ACTION_CHANGE_DESKTOP`
  in `_NET_SUPPORTED` says that it can. Windows' documented call for it
  refuses other programs' windows, so this one thing is asked of the
  immersive shell's internal interface (`paw-win32/src/desktop_views.rs`).
  Its identifiers change between versions: only those tried are used, after
  the desktops it tells are found to be the registry's; on other versions
  windows are not moved. `_NET_CLIENT_LIST`
  has the windows of the current desktop only. A minimized window of another
  desktop that a client maps is restored once the user goes there: Windows
  would switch to it at once. `_PAW_ACTIONS` on the root lists places of the
  shell's own (apps, notifications, lock) and a `_PAW_ACTION` message opens
  one.
- **Desktops of single monitors**: `Native::desktops` may say which monitor
  each desktop is of (`OwnDesktops`). Clients are told the way i3 does it, by
  `_NET_DESKTOP_VIEWPORT` (the corner of each desktop's monitor), and by
  `_PAW_SHOWN_DESKTOPS`, the one each monitor shows. Without these a desktop
  spans all monitors, as on Windows. Hot corners and XStage go by that and by
  RandR's monitors only; they know nothing of the platform.
  `_PAW_ADD_DESKTOP` (a monitor's corner) adds one to a monitor, where
  `_NET_SUPPORTED` lists it.
  Most X11 window managers (Openbox) have only desktops that span all
  monitors. With several monitors, areas of Split Screen included, these are
  shared out (`paw-xserver/src/native/x11/own.rs`): the windows of the
  desktops shown are sticky for the window manager, all others are on their
  own desktop, so one monitor's change moves nothing on the others. The
  window manager's current desktop is the one of the monitor used last.
  `_PAW_DESKTOP` on a window says where it belongs, `_PAW_MONITOR_DESKTOPS`
  on the root whose each desktop is; both outlive a restart of the shell. A
  window moved to another monitor goes to the desktop shown there. Each
  monitor has one desktop at least, so there may be more of them than were
  set up. When a monitor goes, its windows in sight come to the desktop shown
  on the primary one, and its empty desktops are removed. With one monitor,
  or a window manager that has desktops of single monitors itself, or cannot
  move windows between them, nothing of this is done.
- **Hot corners** (`paw-corners`): a plain X client. It draws its overview
  itself, from window pictures (RENDER): Task View is Explorer's and does
  not open without it. Each frame is drawn into a pixmap and copied at
  once; our server keeps the pictures as GPU operations, so moving them is
  cheap. Three root properties of our server are for it:
  `_PAW_DESKTOP_WINDOWS` (the shell's desktop on each monitor: the
  background, and the ground of the previews), `_PAW_CLIENT_LIST_ELSEWHERE`
  (windows of the other desktops, readable though not shown) and
  `_PAW_DOCK_WINDOWS` (room is left for them). Its window has
  `_NET_WM_STATE_BELOW`, so the server keeps it under the docks. It
  covers the screen while the platform changes desktops: only the chosen
  desktop opening out of the panel is seen. On another X display windows of
  other desktops usually have no picture: plates stand in for them.
  Minimized windows are shown too, and are not restored for it: the server
  reads the last picture DWM keeps of them for taskbars, through a cloaked
  window with their thumbnail (`capture_minimized`). A desktop opens with
  all its windows; what a stage manager puts away it does after that.
  In its picture windows are where they are on the screen, or side by side
  if one would be hidden by the others.
  Pictures of other desktops' windows are there as it opens: small ones are
  taken ahead, one at a time after a change of desktops (`album.rs`), and
  new ones take their place while it is open.
  Windows are dragged between desktops, also out of a desktop's picture,
  down to the desktop shown, and onto the plus, which makes a desktop for
  the window. They go to another monitor the same way: its overview draws
  the window too while it is over it, and asks for the window's new place
  and desktop when it is let go of.
- **Touchpad swipes**: `paw-corners` does what swipes of three and four
  fingers ask for, and knows no device: it grabs them on the root with
  XInput 2.4 (`GestureSwipeBegin`, `Update`, `End`), on Xorg as on our
  server. Another client that has them (a desktop's own) keeps them. Where
  they come from is the platform's part of the server
  (`Native::watch_swipes`): on Xorg and in our compositor libinput makes
  them; Windows tells programs only of fingers over their own windows, so
  `paw_win32::touchpad` reads the touchpad's reports (raw input) and
  `paw_core::gestures::Recogniser` makes swipes of them. Windows acts on
  them all the same.
  What the platform's own settings give swipes is a property of our root,
  `_PAW_TOUCHPAD_SWIPES`: on Windows the `PrecisionTouchPad` registry key,
  which is only ever read. Hot Corners' window follows it, or has actions of
  its own. Followed, it does only what the platform leaves undone: Task View
  and Show Desktop are Explorer's. With own actions, those Windows acts on
  too are marked, and a button opens its settings (`_PAW_ACTION_TOUCHPAD`).
  Swiping from desktop to desktop stays the platform's: we neither do it
  nor draw it.
- **Desktops sliding by** (four fingers on Windows) are drawn by the
  immersive shell in a window of its own, from pictures DWM makes of whole
  desktops. It counts on three things Explorer has: the background is what
  windows with the property `DesktopWindow` show, so our desktop has it; the
  taskbar is left out of the pictures (`WCA_EXCLUDED_FROM_LIVEPREVIEW`), so
  the docks are too, and stay where they are; and its window is in a band
  above all others, which we may not use, so `window_bands` puts it right
  under the docks instead. The background slides with its desktop: that is
  how the immersive shell draws it, and it has no setting for that.
- **Groups** (`[[menubar.group]]`): the user's own panels of status items,
  the same view as Control Center with the tiles only, under a name and an
  icon (one of the shell's, a picture, or a program's). Dropping an item on
  the plus shown left of the status items while dragging makes one; an
  empty one goes away. Their tray apps are remembered as Control
  Center's are, but not started with the shell, and a group shows only
  what runs (nothing: its icon hides too).
- **Menus over panels**: a tray program's own menu takes the focus, which
  closes a panel. After a right click on a tile the panel waits instead while
  a new popup of that program is up (`paw-win32/src/popups.rs`), then takes
  the focus back if the pointer is on it and no other window came forward.
  Control Center's WinRT and COM reads run on threads of their own (MTA):
  GPUI's pool threads may be STA.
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
  rewrite the same file), and reports `AppearanceChanged`. A display may
  have a picture of its own; how pictures are read and shown is the same
  on every platform (see [Wallpapers](#wallpapers)). In shell mode PawShell also registers
  `IDesktopWallpaper` (CLSID_DesktopWallpaper), which Explorer otherwise
  provides and which Settings and apps such as WinDynamicDesktop use
  (`paw_win32::wallpaper_service`): the common picture goes through
  `SPI_SETDESKWALLPAPER`, a single display's to
  `HKCU\Software\PawShell\Wallpapers`, with the common picture it was
  chosen beside: when something else changes that one later, it is over.
  HEIC files are written to `WallPaper` directly, as Windows could not
  load them without extensions from its Store, or would keep one still
  picture. Where `WallPaper` names the `TranscodedWallpaper` copy,
  `TranscodedImageCache` (undocumented) says what it was made from, and an
  unchanged original is preferred. Slideshows are not supported yet.
- **Starting programs for others**: a program running as administrator
  starts another as the plain user by asking the shell: the desktop in
  `IShellWindows`, its browser, its view, `Shell.Application`,
  `ShellExecute`. Installers do ("run it now"), and Jottacloud's shortcut.
  In shell mode PawShell registers its desktop there
  (`paw_win32::shell_windows`), only for that. Without Explorer the list is
  kept by a `rundll32` that may outlive the shell and keeps dead entries, the
  oldest found first, so ours is remembered (volatile
  `HKCU\Software\PawShell\ShellWindows`) and the next shell removes it.
- **Notifications**: the shell draws its own banners (`paw-shell/src/notify.rs`)
  from `ShellEvent::Notification`, the same on every platform. Windows feeds
  them, in shell mode only, from tray balloons (`NIF_INFO`; a click sends
  `NIN_BALLOONUSERCLICK`) and from the user's toasts, polled with
  `UserNotificationListener` (a click starts the app by its AppUserModelID).
  The listener does not tell of buttons. Those that open a link are read from
  `wpndatabase.db`, where Windows keeps the toasts (SQLite, undocumented, the
  same ids; opened read-only with Windows' own `winsqlite3.dll`); if that
  fails, the toast is shown without them. Links to files are left out.
  Unix: the freedesktop notification service, next.

## X11 specifics

- EWMH when a window manager provides `_NET_CLIENT_LIST`; otherwise (VcXsrv in
  multiwindow mode) root children that are viewable and not override-redirect.
- `AppId` = the class of the app's desktop entry where the platform finds
  one (its `StartupWMClass`, else its id), so that windows and pins of
  one app agree whatever class a window has (Firefox's are `firefox` or
  `org.mozilla.firefox`, by how it was started); else `WM_CLASS` class.
  Pins made from a window name its entry. Icons from `_NET_WM_ICON`, after the app's
  desktop entry icon where the platform has those (freedesktop).
- On Unix, GPUI is forced onto X11 (`WAYLAND_DISPLAY` is cleared), except
  under our own compositor.
- GPUI makes frameless windows override-redirect and maps them before the
  shell sees them. The desktop and the dock are withdrawn, made ordinary
  (`override_redirect` off), given their type and state, and mapped again,
  so that the window manager manages them (`paw_x11::roles`): an
  override-redirect desktop would cover every window.
  Framed by the window manager, a window's reported position is relative
  to its frame: the dock anchors its menus at where it placed itself.
- Shapes (SHAPE extension): the input shape follows the shell's click
  areas. Without a compositor transparent pixels come out black, so the
  dock's visible shape is its rounded pill, kept up to date while it
  animates; the desktop and the dock keep what is drawn in place on a
  resize (static bit gravity) and leave uncovered parts unfilled. With a
  compositor (`_NET_WM_CM_S0` owned) nothing is cut: the pixels' alpha
  does it.
- The shell's pop-ups take the keyboard while open; the window manager then
  reports no active window, which the tracker ignores while the focus is in
  a window of the shell's own process.
- Global input without grabs (`paw_x11::input`): XInput 2 raw events on the
  root window. Super tapped alone opens Apps; a button pressed outside the shell's windows closes
  menus. The shortcuts are passive grabs, see Keyboard shortcuts.
- Keyboard layouts: XKB (`_XKB_RULES_NAMES` for the list, the group for the
  one in use); the next one by locking the next group.
- Global menus (`paw_x11::appmenu`): the window's properties say where its
  menu is (`_KDE_NET_WM_APPMENU_*`: DBusMenu; `_GTK_*_OBJECT_PATH`: GTK's
  exported menus), or the app registered it with the registrar; the
  platform reads them (`paw_freedesktop::appmenu`).
- On Windows, the X server's mirror windows are hidden from the Win32 backend
  while X11 is connected (`x11.server_processes` in the config).

## Wayland session (`paw-compositor`, `paw-wayland`)

Wayland is a platform like Windows: its programs' windows are the native
ones, and X11 programs reach it through our own X server (`paw-xserver`).
Only PawShell's own compositor is supported: a program on Wayland may not know
of others' windows, and what other compositors offer instead (foreign-toplevel)
has no places, no captures and no shortcuts.

- **Two processes.** `pawland` has the displays, the input and the windows;
  `pawshell` is its client. The shell can crash or restart, and the
  apps stay.
- **Two ways between them.** The shell's surfaces are ordinary ones
  (layer-shell: desktop in the background, dock on top, menus and banners
  above all). All else goes over a private socket (`paw_wayland::ipc`, a
  line of JSON each way): the list of windows, what to do with them, places
  of panels, shortcuts, captures, the clipboard's text. Its path is in
  `PAWLAND_SOCKET`, which the shell takes out of its environment: the apps it
  starts do not get it.
- **Backends** (`backend/`): `drm` (a login of its own: libseat, KMS,
  libinput), `window` (in a window of another desktop), `headless` (tests).
- **Frames** (`frame.rs`, `effects.rs`): title bars for programs that let us
  draw them, with the home desktop's colours and buttons; round corners and
  shadows with `picom.conf`'s measures.
- **Displays** (`displays.rs`): a display can be several outputs, see
  `experiments/split-screen`.
- **Lock** (`lock.rs`): ext-session-lock. The screen stays locked if the locker
  dies.
- **X windows** (`paw-xserver/src/native/wayland.rs`): ordinary windows of the
  shell's process; frameless ones (menus) are layer surfaces placed over the
  socket. The keyboard goes to one of those while its client has grabbed it.

Pictures of the screen for apps are `capture.rs`: `ext-image-copy-capture`
(displays and windows, into memory or video memory) and `wlr-screencopy`.
Any client may take them, as on X11; it is shown (below). The desktop portal
is `xdg-desktop-portal-wlr` on top of that, with `pawshell --share-screen`
as its chooser (`packaging/xdg-desktop-portal/wlr.conf`).

## App activity (`paw_core::activity`)

Who looks into, or acts for, whom. Those who see it call
`activity::report`; the shell (`monitor.rs`) keeps the log and draws the
pills and the panel. A report has the program and those that started it,
read at once: tools such as `xdotool` are gone a moment later, and the agent
behind them is what matters.

| Seen by | What |
|---|---|
| our X server (`server/activity.rs`) | every request: pictures of the root or others' windows (GetImage, CopyArea, RENDER), events sent to them, the pointer warped, windows moved or closed, keys followed on them or on the root (XInput 2 too), the clipboard read without the focus |
| Xorg (`paw-x11/src/watch.rs`) | the same by RECORD, of those requests only, with XTEST, MIT-SHM, Composite and other recorders; not CopyArea of the root (too frequent) |
| `pawland` (`capture.rs`) | pictures of displays and windows. There is no other way in: no virtual keyboard or pointer, no clipboard without the focus |
| D-Bus (`paw-freedesktop/src/watch.rs`) | portals: screen sharing, screenshots, remote control; the accessibility bus: text read, actions, text entered |
| Linux devices (there too) | devices made with uinput (`ydotool`), programs that read a keyboard's device |
| Windows (`paw-win32/src/activity.rs`) | keys, clicks and pointer moves sent by programs; the microphone and the camera; pictures by Windows.Graphics.Capture. Not GDI or Desktop Duplication, nor UI Automation, nor messages sent to windows |

On Windows nobody says who did it, so it is found out:

- **Input** (`activity/injector.rs`): a low-level hook sees that a key was
  injected. The thread that sent it waits inside `SendInput` until the hook
  returns, and the system tells which call a waiting thread is in. The hook
  looks for that thread: the last one first, all of them at most five times
  a second. Programs run as administrator do not let us ask; they stay
  unknown. The Windows components in our own process send keys too: they are
  known as ours, and not shown.
- **Microphone** (`activity/uses.rs`): the audio sessions of the recording
  devices. **Camera**: Media Foundation's sensor activity monitor.
- **Screen**: the user's `CaptureService_…` has a `Composition` object open
  for each Windows.Graphics.Capture session, as long as it lasts
  (`activity/handles.rs`). That the service runs says less: Discord keeps it
  ready. It does not say by whom: those with `GraphicsCapture.dll` loaded
  could, and of them those that made room for pictures
  (`DxgkCompositionObject`) as it began. When there are several, all are named
  ("Discord or Google Chrome"); a tool gone before we looked is unknown.
  Desktop Duplication and GDI are told of nowhere, so such pictures are not
  shown: Discord in a sandbox shares the screen in such a way. They could be
  guessed by signs of single apps (names of threads, calls they wait in); we
  do not: better not to tell than to guess.
- The privacy settings' record in the registry (`ConsentStore`) is not
  used: Windows 11 stopped writing it, and keeps a database only
  administrators read.

`cargo run -p paw-win32 --example activity` prints what is seen, beside a
running shell too.

A pill is in colour while something happens (`Entry::is_now`): what goes on
(a recording, the microphone) is reported every second, and is over 3 s after
the last report; a key, a click or a single picture is news for 8 s.

What a request means is one function for both X servers
(`activity/x.rs`). Not shown (`activity::is_trusted`): PawShell's own
programs, widgets and what widgets start, the window manager and the
compositor, and an app's business with its own processes.

## freedesktop specifics (`paw-freedesktop`)

- **Session** (`packaging/pawshell-session`, listed by display managers
  through `packaging/xsessions/pawshell.desktop`): applies the keyboard
  layouts of GNOME Settings (`setxkbmap`; Super+Space switches when there
  are several), starts `gsd-xsettings` (GTK theme, dark style, fonts), a
  polkit agent, picom and `xss-lock` when installed, the window manager
  (`PAWSHELL_WM`, else Openbox, xfwm4, Marco, Metacity, IceWM, Fluxbox),
  then PawShell, supervised as `pawsession` does on Windows: exit code 75
  restarts it, a later crash restarts it, quitting or a crash right at
  start ends the session.
  User settings: `~/.config/PawShell/session.env` (`PAWSHELL_WM`,
  `PAWSHELL_COMPOSITOR=off`).
  `XDG_CURRENT_DESKTOP` after the home desktop (`pawshell --desktop`):
  `KDE:PawShell` with KDE Plasma (Plasma's portal backends and Qt theme),
  else `PawShell:GNOME`, GNOME-compatible, so GNOME's
  `gnome-mimeapps.list`, entries shown only in GNOME and GNOME Settings
  apply. The session starts
  `pawshell-session.target` (`packaging/systemd/`), bound to
  `graphical-session.target`, which xdg-desktop-portal requires; the
  portal's backends come from `pawshell-portals.conf` (GTK: settings such
  as dark mode, file chooser; GNOME's backend needs GNOME Shell).
- **Qt apps**: with KDE Plasma as home, KDE's platform theme
  (`QT_QPA_PLATFORMTHEME=kde`: `kdeglobals`, live); otherwise
  `xdgdesktopportal`, Qt's own theme for desktops with the portal: light
  or dark from GNOME's `color-scheme`, live, as GTK apps.
- **Global menus**: the shell serves `com.canonical.AppMenu.Registrar`
  (Qt's own themes, Chromium, Electron) and owns `org.kde.kappmenu`
  (KDE's Qt theme exports menus only then), as Plasma's menu does; menus
  are read as `com.canonical.dbusmenu` (`AboutToShow` before reading, Qt
  fills them then) or GTK's `org.gtk.Menus` with `org.gtk.Actions`
  (LibreOffice, `GtkApplication` menu bars), staying subscribed to the bar
  to hear of changes. Not covered: GTK apps with a plain `GtkMenuBar`, which
  need `appmenu-gtk-module` (not packaged by Fedora). LibreOffice's Start
  Center exports its bar twice (GTK's own client sees it so too).
- **File manager**: the default app for `inode/directory` by the MIME
  Applications spec (`mimeapps.list`, the desktop's own lists first); the
  dock puts the Apps button after it, as Explorer on Windows.
- **Look of other windows** (installed in `share/pawshell` by
  `packaging/install.sh`, read from `packaging/` when run from the source
  tree):
  - Openbox runs with its own configuration (`openbox/rc.xml`, copied to
    `~/.config/PawShell/openbox/` on first start) and the theme `PawShell`,
    which the shell writes (`paw_freedesktop::openbox`, into
    `$XDG_RUNTIME_DIR/pawshell/openbox`) as the home desktop dresses its
    windows: light or dark, its title bar colours (Plasma's `[WM]`; else
    Adwaita's), the accent in menus; in the copy it keeps the theme's name,
    the title buttons (KWin's or GNOME's layout) and the fonts. The session
    writes them before Openbox starts (`pawshell --openbox`), the shell
    again on every change, then `openbox --reconfigure`.
  - picom (`picom.conf`, or `~/.config/PawShell/picom.conf`): GLX backend,
    rounded corners and shadows for
    windows; none for the desktop and the dock, which draw their own;
    the shell's pop-ups get the shell's corner radius, other apps' menus
    a smaller one; GTK windows with client-side decorations draw their
    own. No fades: menus come and go at once.
- **Apps**: desktop entries from `$XDG_DATA_HOME` and `$XDG_DATA_DIRS`
  (`NoDisplay`, `Hidden`, `OnlyShowIn`/`NotShowIn`, `TryExec`), names in
  the user's language. Launched by their `Exec` with field codes expanded
  (`Terminal=true` in the first terminal found); children are reaped. A
  window's entry: `StartupWMClass`, then the desktop file id, then the
  program behind `_NET_WM_PID`. The menu bar shows the entry's name.
  Pins may name a desktop file (path or id) or a program.
- **Font**: the family of `org.gnome.desktop.interface font-name`, else
  fontconfig's sans-serif. GPUI's `.SystemUIFont` means IBM Plex Sans on
  Linux (Zed ships it), which systems rarely have: text then fell back to
  a face without weights, and bold did not show. The system fonts are
  variable fonts, which GPUI 0.3 drew at their default weight only:
  our GPUI fork passes the weight through (`docs/GPUI.md`).
- **Icons**: the icon theme of `org.gnome.desktop.interface icon-theme`,
  what it inherits, `hicolor`, then `pixmaps`; the closest size by the
  theme's directory rules; PNG through `image`, SVG through `resvg`. Files
  in folder lists by their type; small pictures show themselves.
- **Appearance and background**: `org.gnome.desktop.interface`
  (`color-scheme`, `accent-color`), `org.gnome.desktop.a11y.interface
  high-contrast` and `org.gnome.desktop.background` (the dark picture in
  dark style, `picture-options`, `primary-color`), followed through
  `gsettings monitor`. GNOME's JPEG XL and SVG backgrounds are converted
  once to a PNG in `~/.cache/PawShell`; timed backgrounds (XML) show their
  first picture.
- **Notifications**: `org.freedesktop.Notifications` on the session bus,
  when no one else holds the name: summary, body (markup removed), icon
  (`image-data`, `image-path`, `app_icon`, or the `desktop-entry`'s), and a
  click starts or brings up the `desktop-entry` app. Exposes `Inhibited`,
  `Inhibit` / `UnInhibit` for Do Not Disturb. Actions are not offered yet.
- **Sound**: `pactl` (PulseAudio and PipeWire): volume, mute, output.
- **Control Center**: Wi-Fi and the network through `nmcli`, Bluetooth
  through `rfkill`, now playing and its buttons through MPRIS; Do Not
  Disturb follows the home desktop (`paw-freedesktop/src/dnd.rs`).
- **Power**: a screen locker on `PATH`, else `loginctl lock-session`;
  `loginctl terminate-session`, `systemctl reboot` / `poweroff`.
- **Settings**: GNOME Settings (told it runs in GNOME, its panels for sound
  and background), else the desktop's own settings app.

## Own X server (`paw-xserver`, proof of concept)

Where the platform has no X server (Windows, our Wayland session; later
macOS), PawShell can run its own, and the apps it starts find it
through `DISPLAY`. What sets it apart: its windows are the platform's own.

- **Shape.** `native::Native` is the platform's side (list top-level
  windows bottom to top, describe one, the focus, the pointer, capture
  pixels, act on a window); `server` speaks the X11 core protocol on top of
  it. One thread per client; little-endian clients; no extensions.
- **Native windows as X windows.** The root covers the virtual screen;
  its children are the native top-level windows (the ones a taskbar
  lists), each with an X id of its own (stable while the window lives).
  Properties are made on request: `WM_NAME`, `_NET_WM_NAME`, `WM_CLASS`
  (program name), `_NET_WM_PID`, `_NET_WM_STATE` (`_HIDDEN` when
  minimized), `WM_HINTS` (input off for a window that never takes the
  focus, `WS_EX_NOACTIVATE`: the on-screen keyboard); on the root `_NET_CLIENT_LIST(_STACKING)`, `_NET_ACTIVE_WINDOW`,
  `_NET_SUPPORTED`.
  X clients' own top-levels are in the same lists, by their own ids (the
  shell's windows are not), `_HIDDEN` when minimized. `WM_CHANGE_STATE`
  to the root minimizes either kind, `MapWindow` brings it back.
- **Requests that act on them.** `ConfigureWindow` moves and resizes (the
  visible frame, without Windows' invisible borders) and raises,
  `MapWindow`/`UnmapWindow` restore and minimize (never hide),
  `SetInputFocus` focuses, `GetImage` (ZPixmap, 24-bit true colour in
  32-bit pixels) captures a window with `PrintWindow` (covered windows
  come out whole) or the screen with `BitBlt`.
- **X clients' own windows, drawn by GPUI** (`ui`). Each mapped
  top-level becomes a GPUI window (framed, or a pop-up for
  override-redirect), its subwindows are layers inside it. What clients
  draw is kept per window as a list of primitives (`draw::Op`) and
  painted by GPUI on every frame: `PolyFillRectangle` as quads,
  `PolyLine`/`PolySegment`/`PolyRectangle`/`PolyArc` as stroked paths,
  `FillPoly`/`PolyFillArc` as filled paths, `PolyText8`/`ImageText8` with
  GPUI's text system, `PutImage` (ZPixmap) as textures. X windows keep
  their contents and so does the list: it is cut whenever a primitive
  covers the whole window (clients repaint by filling first).
- **Drawn better than X draws, on purpose**: no pixel-exact
  compatibility is kept. Lines, arcs and polygons are antialiased, text
  is the platform's, and 32-bit (ARGB) windows are see-through with real
  alpha (we report a compositor: `_NET_WM_CM_S0` has an owner). In them
  what is drawn blends over what was drawn before, where X would replace
  pixels; a fill over the whole window still clears it.
- **Desktop windows, laid into the desktop**: a top-level whose
  `_NET_WM_WINDOW_TYPE` is `_NET_WM_WINDOW_TYPE_DESKTOP` is not opened as
  a window. The server is the compositor here, so it gives such windows
  to the shell (`HostEvent::Desktop`), which paints them whole into its
  desktop, over the wallpaper and under the menu bar, in their stacking
  order (`Server::desktop_windows`; ConfigureWindow raises and lowers
  them). That is the one rule: it goes by the type the client declares,
  never by what it draws. On another X server the same client is a
  desktop window the window manager stacks over the shell's own.
- **SHAPE 1.1**: bounding, clip and input regions as rectangle lists
  (Rectangles, Combine, Offset, Mask from a bitmap's set bits,
  QueryExtents, GetRectangles; no ShapeNotify). The bounding region is
  drawn by GPUI: each layer is painted only inside its shape (within its
  parents'), and a shaped window's host window is see-through
  (`Layer::shape`; xeyes comes out as two eyes). A window takes the
  pointer where its input region and its bounding region meet; for the
  clicks outside to reach what lies under, the platform is told
  (`Native::shape_own`): the input region on an X display in front of
  which we run (SHAPE's input kind, the picture untouched), the bounding
  region on Windows (`SetWindowRgn` below the title bar: Windows has no
  input-only shape, so an empty input region alone does not let clicks
  through there). Desktop windows and widgets, laid into the shell's
  surface, take clicks by it too.
- **Popups under a window**: ConfigureWindow with a sibling and Below puts a
  popup right under that window, a native one too (`Native::stack_own`), and
  Above puts it over all again. XStage's pictures pass behind the active
  window so.
- **Passive grabs**: GrabKey and GrabButton (AnyKey, AnyButton,
  AnyModifier; BadAccess when another client holds the same). A matching
  press activates the grab, outermost window first, until that key or
  every button is up. Keys reach the server only while one of its windows
  has the keyboard: a key grabbed on the root comes from any X client's
  window, not from the platform's other windows (no global hotkeys yet).
  Events always go to the grab window (owner_events is kept, not used).
- **WarpPointer**: moves the platform's pointer (`SetCursorPos`; the X
  display's own WarpPointer in front of one), to a point of a window or by
  an offset.
- **The XEmbed tray**: the server owns `_NET_SYSTEM_TRAY_S0`; docked
  icons are shown in the shell's menu bar, not as windows.
- **Pixmaps and CopyArea**: a pixmap is a draw list too (shared with the
  copies taken of it); CopyArea copies the source's list, moved and
  clipped, keeping only what can show (scrolling a window into itself
  stays short). Into a 32-bit drawable it replaces what was there,
  see-through pixels too: the old list is cut away under the copy. From
  the root or a native window it copies their pixels.
- **RENDER** (0.11; `PAWX_RENDER=0` leaves it out): plain colours, and pictures only moved, scaled
  or faded, become GPU primitives, so a client animates a window's picture
  by sending places, not pixels. Pictures shrunk to less than half are
  halved first (kept per picture), as the GPU reads four pixels for each.
  Gradients, masks, glyphs, trapezoids and operators that read what is
  there are computed (`pixels`) and laid on as a picture. Cursors made with
  it show as an arrow.
- **Present**: a pixmap is copied at once; it and NotifyMSC are reported
  complete with the next frame the host draws of the window, so a client
  that waits for that draws at the display's rate. A window's MSC counts
  the frames waited for. Hidden windows are answered every 100 ms.
  Windows without the focus are not slowed down.
- **GC**: line width, dashes, caps, joins, arc mode, clip rectangles
  (their bounding box), fonts; function Xor toggles: what is drawn twice
  with it goes away (rubber bands). Tiles, stipples and other functions
  draw as plain copy.
- **Text**: 8-bit text is Latin-1; 16-bit text (PolyText16, ImageText16,
  QueryTextExtents) is Unicode, whatever the font's registry.
- **Core fonts**: any name opens; family (sans, serif, mono), weight,
  slant and pixel size are read from the XLFD or alias and mapped to the
  platform's fonts. `QueryFont`/`QueryTextExtents` measure with GPUI's
  text system, so layout and drawing agree.
- **One X pixel is one logical pixel**: on a high-density display X
  windows come out at their 96 dpi size, with lines and text drawn sharp
  at the real density.
- **Input**: pointer (with the implicit grab of a press, enter/leave of
  the deepest window), wheel as buttons 4/5, keys through a fixed US
  keymap (`keymap`); events go to the first window up the tree that
  selected them, in the core protocol or in XInput 2 (GTK takes its keys
  and the focus only there). Resizing by the user sends ConfigureNotify and Expose;
  the close button sends WM_DELETE_WINDOW (or cuts the client off).
  `SendEvent` delivers client-made events.
- **Grabs, focus, cursors**: GrabPointer and GrabKeyboard (the grabbing
  window's top-level is given the host's keyboard, so frameless overlays
  and menus get keys), SetInputFocus with FocusIn/FocusOut (activating a
  window moves the focus to it, as a window manager would), cursors from
  the cursor font mapped to the platform's shapes.
- **Selections and the clipboard**: selections between X clients
  (SelectionRequest/Notify, PropertyNotify, GetProperty with delete).
  With no X owner, CLIPBOARD and PRIMARY are answered from the host's
  clipboard (text); an X client taking CLIPBOARD has its text copied to
  the host's.
- **Reading X windows back**: GetImage of an X client's window reads the
  host window showing it (PrintWindow on Windows).
- **Also**: BIG-REQUESTS, named colours (AllocNamedColor, LookupColor),
  QueryColors, ListFonts (the pattern itself: any name opens),
  WM_NORMAL_HINTS (a fixed size makes a window not resizable),
  _NET_WM_ICON (the window's icon on the host).
- **Unknown requests**: ignored when they have no reply; with a reply,
  answered with BadImplementation so the client does not hang.
- **Listening**: the first free display number, TCP on 127.0.0.1 (port
  6000 + N); on Unix also `/tmp/.X11-unix/XN` with its lock file.
- **Authorization**: MIT-MAGIC-COOKIE-1 only. A random 16-byte cookie per
  run is stored in the Xauthority file (`$XAUTHORITY`, else
  `~/.Xauthority`; created 0600 on Unix, entries of other displays kept)
  as Local (hostname), Internet 127.0.0.1 and Wild entries for display N.
  `setup` refuses clients without it. The shell exports `XAUTHORITY` to
  the apps it starts; `pawx` prints it. No SECURITY extension, no xhost.
- **Trying it**: `cargo run -p paw-xserver` (prints `DISPLAY`), then
  `cargo run -p paw-xserver --example xclient` with that `DISPLAY` lists
  the windows; `move ID X Y [W H]`, `shot ID file.png`, `minimize`,
  `restore`, `raise`, `focus`. In the shell: `[x11] server = "auto"`.
- **An X client to show it**: `crates/paw-xserver/clients/grab.py`, a
  screen-capture app after the old Mac OS X Grab. Selection: the screen
  dims, the dragged rectangle stays bright. Window: the window under the
  pointer lights up (tint, frame, a label with its title and size);
  click to capture it, Tab for a list of windows (the one pointed at is
  framed on the screen). Screen, and Timed Screen. Save writes a PNG to
  ~/Pictures. Python with python-xlib only, no toolkit: core X
  primitives, a 32-bit see-through overlay where there is a compositor
  (ours, or a compositing desktop), else a frozen dimmed picture of the
  screen. Runs on any X server as well as on ours.
- **Another**: `crates/paw-xserver/clients/dusk.py`, an evening tint over
  the wallpaper in a dark theme, from an XEmbed tray icon. Standard X11
  and EWMH only: a see-through desktop window
  (`_NET_WM_WINDOW_TYPE_DESKTOP`, 32-bit visual, off without a
  compositor) with an empty input region. On our server it lies between
  the wallpaper and the menu bar; elsewhere the window manager puts it
  over the desktop window.

## Platform support

What each feature rests on, per platform. "—" means not there yet; the
roadmap below has the plan. Anything drawn by GPUI (menus, panels, the dock,
banners, Notification Center) looks and behaves the same everywhere; what
differs is where the data comes from and how the shell talks to the system.

| Feature | Windows | freedesktop / X11 |
|---|---|---|
| Hide the dock for full-screen apps | foreground window covers its monitor without a title bar, or `SHQueryUserNotificationState` (D3D full screen, presentation) | active window's `_NET_WM_STATE_FULLSCREEN` (polled; untested) |
| Force Quit (Alt in the dock menu), "Not Responding" | `TerminateProcess` on the window's program (the app behind `ApplicationFrameHost`); `IsHungAppWindow` | `SIGKILL` to `_NET_WM_PID` (`XKillClient` without one); — hang detection by `_NET_WM_PING` |
| Dock menu: what the app offers to do | jump list tasks (`CustomDestinations`, the file named after a CRC-64 of the AppUserModelID); never its recent items | — desktop entries' actions |
| Dock menu, Alt: Open as Administrator | `runas`; not Store apps | — |
| Windows that are not to be kept in the dock | `System.AppUserModel.PreventPinning` | — |
| Pinned apps running without windows: dot, Quit | process list (Toolhelp), every two seconds | — |
| Apps window: used more first | `UserAssist` counts in the registry | GNOME Shell's `application_state` (untested); — Plasma |
| Apps window: files | Windows Search | `localsearch`/`tracker3`, `baloosearch`, `plocate` (untested) |
| Apps window: Properties (Alt in the menu) | `SHObjectProperties` | `org.freedesktop.FileManager1` (untested) |
| Apps window: Uninstall | registered uninstallers, `PackageManager` | — |
| Apps window: categories | guessed from file types and links, Game Bar, system folders | `Categories` of desktop entries (untested) |
| Task Manager in the paw menu | `taskmgr.exe` | first found: gnome-system-monitor, plasma-systemmonitor, xfce4-taskmanager, mate-system-monitor, lxtask, a terminal with `top` |
| Ctrl+Shift+Esc opens Task Manager | low-level keyboard hook (shell mode: Explorer is not there to do it) | passive grab (`XGrabKey`) on the root window |
| Shortcuts with Super | the same hook; keys for apps with `SendInput` | passive grabs (`XGrabKey`), keys for apps with XTEST (untested) |
| Touchpad swipes | raw input of precision touchpads | XInput 2.4 gestures (Xorg 21.1 with libinput); our compositor: libinput (both untested) |
| The launcher key opens Apps | Windows key, low-level keyboard hook | Super tapped alone, XInput 2 raw key events |
| Apps window | `shell:AppsFolder`, plus the Start menu's shortcuts missing there (Explorer keeps that folder up to date, so new apps are not in it while PawShell is the shell) | desktop entries |
| Pins' and apps' icons | `IShellItemImageFactory`; for Apps folder entries with a time limit (appresolver.dll sometimes hangs), then the program's own icon | icon theme, from the desktop entry |
| Menus close on a click into another app | low-level mouse hook while open | XInput 2 raw button events while open |
| Sound in the menu bar | Core Audio, `IPolicyConfig` | `pactl`; FreeBSD without a PulseAudio server: OSS, `/dev/sndstat` and mixer(8) |
| Control Center: radios, network, now playing | `Windows.Devices.Radios`, `NetworkInformation`, media transport controls | `nmcli`, `rfkill`, MPRIS; without NetworkManager (FreeBSD): ifconfig(8), wlan(4) interfaces |
| Control Center: Do Not Disturb | Focus Assist / Quiet Hours (WNF) | Own `Inhibited` when we show notifications; else GNOME `show-banners`, Plasma `Inhibited`, XFCE xfconf |
| Keyboard layout in the menu bar | `GetKeyboardLayout`, `WM_INPUTLANGCHANGEREQUEST` | XKB group and `_XKB_RULES_NAMES` |
| Background | `HKCU\Control Panel\Desktop`, `IDesktopWallpaper` | `org.gnome.desktop.background` (JPEG XL and SVG converted; HEIC as it is), Plasma's `appletsrc` |
| Light/dark, accent | registry (`Personalize`, `DWM`) | `org.gnome.desktop.interface` |
| Lock, sign out, restart, shut down | `LockWorkStation`, `ExitWindowsEx` | screen locker or logind, `systemctl`; without systemd (FreeBSD): ConsoleKit2, else shutdown(8) |
| Sleep | `SetSuspendState`; Modern Standby: the display off | logind (`systemctl suspend`), ConsoleKit2; shown only if they say it can |
| Battery | `GetSystemPowerStatus`, power setting notifications; the power plan's levels to warn at | UPower's display device and its `WarningLevel` (untested) |
| Display brightness | WMI (`WmiMonitorBrightness`) for a laptop's own display, DDC/CI (dxva2) for others | `/sys/class/backlight`, set through logind (untested); no external displays |
| Small icons on a plate | shell's 128 px "small icon in a frame" is detected and its frame cut off | — (icon themes give real sizes) |
| Folders in the dock: list (stack), icons in it | `std::fs` + shell icons (`IShellItemImageFactory`) | `std::fs` + icon theme by type (from the extension) |
| Add a folder to the dock | system folder dialog (`IFileOpenDialog`) | `zenity` or `kdialog`; — XDG Desktop Portal `FileChooser` |
| Drag a file out of a folder's list | `SHDoDragDrop` with the shell's data object | — XDND source (needs GPUI's X11 connection) |
| Files dropped on the dock (Trash, folder, app, pin a folder) | OLE drop target (GPUI) | XDND drop target (GPUI) — untested |
| Trash: full/empty icon | `SHQueryRecycleBin` + stock icons `SIID_RECYCLER(FULL)` | state from `~/.local/share/Trash/files`; `user-trash` / `user-trash-full` from the icon theme |
| Trash: open, empty, move files to it | `shell:RecycleBinFolder`, `SHEmptyRecycleBin` (asks), `SHFileOperation` with undo | `xdg-open trash:///`, empties `~/.local/share/Trash` (no question yet), `gio trash` |
| Move files into a dock folder | `SHFileOperation` (move on one drive, copy across; undo) | `mv -n` |
| Notification banners and Notification Center (history, unseen dot) | toasts via `UserNotificationListener` (polled), tray balloons | our own `org.freedesktop.Notifications` service |
| Theme's background (Settings → Themes) | read from the applied `.theme` file (`Themes\CurrentTheme`) and set, as Explorer would | not applicable (desktops set the background themselves) |
| See-through menus, panels and dock | transparent DirectComposition windows | needs a compositing manager (picom); without one the dock is cut to its rounded shape and menus are square |
| Pointer left the dock after an external drag | `GetCursorPos` | `QueryPointer` |
| Shake to find the pointer | layered window, `MagShowSystemCursor`, `GetCursorPos` | override-redirect window, `XFixesHideCursor`, XInput 2 raw motion |
| Own X server: native windows for X clients | Win32 top-level windows (`EnumWindows`, `PrintWindow`, `SetWindowPos`) | our Wayland session: the compositor's windows, over its socket |

Platform-only fixes worth knowing when porting: banners must be placed
before they are shown (Windows shows a hidden GPUI window at the default
size otherwise); GPUI pop-ups on Windows need the menu role's DWM rounding.

## Roadmap

Near term
- [x] GPUI-drawn menus with the same look on every platform; hover-to-switch
      between menu titles; keyboard navigation; close on outside click.
- [x] Session chooser `pawsession` (see SESSION.md); logon-screen provider later.
- [x] Tray: own `Shell_TrayWnd` in shell mode, `Shell_NotifyIcon`, balloons;
      drag to reorder. XEmbed and StatusNotifierItem on Unix: see below.
- [x] Volume and output device in the menu bar (Windows).
- [x] Control Center: radios, network, Do Not Disturb, keyboard, sound, now
      playing; app icons as tiles, reorderable. Next: Wi-Fi network list,
      Bluetooth devices, album art.
- [x] Battery in the menu bar with warnings, Sleep, display brightness.
- [x] Notification banners; Windows toasts and balloons as sources.
- [x] Start UWP (CoreWindow) apps in shell mode (Settings, Calculator):
      `windows.immersive_shell` (on by default) hosts Windows' own immersive
      shell (`paw_win32::immersive`: CImmersiveShellBuilder from
      twinui.pcshell.dll → IImmersiveShellController::Start, which requires
      the process owning the shell window).
- [ ] Immersive shell: the frame's positioner still reports access denied
      (window sizing/snapping of UWP frames).
- [x] Appearance and wallpaper on freedesktop (GNOME settings, which the
      XDG portal's GNOME/GTK backend serves too).
- [ ] Appearance on macOS; on KDE (its own settings, or the portal's
      `org.freedesktop.appearance`).
- [ ] Windows wallpaper slideshow and Spotlight through our
      `IDesktopWallpaper`.
- [x] Notifications on Unix: `org.freedesktop.Notifications` service.
- [x] X11 session (Linux, FreeBSD): `pawshell-session` with a window manager, desktop
      entries, icon themes, sound, Control Center, power.
- [x] Tray on Unix: XEmbed (`_NET_SYSTEM_TRAY_Sn`
      selection, `_NET_SYSTEM_TRAY_OPCODE` dock requests) for legacy X11
      apps, and StatusNotifierItem (`org.kde.StatusNotifierWatcher` on D-Bus,
      icon pixmaps/names, `com.canonical.dbusmenu` menus) for modern ones.
      Both feed the same `TrayIcon` model as Windows. XEmbed reuses the
      dockapp capture and input code on a separate X connection. Its IDs
      are XIDs. StatusNotifierItem IDs start above the XID range.
- [ ] freedesktop: XDG autostart, global menu
      (dbusmenu).
- [x] App activity: who looks at the screen or acts for the user
- [ ] App activity: control, not only showing. Rules for each program
      (allow, ask, deny; apart for seeing, following keys and acting) and a
      question the first time; showing alone stays the default.
      - [ ] Our X server and `pawland`: they carry the requests out, so they
            can refuse them.
      - [ ] Foreign X servers: RECORD only tells, it cannot refuse. X11
            namespaces can keep clients apart: support them where the server
            has them (today XLibre's Xnamespace extension, not X.Org). A
            client's namespace follows from its authentication token, so
            PawShell would start an agent with a token of its own.
      - [ ] Agents in a sandbox that has only our server's socket: without
            one, a program of the same user can go around any rule.
- [ ] Wayland session with our own compositor: runs; input methods and
      display settings are missing.
- [x] Notification history (Notification Center behind the clock).
- [ ] Notification buttons that the app answers itself
      (`INotificationActivationCallback`), and replies; those that open a link
      are there, on Windows. History kept across restarts.
- [x] Dock: names on hover, launch feedback, drag to reorder/pin, folders
      and Trash, file drops, hiding for full-screen apps, Force Quit.
- [ ] Dock on Unix: the "—" rows of the platform table above (hang
      detection, the portal's folder picker, dragging files out).
- [x] Attention, progress and badges in the dock (Windows).
- [x] Media, volume and program keys (Windows); the player in the dock's menus.
- [ ] Attention, progress and badges from X11 and D-Bus apps.
- [x] Apps' own thumbnail toolbar buttons in the dock's menus (Windows).
- [ ] "Share this window" of calls (Teams), see above.
- [x] Keyboard shortcuts with Super.
- [ ] Shortcut profiles of Linux desktops and Windows, see above.
- [ ] Dock autohide (a setting); reveal at the screen edge in full screen.
- [x] Live glass under the dock: Windows.UI.Composition backdrop brush with a
      rounded clip (Windows).
- [x] Mica in other apps while PawShell is the shell.
- [ ] Live glass for menus and panels; refraction at the edge.
- [ ] Global menu for X11: `com.canonical.dbusmenu` / AppMenu registrar.
- [ ] Global menu for non-HMENU apps via UI Automation (menu bars of
      WinForms/WPF/WinUI/UWP, Office); recent
      documents (AutomaticDestinations) by AppUserModelID.
- [x] Several monitors, the basics: a desktop on each (they come and go with
      the monitors), one dock that goes where it is called, panels where they
      are opened, an overview and scenes per monitor. PawShell is designed for
      a single display; `PAWSHELL_DEMO_MONITORS=1` (Windows) has one display
      told as two, its halves, to try this without a second one.
- [ ] Multi-monitor polish; monitors of different scales are not tested.
- [ ] Session menu: lock, sign out, restart, shut down.
- [x] Freedesktop `.desktop` + icon theme lookup for pins on Unix.

Own X server (started: proof of concept in `paw-xserver`)
- PawShell embeds its **own minimal X server in Rust** instead of
  bundling VcXsrv/XWin: only the functionality real apps need, but fully
  integrated. Rootless: every X top-level window becomes a native window of
  the host (Win32 first), drawn by us; clipboard, focus, DPI and the global
  menu are shared with the host. The existing `paw-x11` client backend stays
  for Unix hosts and as a test harness for the server.
- [x] The other direction first: the host's windows are X windows. X
      clients see the native top-level windows as the root window's
      children and can read them (name, class, pid, geometry, map state,
      pixels with `GetImage`) and change them (move and resize, raise,
      minimize and restore, focus). See *Own X server* above.
- [x] Started by the shell when there is no X display (`x11.server`), with
      `DISPLAY` set for the apps it starts.
- [x] Experimental: in front of an X display there already
      (`x11.server = "on"` on Unix). The shell stays on that display; the
      apps and widgets it starts get our server's `DISPLAY` and
      `XAUTHORITY` (`paw_core::launch`), and their windows are GPUI's, drawn
      on that display (`native::x11_display`: its size, pointer, icons,
      pop-ups' places). What it is for: X apps and dockapps drawn by GPUI,
      smoothed, wherever GPUI runs. The display's application windows are
      the root's children, as native windows are on Windows: listed, read
      and managed through the display's window manager (EWMH), so a window
      manager's helper (XStage) runs on our server alike on both. Their
      icons (`_NET_WM_ICON`) and the place they are restored from
      (`_NET_WM_ICON_GEOMETRY`, set by clients too) are the display's
      own properties, read each time; no others go through. Every
      client of ours can thus see and manage them. Not shared: the
      display's clipboard, nor pictures of its whole screen. Programs the
      shell runs for itself (screen lock, on-screen keyboard, restart) stay
      on the display.
      `x11.server = "widgets"` (the default on Unix): the server runs
      (also with a display there, on Windows too) for the widgets the
      shell starts and the tray apps Control Center keeps running
      (XEmbed or StatusNotifierItem alike); apps stay on the display there
      is. On Windows the default is `auto`: there is usually no X display,
      so ours runs for every app. In front of a
      display, our server tells its clients that display's look: what its
      XSETTINGS manager publishes, followed as it changes.
- [x] Windows X clients create, shown as GPUI windows: core drawing
      primitives and core fonts painted by GPUI, pointer and keys as X
      events, Expose/ConfigureNotify/Map/Unmap/Destroy, WM_DELETE_WINDOW.
- [x] Pixmaps and CopyArea, dashes, clip rectangles, XOR, cursors,
      grabs, focus, selections and the clipboard, ARGB windows, Unicode
      16-bit text, GetImage of X clients' windows, BIG-REQUESTS.
- [ ] Keymaps of the host's layout; clip masks and stipples; HiDPI (root
      coordinates are screen pixels, X windows are drawn 1 X pixel = 1
      logical pixel: they agree at 100 %); then MIT-SHM.
- [x] RENDER and Present (tried with GTK 3, Qt 6, Tk and Emacs from WSL 1).
- [ ] ReparentWindow (Tk shows a second, empty window without it).
- [ ] Extensions clients expect: BIG-REQUESTS, XC-MISC, RANDR, XFIXES,
      XInput 2, XKB, Composite (to read windows as pixmaps).
- [ ] Authorization (MIT-MAGIC-COOKIE-1 and `XAUTHORITY`); WSL clients
      (listening on the WSL network, not just this machine).
- [ ] Native windows on Wayland without Xwayland (`ext-foreign-toplevel-list`,
      `wlr-foreign-toplevel-management`, `ext-image-copy-capture`) and on
      macOS (`CGWindowList`, Accessibility API to move windows,
      ScreenCaptureKit).

Widgets
- [x] Widgets are X11 dockapps, shown on the desktop in tiles of ours
      (first round, on our X server): see `docs/WIDGETS.md`. The
      proposal below was the earlier idea.
- Widgets are small views placed in the menu bar's status area or on the
  desktop. Proposal: each widget is a **WebAssembly component** (WIT
  interface: `render() -> tree`, `on-event`, timers, a narrow host API for
  data sources). The host turns the returned tree into GPUI elements, so
  widgets look native, are sandboxed, and work on every platform. Built-in
  widgets (clock, battery, volume, network) are plain Rust behind the same
  interface.
