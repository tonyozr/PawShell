# Tray icons in Control Center

As widgets stand for dockapps, Control Center tiles stand for tray icons.
Dragging a status icon onto the Control Center button keeps it there
(`menubar.control_center`) and remembers how to start the program again
(`[[tray]]` in `config.toml`), the same idea as `[[widget]]` for dockapps.

## Remembered launch

Each `[[tray]]` entry has:

- `key` — the status item key (`tray:…`), matching `menubar.control_center`
- `command` — argv to start the program (filled from the tray host when known)
- `title` — name on the tile: the program's own at first, edit it to rename
- `autostart` — whether the shell should start it (default true; set it to
  `false` to keep the tile only). Not written for icons in a group

When the icon goes back to the menu bar, its `[[tray]]` entry is removed.

The user's groups of status items (`[[menubar.group]]`) remember tray icons
the same way, for their tiles, but do not start them. A program that does
not run has no tile there, and a group with none running has no icon in the
menu bar; both come back, where they were, when a program starts.

## Kept running

The shell watches companions every few seconds (`companions.rs`). For each
entry that is still in Control Center with `autostart` and a non-empty
command:

- if its tray icon is already up (started by OS login or by hand), leave it
- otherwise start it; if it ends soon or never shows an icon, wait longer
  each time and give up after a few failures

While it is not up, Control Center shows a placeholder tile: *Starting…*,
*Not running*, or *Failed to start*.

OS login items (Startup folder / `Run` on Windows) still work: the shell
only starts what did not come up. Dropping a tray icon on the dock Trash
still blocks that executable from session startup.

## Shipped with PawShell

The shell puts these in Control Center by itself, each once: on the first
run, or on the first start of a version that brings a new one
(`menubar.tiles_offered` lists those it has put there). Drag a tile out of
Control Center and it stays out.

### Appearance: `paw-theme`

Shipped next to `pawshell` (MSI, `cargo xtask install`, `install.sh`). A
status icon titled **Appearance**; a click toggles light and dark
(Windows: `SystemUsesLightTheme` / `AppsUseLightTheme`; Unix: GNOME
`color-scheme`). Tooltip detail is `Light` or `Dark`, so the Control
Center tile shows that as its second line.

It came before `tiles_offered`: only the first run (no `[[tray]]` yet) pins it.

### XStage: `xstage`

[XStage](https://github.com/tonyozr/XStage), a stage manager with a
repository of its own. `crates/paw-xstage` is its program, built from there
as a Cargo git dependency; the commit is pinned in its `Cargo.toml`. To ship
a newer one, change `rev` and run `cargo update -p xstage`.

It is an X client, so it is pinned only when PawShell's X server runs. It
starts Disabled: a click on its tile turns it on, and XStage remembers that.
