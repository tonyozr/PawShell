#!/usr/bin/env python3
"""Dusk: an evening tint over the desktop picture, for X11.

An example, not part of PawShell. Nothing starts it. Run it, and it docks
itself in the tray; pin that icon if you want it again after a restart.

    pip install python-xlib
    python dusk.py

It uses the older tray, the pure X11 one (XEmbed, `_NET_SYSTEM_TRAY_Sn`),
not StatusNotifierItem. A click on the icon cycles the tint: Evening,
Late evening, Night, and Off. While a tint is selected and the theme is
dark, it maps a see-through window over the whole screen, filled with
that colour, so a single wallpaper reads as evening or night. The dark
theme is read from XSETTINGS (`Paw/ColorScheme`, else
`Gtk/ApplicationPreferDarkTheme`). In a light theme the shade stays off.

Only standard X11 and EWMH, nothing of PawShell's own:

- The window says it is part of the desktop: `_NET_WM_WINDOW_TYPE_DESKTOP`,
  as animated wallpapers and desktop monitors do. Window managers keep
  such windows under all others, without a frame, on every desktop, and
  never give them the focus.
- It is a 32-bit (ARGB) window, which is see-through only where a
  compositor runs (`_NET_WM_CM_Sn` has an owner). Without one it would
  hide the wallpaper, so the tint stays off.
- It takes no clicks: an empty input region (SHAPE). The desktop under it
  still gets them.

Where it lands is up to the window manager and compositor. On a usual
desktop it lies over the desktop window, menu bar and all if the menu bar
is part of it. PawShell's own X server is the compositor itself: it lays
desktop windows into the desktop, over the wallpaper and under the menu
bar.
"""

import os
import select
import sys

from Xlib import X, Xatom, Xutil, display
from Xlib.ext import shape
from Xlib.protocol import event

# Click cycles these, then Off. Straight 0xRRGGBB and the alpha laid over
# the picture. Icon colours are the tray tile and the moon on it.
MODES = (
    ("Evening", (0x14, 0x2A, 0x52, 190), 0x1C3A66, 0xF3E6C8),
    ("Late evening", (0x08, 0x10, 0x24, 220), 0x0C1424, 0x6E6248),
    ("Night", (0x02, 0x03, 0x08, 248), 0x05060C, 0x242830),
)
OFF_NAME = "Off"
OFF_BG = 0x3A3E46
ICON = 32


def shift(mask):
    n = 0
    while mask and not mask & 1:
        mask >>= 1
        n += 1
    return n, mask


def pixel_of(visual, rgb):
    """0xRRGGBB as a pixel of a true-colour visual."""
    value = 0
    r, g, b = rgb >> 16 & 255, rgb >> 8 & 255, rgb & 255
    for c, mask in ((r, visual.red_mask), (g, visual.green_mask), (b, visual.blue_mask)):
        s, bits = shift(mask)
        value |= (c * bits // 255) << s
    return value


def pixel32(rgb, alpha):
    """Premultiplied ARGB, as a 32-bit visual takes it."""
    a = max(0, min(255, int(alpha)))
    out = a << 24
    for s in (16, 8, 0):
        out |= ((rgb >> s & 255) * a // 255) << s
    return out


def visual(screen, depth, visual_id=None):
    for item in screen.allowed_depths:
        if item.depth != depth:
            continue
        for v in item.visuals:
            if v.visual_class == X.TrueColor and visual_id in (None, v.visual_id):
                return v
    return None


def xsettings(data):
    """Integer settings of an `_XSETTINGS_SETTINGS` value (little-endian)."""
    if len(data) < 12 or data[0] != 0:
        return {}
    count = int.from_bytes(data[8:12], "little")
    i = 12
    out = {}
    for _ in range(count):
        if i + 4 > len(data):
            break
        kind = data[i]
        name_len = int.from_bytes(data[i + 2:i + 4], "little")
        i += 4
        name = data[i:i + name_len].decode("utf-8", "replace")
        i += name_len
        i += (4 - i % 4) % 4
        i += 4  # serial of the last change
        if kind == 0 and i + 4 <= len(data):
            out[name] = int.from_bytes(data[i:i + 4], "little", signed=True)
            i += 4
        elif kind == 1 and i + 4 <= len(data):
            n = int.from_bytes(data[i:i + 4], "little")
            i += 4 + n
            i += (4 - i % 4) % 4
        elif kind == 2:
            i += 8
        else:
            break
    return out


def _xid(window):
    return window.id if hasattr(window, "id") else window


class Dusk:
    def __init__(self):
        self.d = display.Display()
        self.screen = self.d.screen()
        self.root = self.screen.root
        self.atom = lambda name: self.d.intern_atom(name)
        # Index into MODES, or None when the tint is off.
        self.mode = 0
        self.dark = False
        self.mapped = False
        self.settings = None
        self.icon = None
        self.shade = None
        self.icon_size = ICON
        self._gc = {}

    def run(self):
        self.shade = self._shade()
        self._watch_theme()
        self.icon = self._icon()
        self._dock()
        self.apply()
        self.d.flush()
        fd = self.d.fileno()
        while True:
            readable, _, _ = select.select([fd], [], [], None)
            if not readable:
                continue
            while self.d.pending_events():
                self.handle(self.d.next_event())

    def handle(self, e):
        if e.type == X.ButtonPress and self.icon is not None and e.window == self.icon:
            self.mode = self._next_mode()
            self.apply()
        elif e.type == X.Expose:
            self.paint()
        elif e.type == X.ConfigureNotify and self.icon is not None and e.window == self.icon:
            self.icon_size = max(1, e.width)
            self.paint_icon()
        elif (
            e.type == X.PropertyNotify
            and self.settings is not None
            and _xid(e.window) == _xid(self.settings)
        ):
            self.read_theme()
            self.apply()
        elif e.type == X.DestroyNotify and self.icon is not None and e.window == self.icon:
            sys.exit(0)

    def _next_mode(self):
        if self.mode is None:
            return 0
        nxt = self.mode + 1
        return nxt if nxt < len(MODES) else None

    def apply(self):
        want = self.mode is not None and self.dark and self.shade is not None
        if want and not self.mapped:
            self.shade.map()
            self.mapped = True
        elif not want and self.mapped:
            self.shade.unmap()
            self.mapped = False
        self.paint()
        self.d.flush()

    def paint(self):
        if self.mapped and self.shade is not None:
            self.paint_shade()
        self.paint_icon()

    def paint_shade(self):
        g = self.shade.get_geometry()
        gc = self._pen(self.shade, self._tint_pixel())
        self.shade.fill_rectangle(gc, 0, 0, g.width, g.height)

    def paint_icon(self):
        if self.icon is None:
            return
        if self.mode is None:
            name, bg_rgb, fg_rgb = OFF_NAME, OFF_BG, None
        else:
            name, _, bg_rgb, fg_rgb = MODES[self.mode]
        # The name goes out before the drawing: the tray reads it when the
        # icon is painted, and a name written afterwards stays one click behind.
        if name != getattr(self, "_icon_name", None):
            self._icon_name = name
            self.icon.change_property(
                self.atom("_NET_WM_NAME"), self.atom("UTF8_STRING"), 8, name.encode())
            self.icon.change_property(Xatom.WM_NAME, Xatom.STRING, 8, name.encode())
        size = self.icon_size
        bg = pixel_of(self._root_visual(), bg_rgb)
        self.icon.fill_rectangle(self._pen(self.icon, bg), 0, 0, size, size)
        if fg_rgb is None:
            return
        fg = pixel_of(self._root_visual(), fg_rgb)
        m = max(3, size // 5)
        self.icon.fill_arc(self._pen(self.icon, fg), m, m, size - 2 * m, size - 2 * m, 0, 360 * 64)

    def read_theme(self):
        if self.settings is None:
            self.dark = False
            return
        prop = self.settings.get_full_property(self.atom("_XSETTINGS_SETTINGS"), X.AnyPropertyType)
        if prop is None:
            self.dark = False
            return
        value = prop.value
        if isinstance(value, str):
            raw = value.encode("latin1", "replace")
        elif isinstance(value, (bytes, bytearray)):
            raw = bytes(value)
        else:
            raw = bytes(value)
        settings = xsettings(raw)
        if "Paw/ColorScheme" in settings:
            self.dark = settings["Paw/ColorScheme"] == 1
        elif "Gtk/ApplicationPreferDarkTheme" in settings:
            self.dark = settings["Gtk/ApplicationPreferDarkTheme"] == 1
        else:
            self.dark = False

    def _watch_theme(self):
        owner = self.d.get_selection_owner(self.atom("_XSETTINGS_S%d" % self.d.get_default_screen()))
        if owner == X.NONE:
            return
        self.settings = self.d.create_resource_object("window", owner.id if hasattr(owner, "id") else owner)
        self.settings.change_attributes(event_mask=X.PropertyChangeMask)
        self.read_theme()

    def _dock(self):
        screen = self.d.get_default_screen()
        owner = self.d.get_selection_owner(self.atom("_NET_SYSTEM_TRAY_S%d" % screen))
        if owner == X.NONE:
            sys.exit("no XEmbed tray (_NET_SYSTEM_TRAY_S%d) on this display" % screen)
        owner_id = owner.id if hasattr(owner, "id") else owner
        opcode = self.atom("_NET_SYSTEM_TRAY_OPCODE")
        message = event.ClientMessage(
            window=owner_id,
            client_type=opcode,
            data=(32, [0, 0, self.icon.id, 0, 0]),
        )
        # Mask 0: delivered to the tray owner, which is what the protocol asks.
        self.d.send_event(owner_id, message, event_mask=0)
        self.d.flush()

    def _icon(self):
        w = self.root.create_window(
            0, 0, ICON, ICON, 0, self.screen.root_depth, X.InputOutput,
            X.CopyFromParent,
            background_pixel=pixel_of(self._root_visual(), 0x1C3A66),
            event_mask=X.ExposureMask | X.ButtonPressMask | X.StructureNotifyMask,
        )
        w.set_wm_class("dusk", "Dusk")
        w.set_wm_name("Dusk")
        command = [sys.executable, os.path.realpath(__file__)]
        raw = b"\0".join(part.encode() for part in command) + b"\0"
        w.change_property(Xatom.WM_COMMAND, Xatom.STRING, 8, raw)
        w.change_property(self.atom("_NET_WM_PID"), Xatom.CARDINAL, 32, [os.getpid()])
        info = self.atom("_XEMBED_INFO")
        # Version 0, XEMBED_MAPPED.
        w.change_property(info, info, 32, [0, 1])
        return w

    def _shade(self):
        """The tint's window, or None where it cannot be see-through."""
        w, h = self.screen.width_in_pixels, self.screen.height_in_pixels
        vis = visual(self.screen, 32)
        composited = self.d.get_selection_owner(
            self.atom("_NET_WM_CM_S%d" % self.d.get_default_screen())) != X.NONE
        if vis is None or not composited:
            print("dusk: no compositor, so no tint", file=sys.stderr)
            return None
        cmap = self.root.create_colormap(vis.visual_id, X.AllocNone)
        window = self.root.create_window(
            0, 0, w, h, 0, 32, X.InputOutput, vis.visual_id,
            background_pixel=self._tint_pixel(), border_pixel=0, colormap=cmap,
            event_mask=X.ExposureMask,
        )
        window.change_property(
            self.atom("_NET_WM_WINDOW_TYPE"), Xatom.ATOM, 32,
            [self.atom("_NET_WM_WINDOW_TYPE_DESKTOP")],
        )
        window.change_property(
            self.atom("_NET_WM_STATE"), Xatom.ATOM, 32,
            [self.atom("_NET_WM_STATE_SKIP_TASKBAR"), self.atom("_NET_WM_STATE_SKIP_PAGER")],
        )
        # On every desktop.
        window.change_property(self.atom("_NET_WM_DESKTOP"), Xatom.CARDINAL, 32, [0xFFFFFFFF])
        window.set_wm_name("Dusk")
        window.set_wm_class("dusk", "Dusk")
        window.set_wm_hints(flags=Xutil.InputHint, input=0)
        self._click_through(window)
        return window

    def _click_through(self, window):
        """An empty input shape: the tint does not take the desktop's clicks."""
        if not self.d.has_extension("SHAPE"):
            return
        window.shape_rectangles(shape.SO.Set, shape.SK.Input, 0, 0, 0, [])

    def _tint_pixel(self):
        mode = 0 if self.mode is None else self.mode
        r, g, b, a = MODES[mode][1]
        return pixel32((r << 16) | (g << 8) | b, a)

    def _root_visual(self):
        return visual(self.screen, self.screen.root_depth, self.screen.root_visual)

    def _pen(self, window, foreground):
        gc = self._gc.get((window.id, foreground))
        if gc is None:
            gc = window.create_gc(foreground=foreground)
            self._gc[(window.id, foreground)] = gc
        return gc


if __name__ == "__main__":
    Dusk().run()
