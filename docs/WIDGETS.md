# Widgets: dockapps, made modern

PawShell's widgets are X11 **dockapps**, the Window Maker kind, working
through X11 on every platform (on Windows through our own X server,
`paw-xserver`). Existing dockapps must keep working as they are; what
PawShell adds sits on top of the protocol. The look to aim for: the
desktop widgets of the latest macOS.

## The dockapp protocol

Window Maker's convention, no X extension of its own. A dockapp maps a
top-level *leader* window that is never shown itself: its `WM_HINTS`
say `StateHint` with `WithdrawnState` (a window manager then does not
frame it) and, with `IconWindowHint`, name the *icon window*, the one
drawn into and shown in the dock (64×64 by custom; some apps draw into
the leader and set its class to `DockApp` instead). `WM_CLASS` tells
the app (`instance`, `class`), `WM_COMMAND` (NUL-separated) how to start
it again, `_NET_WM_PID` and `WM_CLIENT_MACHINE` which process it is. The
icon window gets ordinary Expose, ButtonPress and ConfigureNotify
events; libraries such as `wmgeneral` and `libdockapp` add a SHAPE mask
and a pixmap of the app's face. The minimal dockapp, Window Maker's
`hello.c`: a 56×56 icon window with a circle that changes colour when
clicked (ours: `paw-widgets hello`).

As Control Center tiles stand for tray icons, widgets stand for dockapps.

Status: on our X server (Windows) and, on Unix, on the X server the
shell runs on (Xorg, next to its window manager), see *Implemented*.
Not yet: classic dockapps' needs (SHAPE, bitmaps).

## Implemented

- **Server** (`paw-xserver/src/server/dockapp.rs`): a top-level mapped
  as a dockapp (`WM_HINTS` withdrawn with `StateHint`, or class
  `DockApp`) opens no window; its icon window (else itself) is mapped by
  the server (MapNotify, Expose) and the host gets
  `HostEvent::DockApp`. An icon window mapped by its client is not shown
  on its own. `Server::dockapp` reads class, `WM_COMMAND`, `_NET_WM_PID`,
  `WM_CLIENT_MACHINE`, `_PAW_WIDGET`, whether it takes clicks.
  `Server::kill_client` and the `KillClient` request cut a client off and
  drop its windows at once (on Windows closing the socket does not wake
  the thread reading it).
- **Painting** (`paw-xserver/src/ui.rs`): `ui::paint` draws a window's
  scene at any scale (lines, shapes and text at the new size), `Painter`
  keeps the textures, images enlarged whole times without smoothing.
  `ui::attach` hands dockapps to the shell (`DockAppEvent`).
- **What a dockapp is** (`paw-x11/src/dockapp.rs`): `DockApp`, which
  leader is one and which window it shows, `_PAW_WIDGET`; shared by our
  server and the Xorg host.
- **On Unix, another X server** (`paw-x11/src/dockapps.rs`,
  `DockHost`): with an X display there already the shell starts no
  server of its own; it takes the display's dockapps from its window
  manager. Not being the window manager, it never sees the map request:
  Openbox puts the icon window in its dock, Fluxbox in its slit, others
  leave it. A leader whose properties have settled (250 ms: ours set
  `WM_HINTS` before `WM_CLASS`) is taken: its icon window goes into a
  holder of ours, an override-redirect window at (-20000, -20000) with
  its visual (a 32-bit one keeps its alpha), and is itself made
  override-redirect and put in the save-set. A dock that loses it lets
  it go (Openbox puts it back on the root); it is taken again from
  there, at most 8 times. The leader is moved there too (Openbox leaves
  it mapped at 0,0; one a window manager framed is unmapped). When the
  shell ends, the save-set gives the icon window back to the root,
  mapped there, out of sight and unframed, and the next start takes it
  again: the dockapps found at start are known before the shell looks
  what to start, so none is started twice. The picture: the holder is
  redirected (Composite), read with `NameWindowPixmap` and `GetImage`
  when Damage says it changed. Input: sent events (ButtonPress/Release,
  MotionNotify, Enter/Leave) to the window under the pointer that
  listens, a press's window keeping the release (as an implicit grab).
  Sizes: ConfigureWindow on the icon window. Trash: `KillClient`.
  Openbox's dock takes no room (`noStrut` in PawShell's `rc.xml`, also
  put into older copies by `pawshell --openbox`): while the first
  widgets start it holds them for a moment, and its strut moved the
  desktop, placed then, aside. GPUI paints a drag in every window that
  draws meanwhile: a widget's is drawn only on its own desktop (the dock
  showed a piece of it). Needs Composite, Damage and XFixes. Not done: apps that read the
  pointer themselves (`XQueryPointer`) see the real one.
- **Model** (`paw-core/src/widgets.rs`): the widgets kept, as
  `[[widget]]` in `config.toml` (earlier versions' `widgets.toml` is
  taken over once), the layout of rails and free places, where a dropped
  widget lands.
- **Empty places on rails**: a rail is a column of places (64 px and the
  gap); a widget keeps how many are left empty before it (`skip`), so it
  can sit anywhere along its rail. Let go further down than the one
  before it ends: the places between stay empty. Taken away, or put into
  empty places, the ones after it stay where they are (they take, or
  give up, those places); put where there is no room, they move along.
  The top rail is centred: no empty places there.
- **Rows on rails**: let go next to a widget on a rail, on its side away
  from the edge (under it on the top rail), a widget joins it in a row
  (`beside`), in corners too (a neighbour beside it wins over the other
  edge). A line along the rail is as long as its row's longest; the
  next line comes after it. Taken out of a row, the rest of the row
  closes up; the row's first taken away, the next one starts it.
- **Not windows to anyone**: on Windows a widget has no window (HWND)
  of its own: it is painted inside the shell's desktop window, below
  every window, so window managers, Snap and Stage Manager-like tools
  never see it. To X clients our server describes a dockapp's windows as
  `_NET_WM_WINDOW_TYPE_DESKTOP` with `_NET_WM_STATE` sticky, below,
  skip-taskbar and skip-pager, on every desktop (`_NET_WM_DESKTOP`
  0xFFFFFFFF), which X tools (xdotool, pagers, tilers) leave alone.
- **Shell** (`paw-shell/src/widgets.rs`): `Widgets` keeps them (adopts a
  new dockapp onto the left rail, last);
  each desktop draws its display's widgets (`WidgetsView`) between the
  wallpaper and the menu bar. Dragging: the widget follows the pointer,
  the others make room, an outline shows where it lands. Dropped on the
  dock's Trash: forgotten, cut off, its process ended (ours, or by
  `_NET_WM_PID` when `WM_CLIENT_MACHINE` is this machine). Right click
  (always the shell's): sizes, Open at Login, Move to Dock, Remove
  Widget. Clicks on the picture go to the app when it takes them (many do without using them: `wmgeneral`
  listens for buttons in every app), and dragging it still moves the
  widget: a left press is held back, given to the app as a click when
  let go without a drag, never if dragged. Alt held, the press is the
  app's as it is (sliders, drags inside it). The middle button is the
  app's; the right button is always the shell's: the widget's menu, on
  the desktop as in the dock.
- **Faded behind windows**: while any app window is on the screen (not
  minimized), the desktop's widgets recede; with every window minimized
  (Desktop ▸ Hide All Windows, or by hand) they show fully again. On a
  light theme they are half see-through, their colours barely there
  (less saturation and contrast; pictures under a grey veil). On a dark
  theme they stay solid, get darker, and go almost black and white, so
  the dark parts are not lifted into grey. The shell does it as it paints them
  (`ui::paint_faded`): the widgets' programs know nothing of it.
  Widgets in the dock stay as they are.
- **Separate processes**: each widget is a program of its own (ours:
  `paw-widgets <name>`, one process each), an X client of the shell's
  server; ending one ends nothing else.
- **Kept running**: every 2 s the shell checks that each kept widget
  with Open at Login is up; one that is not is started from its stored
  command (`WM_COMMAND`, as first seen). Ending within 30 s of starting,
  or no dockapp within 20 s, is a failure: the next start waits 2, 4, 8…
  s (at most 5 min); after 5 failures in a row it is no longer started
  on its own. Meanwhile its place is kept by a placeholder tile (its
  name, "Starting…" / "Not running"); a click there, Start Now in its
  menu or Start in Settings tries again. A widget that ran 30 s or more
  starts again at once when it ends.
- **In the dock** (`Place::Dock`, `dock.rs` `Kind::Widget`): an entry of
  the dock's like an app's, among them in `[[dock.pinned]]`: `name`,
  `command` and `args` (what starts it: the shell starts and watches it
  from there), and `widget` = its id in `[[widget]]`. Each a live square
  tile of the dock's icon size (widgets that redraw at 1×1, or their
  smallest size, scaled; old pictures scaled whole inside a frame of the
  plate). Dragged in from the desktop: the desktop's drag tells the
  dock where it is (`drag::hover`), the dock opens room and takes it
  when let go there. Dragged out: a shell drag (`drag.rs`) whose ghost
  draws the live widget; over a desktop its outline shows where it
  lands (rail or free), over the Trash it is removed. Menus: Move to
  Dock on the desktop, Move to Desktop in the dock. Clicks go to
  widgets that take them, as on the desktop (dragged, it is picked up;
  Alt held, the press is its own); a widget not running
  shows its initial, a click starts it.
- **First run** (no `widgets.toml`): Clock and Calendar on the left rail.
- **Adding**: desktop menu → Add Widget ▸ (ours, then More Dockapps…),
  and Settings → Desktop: the kept widgets with their state (Start,
  Remove) and ours to add. A dockapp started any other way with our
  `DISPLAY` is adopted the same way.
- **Catalog**: ours only (`paw_core::widgets::BUILT_IN`, the program
  `paw-widgets` next to `pawshell`). There is no installable catalog of
  dockapps: dockapps.net is the Window Maker team's directory of sources
  (and the tarballs of the ones it maintains); Linux and FreeBSD package
  many as `wm…`. Ours link to it (More Dockapps…, Settings: Browse…).
- **Sizes as built**: widgets that redraw take whole cells, exactly
  `cols × 64` by `rows × 64` (no inset: rails put the gap between
  tiles). Classic ones keep their own size, enlarged 1×, 2× or 3×, in a
  frame of 6 px per enlargement: their tile is not on the grid.
- **Our widgets** (`crates/paw-widgets`, the program `paw-widgets
  <name>`, shipped with the shell: MSI, `cargo xtask install`,
  `install.sh`). Plain X11 dockapps (x11rb), so they also run in Window
  Maker's dock or Fluxbox's slit. Modern, see-through, any of their
  sizes: `clock` (dial, 2×2, 1×1, 3×3), `calendar` (the month, today in
  red, white plate; 2×2, 3×3), `system` (CPU and memory rings, dark
  plate; 2×2, 2×1, 4×2). Text in core fonts (Helvetica): on Xorg
  only bitmaps of a few sizes, so the nearest one it has, else `fixed`. Old-school, 64×64 pictures through `PutImage`
  (grey face, sunken wells, LCD digits, a 3×5 pixel font): `lcdclock`
  (time, day, month and year), `load` (CPU history graph, memory bar).
  Hidden: `hello` (`hello.c` from the spec: takes clicks). CPU and
  memory: `GetSystemTimes` / `GlobalMemoryStatusEx`, `/proc/stat` /
  `/proc/meminfo`. Tests (`paw-widgets/tests/widgets.rs`): each one
  against our server: its class as the catalog says, drawing, redrawing
  larger when resized, clicks, ending when cut off.


## Decisions

- **Sizes** are multiples of 64 px, from 1×1 (64) to 4×4 (256),
  rectangles included (2×1, 1×2, ...). Old dockapps have one fixed size
  (usually 64×64) and are scaled into their tile. Ours can say which
  sizes they support (see *Extension*).
- **Rails**: left, right and top of each screen, at a margin from the
  edge (and below the menu bar). Brought near a rail, a widget shows an
  unobtrusive placeholder frame where it will land; widgets on a rail are
  a stack that keeps its order and closes up when one goes.
- **Free placement** anywhere else, without a frame, stored as fractions
  of the screen's work area (the widget's centre), so that it stays in
  proportion when the resolution changes, kept inside the screen.
- **In the dock** too, as a live tile of the dock's icon size.
- **Registry**: the first time a dockapp appears it is recorded (its own
  id, `name.class` from `WM_CLASS`, the command from `WM_COMMAND` with a
  full path, place, size) and started again at sign-in by the shell.
  Matching on relaunch: name, class and command, then name and class.
  Crashes restart it with a growing pause, then show an error tile.
- **Trash**: dragging a widget to the Trash forgets it and ends its
  process, also one the shell did not start: the server cuts the client's
  connection (Xlib apps exit on it), then the process is killed if still
  alive (`_NET_WM_PID`, else the socket's owner: `GetExtendedTcpTable`,
  `SO_PEERCRED`; else our own child).
- **Look**: every widget sits in the same rounded, antialiased, shadowed
  tile. A raster dockapp is drawn inside it, clipped to the corners; the
  tile's colour may be taken from the picture's edge pixels so the old
  widget blends in (optionally cutting off the 4 px bevel `wmgeneral`
  draws). Pixel art is enlarged by whole factors without smoothing.
- **New widgets are vector**: they redraw at whatever size they are given
  instead of shipping a fixed raster. On our server core primitives are
  already antialiased; on other X servers they are not, so our example
  widgets render themselves (tiny-skia / cairo) at the real device size.
- **Platforms**: Windows and Unix both in the first round; tested on
  Windows first, then Unix. On Unix with an X display (the PawShell
  session: Xorg and Openbox) the dockapps are the display's, taken from
  the window manager's dock, not clients of a server of ours.

## Reference look (macOS screenshots, 2026-12-15)

- **Column on the right rail**: small square widgets stacked top to bottom
  with equal gaps, the same margin from the screen edge, starting below
  the menu bar. Free widgets elsewhere (a wide one near the top, a large
  one in the middle).
- **Sizes add up with the gap**: a wide widget is two small ones plus the
  gap between them, a large one two by two. On our 64 px grid this means
  the tile is drawn inset in its cells (e.g. 4 px each side: 1×1 shows
  56 px, 2×1 shows 120 = 56 + 8 + 56), and tiles of any size line up.
  It matches classic dockapps: a 64 px Window Maker tile with about 56 px
  of picture.
- **Tiles**: rounded corners (about 13 % of a small tile's side), a thin
  light rim, a faint shadow, content up to the edges (a photo fills the
  whole tile). Each widget has its own background: white, a gradient, or
  a see-through, desaturated glass of the desktop.
- **Dragging**: where the widget will land is shown as an empty rounded
  outline (thin white rim, faint fill), the dragged widget floats near it
  and drops into it. It also snaps next to another widget at the gap's
  distance, not only to rails.
- **Scale**: a macOS small widget is about 170 px, far bigger than 64, so
  1×1 suits old dockapps and small indicators; modern-looking widgets
  are 2×2 and up. Old dockapps could default to 2×2, scaled ×2.

## Classic dockapps as they look (screenshot, 2026-12-15)

A row of five in Window Maker: a clock (LCD digits, AM/PM, date), a work
timer with a RESET button and a tomato, RAM and CPU graphs, disk usage of
two mounts, a VPN status with coloured lights.

- Each is 64×64: Window Maker's raised grey tile (light top-left edge,
  dark bottom-right) around the app's own picture of about 56–58 px.
- Inside, the app draws a grey face with one or more sunken "wells"
  (dark LCD or graph backgrounds); several wells per app are common.
- Digits and letters are pixel fonts taken from the app's XPM, graphs
  are drawn every second or so: raster through and through. Enlarging
  must be by whole factors without smoothing, or the LCD digits blur.
- Controls live inside the picture (RESET, the tomato, the lights):
  clicks must reach the app at the right, scaled-back coordinates.
- Decided: classic dockapps go everywhere ours go (the dock, the rails,
  free on the desktop) and always in a modern frame, never as a bare
  square: a rounded tile (rim, faint shadow) around the picture, the
  picture's own corners slightly rounded inside it.
- So in our tile: Window Maker's outer tile is not drawn (ours replaces
  it); the app's grey face stays as it is, or its outer 1–2 px bevel is
  cut and the tile takes the face's grey (from the edge pixels) so the
  wells look set into a modern tile. Wells are never cut.

## Hosting

- **Our X server** (Windows, later macOS and Wayland): the shell is the
  server, no window manager role is needed. `MapWindow` of a top-level
  whose `WM_HINTS` has `StateHint` with `WithdrawnState`, or whose class
  is `DockApp`, does not open a GPUI window: the host gets a dockapp
  event (leader, `icon_window` or the leader itself) and the shell draws
  the icon window's draw list in a widget tile. Since the server keeps
  draw lists, not pixels, scaling keeps lines and text sharp; only
  `PutImage` content is raster. Pointer coordinates are scaled back.
- **A real X server** (Linux, FreeBSD, beside Openbox or another window
  manager): the shell is not the window manager, which docks withdrawn
  windows itself if it has a dock. Openbox has a dock of its own that takes withdrawn windows:
  to check. Candidates: xfce4-wmdock-plugin's approach, or Composite:
  redirect the icon window off screen and paint its pixmap in GPUI, which
  gives the same scaling and tile as on Windows.

## What `paw-xserver` still lacks

- SHAPE (`wmgeneral`/`libdockapp` call `XShapeCombineMask` without
  checking); the bounding mask becomes the content's alpha.
- Depth-1 pixmaps, XYBitmap `PutImage`, GC clip masks.
- `ReparentWindow`. (`ChangeSaveSet` is ignored, as it should be.)

## Extension

Plain window properties, no new X extension. On the leader,
`_PAW_WIDGET` (CARDINAL): version (1), flags (1: redraws at any of its
sizes), the plate's colour (0xAARRGGBB; 0: the shell's), then its sizes
in cells, each `cols << 8 | rows`, the first to start at. A 32-bit
(ARGB) window is see-through: the plate shows behind it. A size change is
an ordinary `ConfigureNotify` on the icon window, so old dockapps notice
nothing. Theme (light/dark, accent) comes through XSETTINGS.

## Open

- Widgets always below windows (macOS desktop) or also a mode above them.
- Testing with classic dockapps from a Linux VM over `ssh -X` (which
  ones Fedora packages: to check).
- Not yet: snapping next to another widget; the
  frame's colour from the picture's edge pixels; dragging a placeholder
  tile; the socket owner's pid (`GetExtendedTcpTable`) when a client
  gives no `_NET_WM_PID`; Unix beside another window manager.
