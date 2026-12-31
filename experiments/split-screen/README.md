# Split Screen

Cuts one screen into several monitors that are real for programs: windows
maximize onto them, games go full screen on them, each can be shared.
For Windows 11 (one monitor), X11 (RandR 1.5) and PawShell's Wayland session.

`pawsplit` (in the paw menu, "Split Screen…") is the editor. The pointer is
the knife: moved left and right it holds a vertical line, up and down a
horizontal one, and it sticks to halves, thirds, quarters and so on of the
area it cuts.

- click: cut; right click: remove the cut that made the area
- Enter: apply; Esc: no split (ends the one there is)
- T (Windows): about 3 ms less delay, but the picture may tear
- Ctrl+Alt+Shift+F12, while split: end it

Nothing changes before Enter.

## Windows

HDR and the refresh rate are those of the panel. The first Enter asks for
administrator's rights: that process puts in the driver and the certificate it
is signed with, holds the split, and takes both out when it ends. Until then
the split can be changed without asking again. The certificate's private key is deleted as soon
as the driver is signed, so nothing else can be signed with it. If the machine
goes down while the screen is split, they stay until the next session, or
until `pawsplit --clean` as administrator.

The lock screen and questions about rights cannot be copied by a program. While
they are shown the screen is whole, then it is split again.

## X11

The X server itself has such monitors, so there is no driver, nothing is
copied, and no rights are needed. The split is of the monitor with the pointer;
the others stay as they are. A small process (`pawsplit --session`) fits the
areas when the panel's mode changes, and ends the split when they would get too
small or the panel is gone. A split ends with the X session.

What to know:

- Programs that go by RandR's outputs, not its monitors, still see one
  screen. SDL 2 games may be among them; the window manager puts their
  full-screen windows on an area nevertheless, if they leave it to it.
- Window managers take the monitors from Xinerama, which the X server
  answers from RandR's. Some drivers answer it by themselves (vmware
  without KMS, FreeBSD's, for one): then windows are placed and maximized
  as if the screen were not split, and `pawsplit` says so. Such a driver may
  have an option in its `Device` section of xorg.conf that leaves Xinerama
  to the X server (X restarted after); for vmware it is
  `Option "Xinerama" "false"`. NVIDIA's has none: with `nvidiaXineramaInfo`
  off it still answers, with one screen. `nvidiaXineramaInfoOverride`
  gives it the screens to tell (`"1280x1440+0+0, 1280x1440+1280+0"`), the
  same as the areas, but fixed.
- GTK sees the panel as a whole, so that its menus open in the right place:
  GTK 4 cannot tell two monitors on one output apart. For this an unused
  output is needed. Without one, or beside a monitor that is not split, menus
  of GTK 4 programs may open on the wrong area.

`pawsplit --session "0,0,1280,1440;1280,0,1280,1440"` splits without the editor
(x, y, width, height of each area), `pawsplit --clean` ends all splits.

## Wayland (PawShell's session)

The compositor, `pawland`, makes each area an output, as if it were a monitor
of its own, and tells programs of those only. None of what is said of X11
above applies: GTK, Qt and SDL all see real monitors. The compositor also
holds the split: it fits the areas to another size, and ends it at
Ctrl+Alt+Shift+F12. No process stays. The editor is the same, in a window of
PawShell's X server. Other Wayland compositors have no way to do this for a
program.

## How it is built

- `src/layout.rs`: the cuts; `knife.rs`: the pointer that makes them
- `src/win/`: Windows. `editor.rs`; `session.rs`: the part with rights;
  `moving.rs`, `colour.rs`: measuring (`--moving`, `--shared`, `--colours`)
- `driver/`: its virtual monitors, from Microsoft's IddSampleDriver (MS-PL)
- `src/x11/`: X11. `editor.rs`, `canvas.rs`: what is seen; `monitors.rs`:
  RandR; `session.rs`: what holds the split; `pawland.rs`: PawShell's Wayland
  compositor (its side: `crates/paw-compositor/src/displays.rs`)

Windows:
`build.ps1 -Wdk <folder c of the package Microsoft.Windows.WDK.x64> [-Install]`

X11: `build.sh [--install]`
