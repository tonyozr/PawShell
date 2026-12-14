# Research: appearance settings for X clients in PawShell (XSETTINGS, toolkits, XDG, portal)

Handoff document for another agent. No code was written and no repo files were changed during the research.

**Research limits.** Direct website access was blocked (no DNS). Specs were read via web-search snippets; sources were read via the GitHub code index. Anything not verified is marked **NOT CONFIRMED**. Do not treat those items as facts.

Source versions: GTK master `09b18c3` (4.2x), qtbase `9c04bf9`, winit `43be5ec`, Zed `890f6d5`, Chromium `7e82e3c`, JDK master, xdg-desktop-portal `6880939`.

## Contents
1. XSETTINGS
2. What toolkits actually read
3. XDG on Linux and FreeBSD
4. xdg-desktop-portal Settings
5. GNOME and KDE stores
6. Current state of PawShell
7. Conclusions and recommendations
8. Sources

---

## 1. XSETTINGS

| Item | Value | Source |
|---|---|---|
| Selection | `_XSETTINGS_S<N>` (N = screen number); a manager selection per ICCCM section 2.8 | [S1] |
| Owner | The selection-owner window (not necessarily root) | GTK reads the property from `xsettings_manager_window` [G1] |
| Property | `_XSETTINGS_SETTINGS` on the owner window; property type is also `_XSETTINGS_SETTINGS` | GTK `XGetWindowProperty(..., xsettings_atom, ..., xsettings_atom)` [G1]. Format 8: NOT CONFIRMED |
| Header | `CARD8 byte-order` (LSBFirst=0 / MSBFirst=1), 3 bytes unused, `CARD32 SERIAL`, `CARD32 N_SETTINGS` | [S1], GTK parser [G2] |
| Record | `CARD8 type`, 1 byte unused, `CARD16 name-len`, name, pad to 4, `CARD32 last-change-serial`, value | [S1], [G2] |
| Types | 0 = INT (32-bit), 1 = STRING (`CARD32 len`, bytes, pad to 4), 2 = COLOR (4 x `CARD16`: R,G,B,A) | Numbering and COLOR layout recalled from memory: NOT CONFIRMED |
| Serial | Client stores `SERIAL` after each read; settings with `last-change-serial` greater than stored have changed | [S1]. GTK ignores last-change-serial and re-reads everything [G2] |
| On selection acquire | Owner sends a ClientMessage to root: type `MANAGER`, format 32, data[0]=timestamp, data[1]=`_XSETTINGS_S<N>` atom, data[2]=owner window, data[3]=0; event-mask StructureNotify | [S1], [S2] |
| Client subscription | Select StructureNotify on root; on `MANAGER` with the right atom, find the owner; select `PropertyChangeMask|StructureNotifyMask` on the owner; `PropertyNotify` -> re-read; `DestroyNotify` -> look for a new owner | GTK [G3] |
| Owner change | New owner sends `MANAGER`; clients re-read all. Old owner gets `SelectionClear`. GTK notes it may re-read several times on A->B | [G3] |

Example bytes (little-endian, one setting `Xft/DPI` = 98304 = 96*1024):

```
00 00 00 00 | 01 00 00 00 | 01 00 00 00        byte-order=LSB, serial=1, n=1
00 00 | 07 00 | 58 66 74 2f 44 50 49 00        type=INT, name-len=7, "Xft/DPI" + 1 pad
01 00 00 00 | 00 80 01 00                      last-change-serial=1, value=0x00018000
```

DPI unit is 1/1024 inch: Qt divides by 1024 [Q1]; winit uses `DPI_MULTIPLIER` [W1].

## 2. What toolkits actually read

### XSETTINGS keys (GTK map from `gdk/x11/gdksettings.c` [G4]; the index returned a partial listing)

| XSETTINGS key | Read by | Values |
|---|---|---|
| `Net/ThemeName`, `Net/IconThemeName` | GTK (`gtk-theme-name`, `gtk-icon-theme-name`) [G4] | string |
| `Gtk/CursorThemeName`, `Gtk/CursorThemeSize` | GTK [G4]; Qt reacts to changes in `qxcbcursor.cpp` [Q2] | string / int |
| `Gtk/FontName` | GTK [G4] | Pango description, e.g. `Sans 10` |
| `Xft/DPI` | GTK, Qt [Q1], winit [W1], JBR as `gnome.Xft/DPI` | int, DPI*1024 |
| `Xft/Antialias`, `Xft/Hinting`, `Xft/HintStyle`, `Xft/RGBA` | GTK [G4] | int (HintStyle wire type: NOT CONFIRMED) |
| `Gdk/WindowScalingFactor`, `Gdk/UnscaledDPI` | GTK, handled inside GDK, not forwarded to GTK [G4] | int |
| `Net/DoubleClickTime`, `Net/DoubleClickDistance`, `Net/CursorBlink`, `Net/CursorBlinkTime`, `Net/DndDragThreshold` | GTK [G4]; Qt `styleHint` [Q3]; JDK [J1] | int / bool |
| `Gtk/EnableAnimations` and other `Gtk/*` | GTK [G4] | bool |

### GTK 2/3/4
- Value source priority: application > XSETTINGS > theme > default (`GtkSettingsSource`) [G5]. Only GTK 4 / master was inspected; GTK 2/3 behaviour is NOT CONFIRMED.
- Xft values from X resources are the defaults for `Xft/*` (`gdkscreen-x11.h` comment); fallbacks: antialias=1, hinting=1, hintstyle=medium, dpi=96 [G6].
- `gtk-application-prefer-dark-theme` is deprecated in GTK 4.20+: the setter warns and maps to `gtk-interface-color-scheme` [G5]. `gtk-accent-color` exists since GTK 4.24 [G5].

### Dark theme and accent colour
- No standard XSETTINGS key for dark mode or accent colour exists in the spec [S1].
- GTK on X11: only via theme name (`Net/ThemeName`, e.g. `Adwaita-dark`). A `Gtk/ApplicationPreferDarkTheme` XSETTINGS key was not seen in the index output: NOT CONFIRMED.
- GTK reads the portal in the Wayland backend (`ReadAll` with patterns `org.gnome.*`, `org.freedesktop.appearance`; `color-scheme` -> `gtk-interface-color-scheme`) [G7]. Search of `gdk/x11` found no portal use, so at this commit GTK on X11 does not use the portal.

### Qt 5/6 (xcb)
- DPI from XSETTINGS `Xft/DPI`, with a change callback [Q1].
- `RESOURCE_MANAGER` (`readXResources`): `Xft.dpi`, `Xft.hintstyle`, `Xft.antialias`, `Xft.rgba` [Q1]. Precedence between the two: NOT CONFIRMED.
- `QGenericUnixTheme`: icon fallback `hicolor`, theme chosen by `XDG_CURRENT_DESKTOP` [Q4]. `QXdgDesktopPortalTheme` calls `ReadAll` and listens to `SettingChanged` for `color-scheme`, `contrast`, reduced motion [Q5]. How it gets selected: NOT CONFIRMED.

### libXft / Xcursor
`Xft.dpi/antialias/hinting/hintstyle/rgba/lcdfilter` and `Xcursor.theme/size` coming from `RESOURCE_MANAGER`: from memory, NOT CONFIRMED (libXft/libXcursor source not reachable through the index).

### Others

| Toolkit | Behaviour |
|---|---|
| Chromium / Electron | `PortalSettingsLinux` reads `org.freedesktop.appearance` (color-scheme, accent-color, contrast, reduced-motion, button-placement); falls back to GTK/Qt-derived values [C1]. DPI from `gtk-xft-dpi` [C2]. Electron `nativeTheme` is documented only generically [E1]; Linux detail NOT CONFIRMED |
| Firefox | Via GTK (`gtk-application-prefer-dark-theme` in `widget/gtk/nsLookAndFeel.cpp`); seen only in forks. NOT CONFIRMED for current upstream |
| Java/Swing | `XAWTXSettings` reads `_XSETTINGS_SETTINGS`; keys become desktop properties `gnome.<key>` [J1][J2] |
| winit | `WINIT_X11_SCALE_FACTOR`, then XSETTINGS `Xft/DPI`, then `Xft.dpi` resource (`get_xft_dpi`) [W1]; the doc comment mentions only Xresources [W2] |
| GPUI (Zed) | Docs: `GPUI_X11_SCALE_FACTOR` > `Xft.dpi` (xrdb) > RandR [Z1]. XSETTINGS use in GPUI code: NOT CONFIRMED |

`RESOURCE_MANAGER` vs XSETTINGS has no general rule; each toolkit decides (winit and GTK prefer XSETTINGS, resources are the fallback).

## 3. XDG on Linux and FreeBSD

- `XDG_RUNTIME_DIR`: owned by the user, mode `0700`, lifetime bound to login (created at first login, removed at last logout), must not survive reboot [B1].
- Linux: `pam_systemd` + `systemd-logind` create `/run/user/$UID` as tmpfs and chown it [B2].
- FreeBSD: not created automatically. Handbook suggests `/var/run/user/$UID` and mentions seatd [F1]. Minimal requirements (exists, owner, 0700) come from a Stack Exchange answer, not a primary source [F2]. pam_xdg / elogind on FreeBSD: NOT CONFIRMED.
- Defaults (`XDG_CONFIG_HOME=~/.config`, `XDG_DATA_HOME=~/.local/share`, `XDG_CACHE_HOME=~/.cache`, `XDG_STATE_HOME=~/.local/state`, `XDG_DATA_DIRS=/usr/local/share:/usr/share`, `XDG_CONFIG_DIRS=/etc/xdg`): recalled from [B1], NOT re-verified here.
- Icon themes: `index.theme`, `Inherits`; lookup in current theme, then parents recursively, finally `hicolor`; per theme three phases: exact size, any size, unthemed icons [I1].
- Cursor theme spec (search dirs such as `~/.icons`, `XCURSOR_PATH`, `Inherits`): NOT CONFIRMED.
- Linux vs FreeBSD data paths (`/usr/local/share` typical on FreeBSD): not verified.

## 4. `org.freedesktop.portal.Settings`

- Methods: `ReadAll(as namespaces)`, `ReadOne` (preferred since 1.17.1), `Read` (deprecated, double variant); signal `SettingChanged(s, s, v)` [P1][P2].
- Keys in `org.freedesktop.appearance` [P1]:

| Key | Type | Values |
|---|---|---|
| `color-scheme` | u | 0 no preference, 1 prefer dark, 2 prefer light |
| `accent-color` | (ddd) | sRGB in [0,1]; out of range = unset |
| `contrast` | u | 0 normal, 1 higher |
| `reduced-motion` | u | used by Qt/Chromium [Q5][C1]; value meaning NOT CONFIRMED |

- Consumers: Qt via session bus `ReadAll` + `SettingChanged` [Q5]; Chromium on the shared session bus [C1]; GTK only on Wayland [G7]. Firefox/Electron: NOT CONFIRMED.
- WSL / SSH (reasoning, no source): the session D-Bus is not forwarded over SSH automatically; WSL without systemd-user often has no session bus. The portal needs a running daemon with a backend. XSETTINGS travels inside the X connection and works with any transport. The portal does not replace XSETTINGS for X clients (esp. GTK).

## 5. GNOME and KDE stores

Primary sources not researched: NOT CONFIRMED. What the repo confirms:
- `crates/paw-linux/src/appearance.rs:43-68` reads `org.gnome.desktop.interface` `color-scheme` (`prefer-dark`) and `accent-color` (named colours mapped to RGB).
- `crates/paw-linux/src/appearance.rs:229-262` watches via `gsettings monitor` for the interface and background schemas.
- From general knowledge only: `gtk-theme`, `icon-theme`, `cursor-theme`, `org.gnome.desktop.background`; KDE `kdeglobals` (`[General]`, `[Colors:*]`, `AccentColor`, `ColorScheme`, `LookAndFeelPackage`), wallpaper in `plasma-org.kde.plasma.desktop-appletsrc`.

## 6. Current state of PawShell

| Component | What exists | Location |
|---|---|---|
| `paw-core` | `Appearance {dark, accent, transparency, high_contrast}`, `DEFAULT_ACCENT`; portal marked "Not implemented yet" | `crates/paw-core/src/appearance.rs:11-14, 20, 22-34` |
| `paw-win32` | `current_appearance()` from registry (`SystemUsesLightTheme`, DWM `AccentColor`, `EnableTransparency`, high contrast); `watch()` | `crates/paw-win32/src/appearance.rs:187-199, 243` |
| `paw-linux` | `current()` via gsettings; `watch()` via `gsettings monitor`; no portal | `crates/paw-linux/src/appearance.rs:43-68, 229-262` |
| `paw-shell` | `system_appearance()`, `watch_appearance()` | `crates/paw-shell/src/platform.rs:489-497, 502` |
| `paw-xserver` | Root `RESOURCE_MANAGER` = only `Xcursor.theme:\tcore\n` (served unless a client stored its own) | `crates/paw-xserver/src/server.rs:96-99, 4177, 4233-4237` |
| `paw-xserver` | `SetSelectionOwner`/`GetSelectionOwner` with `SelectionClear`; `property_notify`; `SendEvent` | `server.rs:2857-2903, 4022, 2970` |
| `paw-xserver` | Screen hard-coded to 96 dpi | `server.rs:2004-2005`, `ui.rs:8` |

Missing:
1. XSETTINGS manager: no `_XSETTINGS_S0`, owner window, `_XSETTINGS_SETTINGS`, `MANAGER` message or serializer (grep for `xsettings` / `"MANAGER"` in `paw-xserver`: 0 hits).
2. Mapping `Appearance` -> X: no theme/DPI/cursor keys, no update on change.
3. Richer `RESOURCE_MANAGER` (`Xft.*`, `Xcursor.size`).
4. Windows data beyond `Appearance`: font, DPI/scale, cursor, double-click.
5. Portal Settings (Linux side uses gsettings), XDG directory helpers, icon/cursor theme lookup.

## 7. Conclusions and recommendations

1. Minimal sensible design: `paw-xserver` itself is the XSETTINGS manager and owns `_XSETTINGS_S0`; values come from Windows.
2. Implement: owner window, selection, property, `MANAGER` message on root, `serial++` on every change, `PropertyNotify` on update.
3. Initial keys: `Xft/DPI` (DPI*1024), `Xft/Antialias`, `Xft/Hinting`, `Xft/HintStyle`, `Xft/RGBA`, `Gtk/FontName`, `Net/ThemeName`, `Net/IconThemeName`, `Gtk/CursorThemeName`, `Gtk/CursorThemeSize`, `Net/DoubleClickTime`, `Net/DoubleClickDistance`, `Gdk/WindowScalingFactor`.
4. Dark mode for GTK on X11 only via a paired theme name (e.g. `Adwaita-dark`); XSETTINGS has no accent key.
5. Mirror DPI/Xft into `RESOURCE_MANAGER` (winit, GPUI, Qt read it); keep `Xcursor.theme: core` until RENDER cursors exist.
6. Replace hard-coded 96 dpi (`server.rs:2004`) with the Windows value, consistent with `Xft/DPI`.
7. Portal Settings is a second step (needs a bus daemon; WSL/SSH bus not guaranteed). It gives Qt/Chromium `color-scheme` (1 = dark), `accent-color`, `contrast`, `reduced-motion`.
8. Before relying on them, test with real GTK 3/4, Qt 5/6, Chromium the items marked NOT CONFIRMED.
9. For Linux/FreeBSD add an XDG helper (`XDG_RUNTIME_DIR` 0700, created by us on FreeBSD; icon/cursor themes with `hicolor` fallback); read the Cursor/Icon specs first-hand before implementing.
10. Keep `paw-linux::appearance` (gsettings) for a Linux host; extend `paw_core::Appearance` (font, DPI, cursor) without breaking existing fields.

## 8. Sources

- [S1] https://specifications.freedesktop.org/xsettings/latest/ ; [S2] https://whot.pages.freedesktop.org/xdg-specs/xsettings-spec/latest/ar01s04.html
- [G1-G3] https://github.com/GNOME/gtk/blob/09b18c3/gdk/x11/xsettings-client.c ; [G4] `.../gdk/x11/gdksettings.c` ; [G5] `.../gtk/gtksettings.c` ; [G6] `.../gdk/x11/gdkxftdefaults.c`, `gdkscreen-x11.h` ; [G7] `.../gdk/wayland/gdksettings-wayland.c`
- [Q1] https://github.com/qt/qtbase/blob/9c04bf9/src/plugins/platforms/xcb/qxcbscreen.cpp ; [Q2] `.../xcb/qxcbcursor.cpp` ; [Q3] `.../xcb/qxcbintegration.cpp` ; [Q4] `src/gui/platform/unix/qgenericunixtheme.cpp` ; [Q5] `src/plugins/platformthemes/xdgdesktopportal/qxdgdesktopportaltheme.cpp`
- [C1] https://github.com/chromium/chromium/blob/7e82e3c/ui/linux/portal_settings_linux.h ; [C2] `.../ui/gtk/gtk_ui.cc`
- [E1] https://www.electronjs.org/docs/latest/api/native-theme
- [J1] https://github.com/openjdk/jdk/blob/master/src/java.desktop/unix/classes/sun/awt/X11/XToolkit.java ; [J2] `.../sun/awt/X11/XAWTXSettings.java`
- [W1] https://github.com/rust-windowing/winit/blob/43be5ec/winit-x11/src/util/randr.rs, `.../xsettings.rs` ; [W2] `.../winit-core/src/window.rs`
- [Z1] https://github.com/zed-industries/zed/blob/890f6d5/docs/src/linux.md
- [B1] https://specifications.freedesktop.org/basedir/latest/ ; [B2] https://www.man7.org/linux/man-pages/man8/pam_systemd.8.html
- [F1] https://docs.freebsd.org/en/books/handbook/wayland/ ; [F2] https://unix.stackexchange.com/questions/739725/
- [I1] https://specifications.freedesktop.org/icon-theme/latest/
- [P1] https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.Settings.html ; [P2] https://github.com/flatpak/xdg-desktop-portal/blob/6880939/NEWS.md (1.17.1)
