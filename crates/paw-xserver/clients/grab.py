#!/usr/bin/env python3
"""Grab: a screen-capture app in the spirit of the old Mac OS X Grab, for X11.

Pure X11: python-xlib speaks the protocol, and everything on screen is drawn
with core X primitives (filled rectangles, polygons, lines, arcs, core fonts,
PutImage), in plain windows and, where windows can be see-through (a 32-bit
visual and a compositor), in a 32-bit overlay over the live screen. No
toolkit. Runs on any X server, and on PawShell's own, which draws these
primitives with GPUI.

    pip install python-xlib
    python grab.py

Selection: drag over the screen. Window: the window under the pointer
lights up; click it (Tab: pick from a list instead). Screen: all of it.
Timed Screen: in ten seconds. The capture opens in its own window; Save
writes a PNG to ~/Pictures.

Keys: A selection, W window, L window list, S screen, T timed; in a
capture: S saves, Escape closes.
"""

import math
import os
import select
import struct
import sys
import time
import zlib

from Xlib import X, Xatom, Xutil, display, error

# --------------------------------------------------------------------------
# Connection, colours, fonts

d = display.Display()
screen = d.screen()
root = screen.root
WM_PROTOCOLS = d.intern_atom("WM_PROTOCOLS")
WM_DELETE = d.intern_atom("WM_DELETE_WINDOW")
NET_WM_NAME = d.intern_atom("_NET_WM_NAME")
UTF8 = d.intern_atom("UTF8_STRING")
NET_WM_ICON = d.intern_atom("_NET_WM_ICON")


def _visual(depth_wanted, visual_id=None):
    for depth in screen.allowed_depths:
        if depth.depth != depth_wanted:
            continue
        for v in depth.visuals:
            if v.visual_class == X.TrueColor and visual_id in (None, v.visual_id):
                return v
    return None


_VIS = _visual(screen.root_depth, screen.root_visual)
_VIS32 = _visual(32)
# See-through windows need a compositor (it owns _NET_WM_CM_Sn).
COMPOSITED = d.get_selection_owner(
    d.intern_atom("_NET_WM_CM_S%d" % d.get_default_screen())) != X.NONE
LIVE = _VIS32 is not None and COMPOSITED
_CMAP32 = root.create_colormap(_VIS32.visual_id, X.AllocNone) if LIVE else None
_colors = {}


def _shift(mask):
    shift = 0
    while mask and not mask & 1:
        mask >>= 1
        shift += 1
    return shift, mask


def pixel(rgb):
    """A pixel for 0xRRGGBB: computed for true colour, allocated otherwise."""
    if rgb in _colors:
        return _colors[rgb]
    r, g, b = rgb >> 16 & 255, rgb >> 8 & 255, rgb & 255
    if _VIS is not None:
        value = 0
        for c, mask in ((r, _VIS.red_mask), (g, _VIS.green_mask), (b, _VIS.blue_mask)):
            shift, bits = _shift(mask)
            value |= (c * bits // 255) << shift
    else:
        value = screen.default_colormap.alloc_color(r * 257, g * 257, b * 257).pixel
    _colors[rgb] = value
    return value


def pixel32(rgb, alpha):
    """A premultiplied ARGB pixel, as 32-bit visuals take them."""
    a = max(0, min(255, int(alpha)))
    out = a << 24
    for s in (16, 8, 0):
        out |= ((rgb >> s & 255) * a // 255) << s
    return out


def mix(a, b, t):
    """Colour between a and b (0xRRGGBB), t in 0..1."""
    out = 0
    for s in (16, 8, 0):
        ca, cb = a >> s & 255, b >> s & 255
        out |= int(round(ca + (cb - ca) * t)) << s
    return out


def codes(text):
    """Text as 16-bit characters (what is past the BMP becomes '?')."""
    return [ord(c) if ord(c) < 0x10000 else 0x3F for c in text]


class Font:
    """A core font; Unicode (iso10646-1) where the server has one."""

    def __init__(self, weight, size, fallback):
        self.font = None
        for family in ("helvetica", "*"):
            for registry in ("iso10646-1", "iso8859-1"):
                name = "-*-%s-%s-r-normal--%d-*-*-*-*-*-%s" % (family, weight, size, registry)
                self.font = d.open_font(name)
                if self.font is not None:
                    break
            if self.font is not None:
                break
        if self.font is None:
            self.font = d.open_font(fallback) or d.open_font("fixed")
        info = self.font.query()
        self.ascent = info.font_ascent
        self.descent = info.font_descent
        self.height = self.ascent + self.descent
        self._widths = {}

    def width(self, text):
        if text not in self._widths:
            self._widths[text] = self.font.query_text_extents(codes(text)).overall_width
        return self._widths[text]

    def fit(self, text, width):
        """The text, cut with an ellipsis to fit."""
        if self.width(text) <= width:
            return text
        while text and self.width(text + "\u2026") > width:
            text = text[:-1]
        return text + "\u2026"


TITLE = Font("bold", 20, "10x20")
BOLD = Font("bold", 12, "7x13bold")
BODY = Font("medium", 12, "fixed")
SMALL = Font("medium", 11, "6x12")
BIG = Font("bold", 34, "12x24")

# Aqua-ish palette. Light is the default; `apply_theme` (see "Theme") swaps
# these globals for the dark one when the server's XSETTINGS ask for it.
PINSTRIPE = (0xECECEC, 0xF4F4F4)
TEXT = 0x1D1D1F
TEXT_DIM = 0x6E6E73
BORDER = 0xA8A8AD
BLUE = 0x2F7BF6
BLUE_LIGHT = 0xD7E6FF
WHITE = 0xFFFFFF
# Lists' rows, title and status bars, buttons.
SURFACE = 0xFFFFFF
BAR = (0xFBFBFD, 0xE3E3E8)
BAR_FOOT = (0xF5F5F7, 0xE5E5EA)
BAR_LINE = (0xBDBDC2, 0xD1D1D6)
BUTTON = (0xFFFFFF, 0xE9E9EB)
BUTTON_PUSH = (0xFFFFFF, 0xEDEDF0)
SHADOW = 0x9A9AA0

# --------------------------------------------------------------------------
# Theme: XSETTINGS (freedesktop.org), the settings manager's blob in the
# root's selection owner. PawShell's server publishes it from Windows'
# look: Paw/ColorScheme (1 dark, 2 light, the portal's numbers) and
# Paw/AccentColor; Net/ThemeName ends in "-dark" for a dark theme, which is
# what GTK reads. Another server: the theme's name, or no manager at all.

LIGHT = dict(PINSTRIPE=(0xECECEC, 0xF4F4F4), TEXT=0x1D1D1F, TEXT_DIM=0x6E6E73, BORDER=0xA8A8AD,
             SURFACE=0xFFFFFF, BAR=(0xFBFBFD, 0xE3E3E8), BAR_FOOT=(0xF5F5F7, 0xE5E5EA),
             BAR_LINE=(0xBDBDC2, 0xD1D1D6), BUTTON=(0xFFFFFF, 0xE9E9EB),
             BUTTON_PUSH=(0xFFFFFF, 0xEDEDF0), SHADOW=0x9A9AA0)
DARK = dict(PINSTRIPE=(0x2B2B2D, 0x323235), TEXT=0xF2F2F7, TEXT_DIM=0x98989D, BORDER=0x58585D,
            SURFACE=0x1C1C1E, BAR=(0x3A3A3C, 0x2C2C2E), BAR_FOOT=(0x333336, 0x28282A),
            BAR_LINE=(0x1C1C1E, 0x1C1C1E), BUTTON=(0x505054, 0x3A3A3D),
            BUTTON_PUSH=(0x505054, 0x3F3F42), SHADOW=0x0A0A0B)

XSETTINGS_ATOM = d.intern_atom("_XSETTINGS_SETTINGS")
manager = None


def xsettings():
    """{name: value} from the settings manager (colours as 0xRRGGBB); {} with none."""
    global manager
    owner = d.get_selection_owner(d.intern_atom("_XSETTINGS_S%d" % d.get_default_screen()))
    if owner == X.NONE:
        manager = None
        return {}
    if manager is None or manager.id != owner.id:
        manager = owner
        manager.change_attributes(event_mask=X.PropertyChangeMask)
    reply = manager.get_full_property(XSETTINGS_ATOM, X.AnyPropertyType)
    return parse_xsettings(bytes(reply.value)) if reply is not None else {}


def parse_xsettings(blob):
    """The format: byte order, 3 pad, serial, count; then per setting: type
    (0 integer, 1 string, 2 colour RGBA of 16 bits), pad, name length, name
    (padded to 4), last-change serial, value (strings: length, text padded)."""
    if len(blob) < 12:
        return {}
    e = "<" if blob[0] == 0 else ">"
    count = struct.unpack_from(e + "I", blob, 8)[0]
    pos, out = 12, {}
    for _ in range(count):
        kind, _, n = struct.unpack_from(e + "BBH", blob, pos)
        name = blob[pos + 4:pos + 4 + n].decode("utf-8", "replace")
        pos += 4 + (n + 3) // 4 * 4 + 4
        if kind == 0:
            out[name] = struct.unpack_from(e + "i", blob, pos)[0]
            pos += 4
        elif kind == 1:
            n = struct.unpack_from(e + "I", blob, pos)[0]
            out[name] = blob[pos + 4:pos + 4 + n].decode("utf-8", "replace")
            pos += 4 + (n + 3) // 4 * 4
        else:
            r, g, b, _a = struct.unpack_from(e + "4H", blob, pos)
            out[name] = (r >> 8) << 16 | (g >> 8) << 8 | b >> 8
            pos += 8
    return out


def apply_theme():
    """Sets the palette from XSETTINGS. True when it changed."""
    global BLUE, BLUE_LIGHT
    settings = xsettings()
    dark = (settings.get("Paw/ColorScheme") == 1
            or "dark" in str(settings.get("Net/ThemeName", "")).lower()
            or settings.get("Gtk/ApplicationPreferDarkTheme") == 1)
    palette = DARK if dark else LIGHT
    accent = settings.get("Paw/AccentColor", 0x2F7BF6)
    before = (PINSTRIPE, BLUE)
    globals().update(palette)
    BLUE = accent
    BLUE_LIGHT = mix(accent, 0x202020 if dark else 0xFFFFFF, 0.8)
    return (PINSTRIPE, BLUE) != before


def cursor(glyph):
    """A cursor from the standard cursor font."""
    font = d.open_font("cursor")
    return font.create_glyph_cursor(font, glyph, glyph + 1, (0, 0, 0), (65535, 65535, 65535))


CROSSHAIR = cursor(34)
HAND = cursor(60)


# --------------------------------------------------------------------------
# Drawing with core primitives


def round_points(x, y, w, h, r, steps=6):
    """The outline of a rounded rectangle, as polygon points."""
    r = max(0, min(r, w // 2, h // 2))
    if r == 0:
        return [(x, y), (x + w, y), (x + w, y + h), (x, y + h)]
    points = []
    for cx, cy, a0 in ((x + w - r, y + r, -90), (x + w - r, y + h - r, 0),
                       (x + r, y + h - r, 90), (x + r, y + r, 180)):
        for i in range(steps + 1):
            a = math.radians(a0 + 90 * i / steps)
            points.append((int(round(cx + r * math.cos(a))), int(round(cy + r * math.sin(a)))))
    return points


class Painter:
    """Core X drawing on one window, with a GC that follows the colour.

    Colours are 0xRRGGBB, or (0xRRGGBB, alpha) on 32-bit windows."""

    def __init__(self, window, argb=False):
        self.w = window
        self.argb = argb
        self.gc = window.create_gc(foreground=self.px(TEXT), background=self.px(WHITE),
                                   line_width=1)
        self.fg = TEXT
        self.lw = 1
        self.font = None

    def px(self, c):
        rgb, alpha = c if isinstance(c, tuple) else (c, 255)
        return pixel32(rgb, alpha) if self.argb else pixel(rgb)

    def color(self, c, width=None):
        change = {}
        if c != self.fg:
            change["foreground"] = self.px(c)
            self.fg = c
        if width is not None and width != self.lw:
            change["line_width"] = width
            self.lw = width
        if change:
            self.gc.change(**change)

    def rect(self, x, y, w, h, c):
        self.color(c)
        self.w.fill_rectangle(self.gc, x, y, w, h)

    def rects(self, rects, c):
        self.color(c)
        self.w.poly_fill_rectangle(self.gc, rects)

    def line(self, x1, y1, x2, y2, c, width=1):
        self.color(c, width)
        self.w.line(self.gc, x1, y1, x2, y2)

    def lines(self, points, c, width=1):
        self.color(c, width)
        self.w.poly_line(self.gc, X.CoordModeOrigin, points)

    def segments(self, segs, c, width=1):
        self.color(c, width)
        self.w.poly_segment(self.gc, segs)

    def disc(self, x, y, w, h, c):
        self.color(c)
        self.w.fill_arc(self.gc, x, y, w, h, 0, 360 * 64)

    def pie(self, x, y, w, h, start, extent, c):
        self.color(c)
        self.w.fill_arc(self.gc, x, y, w, h, int(start * 64), int(extent * 64))

    def ring(self, x, y, w, h, c, width=1):
        self.color(c, width)
        self.w.arc(self.gc, x, y, w, h, 0, 360 * 64)

    def poly(self, points, c):
        self.color(c)
        self.w.fill_poly(self.gc, X.Complex, X.CoordModeOrigin, points)

    def text(self, x, y, s, font, c):
        """Text with its top at y."""
        self.color(c)
        if self.font is not font:
            self.gc.change(font=font.font)
            self.font = font
        if s:
            self.w.poly_text_16(self.gc, x, y + font.ascent, [(0, codes(s))])

    def text_centered(self, cx, y, s, font, c):
        self.text(cx - font.width(s) // 2, y, s, font, c)

    def round_rect(self, x, y, w, h, r, c):
        """One polygon: no overlaps (they would show on see-through windows)."""
        self.poly(round_points(x, y, w, h, r), c)

    def round_outline(self, x, y, w, h, r, c, width=1):
        points = round_points(x, y, w - 1, h - 1, r)
        self.lines(points + points[:1], c, width)

    def gradient(self, x, y, w, h, top, bottom, r=0):
        """A vertical gradient, one row a line; rounded by r."""
        for row in range(h):
            inset = 0
            if r:
                if row < r:
                    dy = r - row - 0.5
                elif row >= h - r:
                    dy = row - (h - r) + 0.5
                else:
                    dy = 0
                if dy:
                    inset = int(round(r - math.sqrt(max(0.0, r * r - dy * dy))))
            self.rect(x + inset, y + row, w - 2 * inset, 1, mix(top, bottom, row / max(1, h - 1)))

    def pinstripes(self, x, y, w, h):
        self.rect(x, y, w, h, PINSTRIPE[0])
        self.rects([(x, row, w, 2) for row in range(y + 2, y + h, 4)], PINSTRIPE[1])

    def image(self, x, y, w, h, data):
        """BGRX rows, sent in bands that fit a request."""
        band = max(1, 200_000 // (w * 4))
        for top in range(0, h, band):
            rows = min(band, h - top)
            self.w.put_image(self.gc, x, y + top, w, rows, X.ZPixmap, screen.root_depth, 0,
                             data[top * w * 4:(top + rows) * w * 4])

    def clear(self, width, height):
        """Everything see-through again (32-bit windows)."""
        self.rect(0, 0, width, height, (0, 0))


# --------------------------------------------------------------------------
# Icons, drawn with primitives into a 48x48 box at (x, y)


def icon_camera(p, x, y):
    p.round_rect(x + 2, y + 12, 44, 30, 6, 0x3A3A3C)
    p.gradient(x + 3, y + 13, 42, 28, 0x8E8E93, 0x48484A, r=5)
    p.round_rect(x + 8, y + 7, 12, 7, 2, 0x48484A)
    p.disc(x + 13, y + 15, 24, 24, 0x1C1C1E)
    p.disc(x + 15, y + 17, 20, 20, 0x3A5A86)
    p.disc(x + 18, y + 20, 14, 14, 0x0E1A2B)
    p.disc(x + 20, y + 21, 5, 5, 0xCFE3FF)
    p.disc(x + 38, y + 16, 4, 4, 0xFF453A)


def icon_selection(p, x, y, hot):
    p.rect(x + 6, y + 8, 36, 30, 0xFFFFFF if not hot else 0xEAF2FF)
    dash = []
    for i in range(0, 36, 6):
        dash.append((x + 6 + i, y + 8, x + 6 + min(i + 3, 35), y + 8))
        dash.append((x + 6 + i, y + 37, x + 6 + min(i + 3, 35), y + 37))
    for i in range(0, 30, 6):
        dash.append((x + 6, y + 8 + i, x + 6, y + 8 + min(i + 3, 29)))
        dash.append((x + 41, y + 8 + i, x + 41, y + 8 + min(i + 3, 29)))
    p.segments(dash, 0x3A3A3C)
    p.line(x + 34, y + 30, x + 46, y + 30, BLUE, 2)
    p.line(x + 40, y + 24, x + 40, y + 36, BLUE, 2)


def icon_window(p, x, y, hot):
    p.round_rect(x + 3, y + 7, 42, 34, 4, 0x8E8E93)
    p.round_rect(x + 4, y + 8, 40, 32, 3, WHITE)
    p.gradient(x + 4, y + 8, 40, 9, 0xF2F2F7, 0xD1D1D6)
    p.line(x + 4, y + 17, x + 43, y + 17, 0xA0A0A5)
    for i, c in enumerate((0xFF5F57, 0xFEBC2E, 0x28C840)):
        p.disc(x + 7 + i * 7, y + 10, 5, 5, c)
    for row in range(3):
        p.rect(x + 9, y + 22 + row * 5, 30 - row * 7, 2, 0xC7C7CC if not hot else 0xA9C7FF)


def icon_screen(p, x, y, hot):
    p.round_rect(x + 2, y + 6, 44, 30, 3, 0x2C2C2E)
    p.gradient(x + 5, y + 9, 38, 24, 0x5AA0FF if hot else 0x6FA8F5, 0x1D4ED8)
    p.poly([(x + 5, y + 33), (x + 20, y + 18), (x + 30, y + 26), (x + 43, y + 15),
            (x + 43, y + 33)], 0x93C5FD)
    p.poly([(x + 19, y + 36), (x + 29, y + 36), (x + 31, y + 42), (x + 17, y + 42)], 0x8E8E93)
    p.rect(x + 13, y + 42, 22, 2, 0x636366)


def stopwatch(p, cx, cy, r, fraction, hot=False, ticks=12):
    p.rect(cx - 3, cy - r - 6, 6, 5, 0x636366)
    p.round_rect(cx - 6, cy - r - 9, 12, 4, 2, 0x8E8E93)
    p.disc(cx - r - 1, cy - r - 1, 2 * r + 2, 2 * r + 2, 0x48484A)
    p.disc(cx - r + 1, cy - r + 1, 2 * r - 2, 2 * r - 2, 0xFFFFFF if not hot else 0xF0F6FF)
    if fraction > 0:
        p.pie(cx - r + 3, cy - r + 3, 2 * r - 6, 2 * r - 6, 90, -360 * fraction, 0xFF9F0A)
    segs = []
    for i in range(ticks):
        a = 2 * math.pi * i / ticks
        segs.append((int(cx + (r - 2) * math.sin(a)), int(cy - (r - 2) * math.cos(a)),
                     int(cx + (r - 2 - r // 5) * math.sin(a)),
                     int(cy - (r - 2 - r // 5) * math.cos(a))))
    p.segments(segs, 0x3A3A3C)
    a = 2 * math.pi * fraction
    p.line(cx, cy, int(cx + (r - 6) * math.sin(a)), int(cy - (r - 6) * math.cos(a)), 0xD70015, 2)
    p.disc(cx - 3, cy - 3, 6, 6, 0x1C1C1E)


def icon_timed(p, x, y, hot):
    stopwatch(p, x + 24, y + 27, 17, 0.3, hot)


# --------------------------------------------------------------------------
# The app's icon, for _NET_WM_ICON: a camera, worked out pixel by pixel
# (4 x 4 samples a pixel), in 64 x 64 units scaled to each size.


def _camera_sample(x, y):
    """(argb) of the camera at a point of its 64 x 64 box, or None."""
    def in_round(x0, y0, x1, y1, r):
        cx, cy = min(max(x, x0 + r), x1 - r), min(max(y, y0 + r), y1 - r)
        return x0 <= x <= x1 and y0 <= y <= y1 and (x - cx) ** 2 + (y - cy) ** 2 <= r * r

    def dist(cx, cy):
        return math.hypot(x - cx, y - cy)
    lens = dist(32, 36)
    if dist(50, 22) <= 3.2:
        return 0xFF453A
    if lens <= 4:
        return 0xCFE3FF if dist(29, 33) <= 3 else 0x0E1A2B
    if lens <= 10:
        return mix(0x6B8FC8, 0x1E3A66, lens / 10)
    if lens <= 14:
        return 0x1C1C1E
    if in_round(4, 16, 60, 56, 8):
        return mix(0x9A9AA0, 0x3A3A3C, (y - 16) / 40)
    if in_round(12, 9, 28, 20, 3):
        return 0x48484A
    return None


def camera_icon(size):
    """ARGB pixels of the camera, size x size."""
    out = []
    k = 64 / size
    for py in range(size):
        for px in range(size):
            r = g = b = a = 0
            for sy in range(4):
                for sx in range(4):
                    c = _camera_sample((px + (sx + 0.5) / 4) * k, (py + (sy + 0.5) / 4) * k)
                    if c is not None:
                        r += c >> 16 & 255
                        g += c >> 8 & 255
                        b += c & 255
                        a += 1
            if a:
                out.append((a * 255 // 16) << 24 | (r // a) << 16 | (g // a) << 8 | (b // a))
            else:
                out.append(0)
    return out


_ICON = None


def icon_property():
    global _ICON
    if _ICON is None:
        _ICON = []
        for size in (16, 24, 32, 48, 64):
            _ICON += [size, size] + camera_icon(size)
    return _ICON


# --------------------------------------------------------------------------
# Windows and widgets


class App:
    def __init__(self):
        self.windows = {}   # X window id -> object handling its events
        self.timers = []    # (when, callback)
        self.tops = []
        self.captures = 0
        self.main = None

    def add(self, window, handler):
        self.windows[window.id] = handler

    def remove(self, window):
        self.windows.pop(window.id, None)

    def after(self, seconds, callback):
        self.timers.append((time.monotonic() + seconds, callback))

    def ours(self, window_id):
        return window_id in self.windows

    def retheme(self):
        """The look changed: new colours, every window painted afresh."""
        if not apply_theme():
            return
        for top in self.tops:
            top.window.change_attributes(background_pixel=pixel(PINSTRIPE[0]))
            top.window.clear_area(0, 0, 0, 0, exposures=True)
        for handler in list(self.windows.values()):
            if isinstance(handler, Button):
                handler.window.change_attributes(background_pixel=pixel(PINSTRIPE[0]))
                handler.draw()
        for top in self.tops:
            top.draw()

    def run(self):
        while self.tops:
            d.flush()
            timeout = None
            if self.timers:
                timeout = max(0.0, min(t for t, _ in self.timers) - time.monotonic())
            if not d.pending_events():
                select.select([d], [], [], timeout)
            while d.pending_events():
                e = d.next_event()
                if (e.type == X.PropertyNotify and manager is not None
                        and e.window.id == manager.id and e.atom == XSETTINGS_ATOM):
                    self.retheme()
                    continue
                target = self.windows.get(getattr(e, "window", None) and e.window.id)
                if target is not None:
                    target.event(e)
            now = time.monotonic()
            due = [t for t in self.timers if t[0] <= now]
            self.timers = [t for t in self.timers if t[0] > now]
            for _, callback in due:
                callback()


app = App()


class TopLevel:
    """A framed top-level window."""

    MASK = (X.ExposureMask | X.KeyPressMask | X.StructureNotifyMask | X.ButtonPressMask
            | X.ButtonReleaseMask | X.PointerMotionMask)

    def __init__(self, title, width, height, resizable=False):
        self.width, self.height = width, height
        self.window = root.create_window(0, 0, width, height, 0, screen.root_depth,
                                         X.InputOutput, X.CopyFromParent,
                                         background_pixel=pixel(PINSTRIPE[0]),
                                         event_mask=self.MASK)
        self.window.set_wm_name(title)
        self.window.change_property(NET_WM_NAME, UTF8, 8, title.encode("utf-8"))
        self.window.set_wm_class("grab", "Grab")
        self.window.set_wm_protocols([WM_DELETE])
        self.window.change_property(NET_WM_ICON, Xatom.CARDINAL, 32, icon_property())
        if not resizable:
            self.window.set_wm_normal_hints(flags=Xutil.PMinSize | Xutil.PMaxSize,
                                            min_width=width, min_height=height,
                                            max_width=width, max_height=height)
        self.p = Painter(self.window)
        app.add(self.window, self)
        app.tops.append(self)

    def show(self):
        self.window.map()

    def hide(self):
        self.window.unmap()

    def close(self):
        app.remove(self.window)
        if self in app.tops:
            app.tops.remove(self)
        self.window.destroy()

    def event(self, e):
        if e.type == X.Expose and e.count == 0:
            self.draw()
        elif e.type == X.ConfigureNotify:
            if (e.width, e.height) != (self.width, self.height):
                self.width, self.height = e.width, e.height
                self.resized()
        elif e.type == X.ClientMessage and e.client_type == WM_PROTOCOLS:
            if e.data[1][0] == WM_DELETE:
                self.close()
        elif e.type == X.KeyPress:
            self.key(d.keycode_to_keysym(e.detail, 0), e.state)
        elif e.type == X.ButtonPress:
            self.press(e.event_x, e.event_y)
        elif e.type == X.MotionNotify:
            self.motion(e.event_x, e.event_y)
        elif e.type == X.ButtonRelease:
            self.release(e.event_x, e.event_y)

    def draw(self):
        self.p.pinstripes(0, 0, self.width, self.height)

    def resized(self):
        pass

    def key(self, keysym, state):
        pass

    def press(self, x, y):
        pass

    def motion(self, x, y):
        pass

    def release(self, x, y):
        pass


class Button:
    """A subwindow that lights up under the pointer and acts on a click."""

    MASK = (X.ExposureMask | X.EnterWindowMask | X.LeaveWindowMask | X.ButtonPressMask
            | X.ButtonReleaseMask)

    def __init__(self, parent, x, y, width, height, label, on_click, icon=None, default=False):
        self.width, self.height = width, height
        self.label, self.on_click, self.icon, self.default = label, on_click, icon, default
        self.window = parent.create_window(x, y, width, height, 0, screen.root_depth,
                                           X.InputOutput, X.CopyFromParent,
                                           background_pixel=pixel(PINSTRIPE[0]),
                                           event_mask=self.MASK)
        self.p = Painter(self.window)
        self.hot = self.down = False
        app.add(self.window, self)
        self.window.map()

    def event(self, e):
        if e.type == X.Expose and e.count == 0:
            self.draw()
        elif e.type == X.EnterNotify:
            self.hot = True
            self.draw()
        elif e.type == X.LeaveNotify:
            self.hot = self.down = False
            self.draw()
        elif e.type == X.ButtonPress and e.detail == 1:
            self.down = True
            self.draw()
        elif e.type == X.ButtonRelease and e.detail == 1:
            inside = 0 <= e.event_x < self.width and 0 <= e.event_y < self.height
            was_down, self.down = self.down, False
            self.draw()
            if was_down and inside:
                self.on_click()

    def draw(self):
        p, w, h = self.p, self.width, self.height
        # Painting the whole window first starts its picture afresh.
        p.pinstripes(0, 0, w, h)
        if self.icon:
            self.draw_tile(p, w, h)
        else:
            self.draw_push(p, w, h)

    def draw_tile(self, p, w, h):
        if self.down:
            top, bottom = 0x9CC0FF, 0x74A3F5
        elif self.hot:
            top, bottom = 0xEEF5FF, 0xC9DDFF
        else:
            top, bottom = BUTTON
        p.round_rect(1, 2, w - 2, h - 2, 12, 0xD2D2D7)
        p.round_rect(0, 0, w, h - 2, 12, BLUE if self.hot else BORDER)
        p.gradient(1, 1, w - 2, h - 4, top, bottom, r=11)
        self.icon(p, (w - 48) // 2, 12, self.hot)
        p.text_centered(w // 2, h - 30, self.label, BOLD, TEXT)

    def draw_push(self, p, w, h):
        if self.default:
            top, bottom = (0x5EA2FF, 0x2B6FE8) if not self.down else (0x2B6FE8, 0x1F56C2)
            fg = WHITE
        else:
            top, bottom = BUTTON_PUSH if not self.down else (0xDADADF, 0xCACACF)
            fg = TEXT
        if self.hot and not self.down:
            top = mix(top, WHITE, 0.25)
        p.round_rect(0, 1, w, h - 1, 7, 0xC7C7CC)
        p.round_rect(0, 0, w, h - 1, 7, 0x1F56C2 if self.default else BORDER)
        p.gradient(1, 1, w - 2, h - 3, top, bottom, r=6)
        p.text_centered(w // 2, (h - 1 - BODY.height) // 2, self.label, BODY, fg)


# --------------------------------------------------------------------------
# Capturing


def grab_area(window, x, y, w, h):
    """BGRX pixels of an area of a window, read in bands of about 1 MB."""
    rows = max(1, 1_000_000 // (w * 4))
    parts = []
    for top in range(0, h, rows):
        n = min(rows, h - top)
        parts.append(window.get_image(x, y + top, w, n, X.ZPixmap, 0xFFFFFFFF).data)
    return b"".join(parts)


def screen_size():
    return screen.width_in_pixels, screen.height_in_pixels


def grab_screen_area(x, y, w, h):
    sw, sh = screen_size()
    x, y = max(0, x), max(0, y)
    w, h = max(1, min(w, sw - x)), max(1, min(h, sh - y))
    return w, h, grab_area(root, x, y, w, h)


def _text(prop):
    if prop is None or not prop.value:
        return None
    value = prop.value
    if isinstance(value, bytes):
        return value.decode("utf-8", "replace")
    return str(value)


def window_info(window):
    """(name, application) of a window, or None."""
    try:
        name = _text(window.get_full_property(NET_WM_NAME, UTF8))
        if not name:
            name = window.get_wm_name()
            if isinstance(name, bytes):
                name = name.decode("latin-1")
        cls = window.get_wm_class()
    except error.XError:
        return None
    if not name:
        return None
    return name, (cls[1] if cls else "")


class Target:
    """A window to capture: where it is on the screen and what it is."""

    def __init__(self, window, name, app_name, x, y, w, h):
        self.window, self.name, self.app = window, name, app_name
        self.x, self.y, self.w, self.h = x, y, w, h

    def contains(self, px, py):
        return self.x <= px < self.x + self.w and self.y <= py < self.y + self.h

    def capture(self):
        """The window's own pixels (whole, even if covered, where the server
        can), else what the screen shows of it."""
        try:
            return self.w, self.h, grab_area(self.window, 0, 0, self.w, self.h)
        except error.XError:
            return grab_screen_area(self.x, self.y, self.w, self.h)


def app_windows():
    """Viewable named top-levels, topmost first, not ours (under a window
    manager, the client window inside each frame names it)."""
    found = []
    for w in root.query_tree().children:
        if app.ours(w.id):
            continue
        try:
            if w.get_attributes().map_state != X.IsViewable:
                continue
            geo = w.get_geometry()
        except error.XError:
            continue
        if geo.width < 60 or geo.height < 40:
            continue
        info = window_info(w)
        if info is None:
            try:
                for child in w.query_tree().children:
                    info = window_info(child)
                    if info:
                        break
            except error.XError:
                pass
        if info:
            found.append(Target(w, info[0], info[1], geo.x, geo.y, geo.width, geo.height))
    found.reverse()
    return found


# --------------------------------------------------------------------------
# Overlays: over the whole screen, see-through where the server can


class Overlay:
    """A frameless window over the whole screen. Live (32-bit, see-through)
    with a compositor; else over a frozen, dimmed picture of the screen,
    with the highlight made of small windows moved around."""

    MASK = (X.ExposureMask | X.KeyPressMask | X.ButtonPressMask | X.ButtonReleaseMask
            | X.PointerMotionMask | X.StructureNotifyMask)

    def __init__(self, shape):
        self.width, self.height = screen_size()
        self.cursor = shape
        self.frozen = None
        if LIVE:
            self.window = root.create_window(
                0, 0, self.width, self.height, 0, 32, X.InputOutput, _VIS32.visual_id,
                background_pixel=0, border_pixel=0, colormap=_CMAP32,
                override_redirect=1, event_mask=self.MASK, cursor=shape)
        else:
            w, h, data = grab_screen_area(0, 0, self.width, self.height)
            dim = bytes(int(v * 0.62) for v in range(256))
            self.frozen = (w, h, data, data.translate(dim))
            self.window = root.create_window(
                0, 0, self.width, self.height, 0, screen.root_depth, X.InputOutput,
                X.CopyFromParent, background_pixel=pixel(0x202020), override_redirect=1,
                event_mask=self.MASK, cursor=shape)
            # The highlight: four edges and a label, moved around.
            self.edges = [self.child(BLUE) for _ in range(4)]
            self.label = self.child(0x1C1C1E, X.ExposureMask)
            self.label_text = ("", "")
            app.add(self.label, self)
        self.window.set_wm_name("Grab Overlay")
        self.window.set_wm_class("grab", "Grab")
        self.p = Painter(self.window, argb=LIVE)
        app.add(self.window, self)
        app.tops.append(self)
        self.window.map()

    def child(self, color, mask=0):
        return self.window.create_window(0, 0, 1, 1, 0, screen.root_depth, X.InputOutput,
                                         X.CopyFromParent, background_pixel=pixel(color),
                                         event_mask=mask)

    def close(self):
        d.ungrab_pointer(X.CurrentTime)
        d.ungrab_keyboard(X.CurrentTime)
        app.remove(self.window)
        if not LIVE:
            app.remove(self.label)
        if self in app.tops:
            app.tops.remove(self)
        self.window.destroy()
        d.flush()

    def event(self, e):
        if e.type == X.MapNotify:
            # Viewable now: input comes here, even keys.
            self.window.grab_pointer(False, X.ButtonPressMask | X.ButtonReleaseMask
                                     | X.PointerMotionMask, X.GrabModeAsync, X.GrabModeAsync,
                                     X.NONE, self.cursor, X.CurrentTime)
            self.window.grab_keyboard(False, X.GrabModeAsync, X.GrabModeAsync, X.CurrentTime)
            p = root.query_pointer()
            self.motion(p.root_x, p.root_y)
        elif e.type == X.Expose and e.count == 0:
            if not LIVE and e.window.id == self.label.id:
                self.draw_label()
            elif e.window.id == self.window.id:
                self.draw()
        elif e.type == X.KeyPress:
            self.key(d.keycode_to_keysym(e.detail, 0))
        elif e.type == X.ButtonPress and e.detail == 1:
            self.press(e.root_x, e.root_y)
        elif e.type == X.MotionNotify:
            self.motion(e.root_x, e.root_y)
        elif e.type == X.ButtonRelease and e.detail == 1:
            self.release(e.root_x, e.root_y)

    # What the modes draw.

    def draw(self):
        if self.frozen:
            w, h, _, dim = self.frozen
            self.p.image(0, 0, w, h, dim)
            return
        self.paint()

    def paint(self):
        pass

    def highlight(self, x, y, w, h, title, detail):
        """Frozen mode: the edges and label around an area."""
        for edge, (ex, ey, ew, eh) in zip(self.edges, ((x, y, w, 3), (x, y + h - 3, w, 3),
                                                       (x, y, 3, h), (x + w - 3, y, 3, h))):
            edge.configure(x=ex, y=ey, width=max(1, ew), height=max(1, eh))
            edge.map()
        self.label_text = (title, detail)
        lw = max(BOLD.width(title), SMALL.width(detail)) + 24
        self.label_size = (min(lw, 520), 42)
        lx = max(0, min(x + (w - self.label_size[0]) // 2, self.width - self.label_size[0]))
        ly = max(0, min(y + (h - 42) // 2, self.height - 42))
        self.label.configure(x=lx, y=ly, width=self.label_size[0], height=42)
        self.label.map()
        self.draw_label()

    def unhighlight(self):
        for edge in self.edges:
            edge.unmap()
        self.label.unmap()

    def draw_label(self):
        title, detail = self.label_text
        lp = getattr(self, "lp", None) or Painter(self.label)
        self.lp = lp
        w, _ = self.label_size
        lp.rect(0, 0, w, 42, 0x1C1C1E)
        lp.text_centered(w // 2, 6, BOLD.fit(title, w - 16), BOLD, WHITE)
        lp.text_centered(w // 2, 24, detail, SMALL, 0xC7C7CC)

    def pill(self, cx, y, title, detail=None, icon=None):
        """A dark rounded label, centred on cx (live mode)."""
        p = self.p
        tw = BOLD.width(title)
        dw = SMALL.width(detail) if detail else 0
        iw = 40 if icon else 0
        w = min(max(tw, dw) + 32 + iw, self.width - 40)
        h = 46 if detail else 32
        x = max(20, min(cx - w // 2, self.width - w - 20))
        p.round_rect(x, y + 2, w, h, 12, (0x000000, 60))
        p.round_rect(x, y, w, h, 12, (0x1C1C1E, 225))
        tx = x + 16 + iw
        if icon:
            icon(p, x + 10, y + (h - 24) // 2)
        p.text(tx, y + (7 if detail else (h - BOLD.height) // 2),
               BOLD.fit(title, w - 32 - iw), BOLD, WHITE)
        if detail:
            p.text(tx, y + 25, detail, SMALL, 0xC7C7CC)

    def hint(self, text):
        self.pill(self.width // 2, 28, text)

    # Input, by the modes.

    def key(self, keysym):
        if keysym == 0xFF1B:
            self.cancel()

    def cancel(self):
        self.close()
        app.main.show()

    def press(self, x, y):
        pass

    def motion(self, x, y):
        pass

    def release(self, x, y):
        pass

    def shoot(self, take, what):
        """Away first, then the capture, once the screen has settled."""
        frozen = self.frozen
        self.close()

        def later():
            w, h, data = take(frozen)
            flash()
            app.main.show()
            Preview(w, h, data, what)
        app.after(0.0 if frozen else 0.3, later)


def mini_camera(p, x, y):
    """A 24x24 camera, drawn in white (for dark labels)."""
    p.round_rect(x + 1, y + 7, 22, 14, 3, WHITE)
    p.round_rect(x + 5, y + 4, 7, 4, 1, WHITE)
    p.disc(x + 7, y + 9, 10, 10, (0x1C1C1E, 255))
    p.disc(x + 9, y + 11, 6, 6, WHITE)


class WindowShot(Overlay):
    """The window under the pointer lights up; a click captures it."""

    def __init__(self):
        self.targets = app_windows()
        self.hot = None
        super().__init__(HAND)

    def paint(self):
        p = self.p
        p.clear(self.width, self.height)
        t = self.hot
        if t is not None:
            p.round_rect(t.x, t.y, t.w, t.h, 8, (BLUE, 70))
            p.round_outline(t.x, t.y, t.w, t.h, 8, (BLUE, 235), 3)
            self.pill(t.x + t.w // 2, t.y + t.h // 2 - 23, t.name,
                      "%s%d × %d" % (t.app + "  ·  " if t.app else "", t.w, t.h),
                      mini_camera)
        self.hint("Click a window to capture it  ·  Space: whole screen  ·  "
                  "Tab: list  ·  Esc: cancel")

    def motion(self, x, y):
        hot = next((t for t in self.targets if t.contains(x, y)), None)
        if hot is not self.hot:
            self.hot = hot
            if self.frozen:
                if hot is None:
                    self.unhighlight()
                else:
                    self.highlight(hot.x, hot.y, hot.w, hot.h, hot.name,
                                   "%d × %d" % (hot.w, hot.h))
            else:
                self.paint()

    def release(self, x, y):
        self.motion(x, y)
        if self.hot is not None:
            t = self.hot
            self.shoot(lambda frozen: t.capture(), t.name)

    def key(self, keysym):
        if keysym == 0x20:
            self.shoot(lambda frozen: frozen[:3] if frozen else grab_screen_area(
                0, 0, self.width, self.height), "Screen")
        elif keysym == 0xFF09:
            self.close()
            Picker()
        elif keysym == 0xFF0D and self.hot is not None:
            self.release(self.hot.x, self.hot.y)
        else:
            super().key(keysym)


class SelectionShot(Overlay):
    """The screen dims; dragging cuts a bright rectangle out of it."""

    def __init__(self):
        self.start = None
        self.box = None
        self.pointer = (0, 0)
        super().__init__(CROSSHAIR)

    def paint(self):
        p, W, H = self.p, self.width, self.height
        shade = (0x000000, 110)
        if self.box is None:
            p.rect(0, 0, W, H, shade)
            self.hint("Drag over the area to capture  ·  Esc: cancel")
            return
        x, y, w, h = self.box
        p.clear(W, H)
        # Around the selection: shade; inside: the live screen.
        p.rects([(0, 0, W, y), (0, y + h, W, H - y - h), (0, y, x, h),
                 (x + w, y, W - x - w, h)], shade)
        p.lines([(x, y), (x + w - 1, y), (x + w - 1, y + h - 1), (x, y + h - 1), (x, y)],
                (WHITE, 230))
        for hx, hy in ((x, y), (x + w, y), (x, y + h), (x + w, y + h)):
            p.disc(hx - 4, hy - 4, 8, 8, (WHITE, 255))
            p.ring(hx - 4, hy - 4, 8, 8, (BLUE, 255), 1)
        label = "%d × %d" % (w, h)
        below = y + h + 10 if y + h + 50 < H else max(4, y - 42)
        self.pill(x + w // 2, below, label)

    def motion(self, x, y):
        self.pointer = (x, y)
        if self.start is None:
            return
        x0, y0 = self.start
        x1 = max(0, min(x, self.width - 1))
        y1 = max(0, min(y, self.height - 1))
        self.box = (min(x0, x1), min(y0, y1), abs(x1 - x0) + 1, abs(y1 - y0) + 1)
        if self.frozen:
            bx, by, bw, bh = self.box
            self.highlight(bx, by, bw, bh, "%d × %d" % (bw, bh), "Release to capture")
        else:
            self.paint()

    def press(self, x, y):
        self.start = (x, y)
        self.box = None

    def release(self, x, y):
        if self.start is None:
            return
        self.motion(x, y)
        self.start = None
        if not self.box or self.box[2] < 4 or self.box[3] < 4:
            self.box = None
            if not self.frozen:
                self.paint()
            return
        bx, by, bw, bh = self.box

        def take(frozen):
            if frozen:
                w, _, data, _ = frozen
                return bw, bh, crop(data, w, bx, by, bw, bh)
            return grab_screen_area(bx, by, bw, bh)
        self.shoot(take, "Selection")


def flash():
    """A camera's flash over the screen, where windows can be see-through."""
    if not LIVE:
        return
    w, h = screen_size()
    window = root.create_window(0, 0, w, h, 0, 32, X.InputOutput, _VIS32.visual_id,
                                background_pixel=0, border_pixel=0, colormap=_CMAP32,
                                override_redirect=1)
    p = Painter(window, argb=True)
    window.map()
    started = time.monotonic()

    def step():
        t = (time.monotonic() - started) / 0.35
        if t >= 1:
            window.destroy()
            return
        p.rect(0, 0, w, h, (WHITE, int(200 * (1 - t) ** 2)))
        app.after(0.03, step)
    step()


# --------------------------------------------------------------------------
# The main window


class Main(TopLevel):
    TILE = 112

    def __init__(self):
        n = 4
        super().__init__("Grab", 28 + n * self.TILE + (n - 1) * 14 + 28, 262)
        y = 92
        for i, (label, icon, action) in enumerate((
                ("Selection", icon_selection, self.selection),
                ("Window", icon_window, self.window_shot),
                ("Screen", icon_screen, self.screen),
                ("Timed Screen", icon_timed, self.timed))):
            Button(self.window, 28 + i * (self.TILE + 14), y, self.TILE, self.TILE + 8, label,
                   action, icon=icon)
        Button(self.window, self.width - 14 - 104, self.height - 27, 104, 24, "Window List…",
               self.window_list)
        self.status = "Choose what to capture."
        app.main = self

    def draw(self):
        p, w, h = self.p, self.width, self.height
        p.pinstripes(0, 0, w, h)
        p.gradient(0, 0, w, 74, *BAR)
        p.line(0, 74, w, 74, BAR_LINE[0])
        icon_camera(p, 22, 12)
        p.text(84, 14, "Grab", TITLE, TEXT)
        p.text(84, 42, "Capture the screen, a window or a selection", BODY, TEXT_DIM)
        p.line(0, h - 32, w, h - 32, BAR_LINE[1])
        p.gradient(0, h - 31, w, 31, *BAR_FOOT)
        mode = "live overlay" if LIVE else "frozen screen"
        p.text(14, h - 23, "%s  ·  %s" % (self.status, mode), SMALL, TEXT_DIM)

    def set_status(self, text):
        self.status = text
        self.draw()

    def key(self, keysym, state):
        actions = {ord("a"): self.selection, ord("w"): self.window_shot,
                   ord("l"): self.window_list, ord("s"): self.screen, ord("t"): self.timed}
        if keysym in actions:
            actions[keysym]()
        elif keysym == 0xFF1B:
            self.close()

    def close(self):
        super().close()
        for top in list(app.tops):
            top.close()

    def away(self, then):
        """Hides Grab, and acts once the screen has settled."""
        self.hide()
        d.flush()
        app.after(0.35, then)

    def screen(self):
        def shoot():
            w, h = screen_size()
            w, h, data = grab_screen_area(0, 0, w, h)
            flash()
            self.show()
            Preview(w, h, data, "Screen")
        self.away(shoot)

    def selection(self):
        self.away(SelectionShot)

    def window_shot(self):
        self.away(WindowShot)

    def window_list(self):
        Picker()

    def timed(self):
        Timer(self)


# --------------------------------------------------------------------------
# Window list, with the window it points at framed on the screen


class Frame:
    """Four thin frameless windows around an area of the screen."""

    def __init__(self, color=BLUE, width=4):
        self.width = width
        self.edges = [root.create_window(0, 0, 1, 1, 0, screen.root_depth, X.InputOutput,
                                         X.CopyFromParent, background_pixel=pixel(color),
                                         override_redirect=1) for _ in range(4)]
        self.shown = False

    def show(self, x, y, w, h):
        t = self.width
        for edge, (ex, ey, ew, eh) in zip(self.edges, ((x - t, y - t, w + 2 * t, t),
                                                       (x - t, y + h, w + 2 * t, t),
                                                       (x - t, y, t, h), (x + w, y, t, h))):
            edge.configure(x=ex, y=ey, width=max(1, ew), height=max(1, eh))
            if not self.shown:
                edge.map()
        self.shown = True

    def hide(self):
        if self.shown:
            for edge in self.edges:
                edge.unmap()
        self.shown = False

    def destroy(self):
        for edge in self.edges:
            edge.destroy()


class Picker(TopLevel):
    ROW = 40
    TOP = 56

    def __init__(self):
        self.items = app_windows()[:14]
        height = self.TOP + max(1, len(self.items)) * self.ROW + 18
        super().__init__("Choose a Window", 460, height)
        self.hot = -1
        self.frame = Frame()
        self.show()

    def row_at(self, y):
        i = (y - self.TOP) // self.ROW
        return i if 0 <= i < len(self.items) and y >= self.TOP else -1

    def draw(self):
        p, w, h = self.p, self.width, self.height
        p.pinstripes(0, 0, w, h)
        p.text(18, 14, "Click the window to capture", BOLD, TEXT)
        p.text(18, 32, "%d windows  ·  ↑↓ and Return work too" % len(self.items),
               SMALL, TEXT_DIM)
        p.round_rect(12, self.TOP - 4, w - 24, h - self.TOP - 8, 9, BORDER)
        p.round_rect(13, self.TOP - 3, w - 26, h - self.TOP - 10, 8, SURFACE)
        if not self.items:
            p.text(28, self.TOP + 10, "No windows to capture.", BODY, TEXT_DIM)
        for i, t in enumerate(self.items):
            self.draw_row(i)

    def draw_row(self, i):
        p, w = self.p, self.width
        t = self.items[i]
        y = self.TOP + i * self.ROW
        hot = i == self.hot
        p.rect(16, y, w - 32, self.ROW, SURFACE)
        if hot:
            p.round_rect(16, y + 1, w - 32, self.ROW - 2, 7, BLUE)
        fg = WHITE if hot else TEXT
        dim = 0xDCE8FF if hot else TEXT_DIM
        size = "%d × %d" % (t.w, t.h)
        # A little window as the icon.
        p.round_rect(26, y + 11, 20, 16, 3, WHITE if hot else 0x8E8E93)
        p.rect(28, y + 16, 16, 9, BLUE if hot else SURFACE)
        p.text(56, y + 5, BODY.fit(t.name, w - 170), BODY, fg)
        p.text(56, y + 22, SMALL.fit(t.app or "", w - 170), SMALL, dim)
        p.text(w - 28 - SMALL.width(size), y + 13, size, SMALL, dim)

    def set_hot(self, row):
        if row == self.hot:
            return
        old, self.hot = self.hot, row
        for i in (old, row):
            if 0 <= i < len(self.items):
                self.draw_row(i)
        if row >= 0:
            t = self.items[row]
            self.frame.show(t.x, t.y, t.w, t.h)
        else:
            self.frame.hide()

    def motion(self, x, y):
        self.set_hot(self.row_at(y))

    def release(self, x, y):
        row = self.row_at(y)
        if row >= 0:
            self.capture(row)

    def capture(self, row):
        t = self.items[row]
        self.close()

        def later():
            w, h, data = t.capture()
            Preview(w, h, data, t.name)
        app.after(0.15, later)

    def key(self, keysym, state):
        if keysym == 0xFF1B:
            self.close()
        elif keysym in (0xFF52, 0xFF54) and self.items:
            step = -1 if keysym == 0xFF52 else 1
            self.set_hot(max(0, min(len(self.items) - 1, self.hot + step)))
        elif keysym == 0xFF0D and self.hot >= 0:
            self.capture(self.hot)

    def close(self):
        self.frame.destroy()
        super().close()


# --------------------------------------------------------------------------
# Images


def scale(data, w, h, nw, nh):
    """Nearest-neighbour scaling of BGRX rows."""
    if (nw, nh) == (w, h):
        return data
    view = memoryview(data)
    xs = [(x * w // nw) * 4 for x in range(nw)]
    out = []
    for y in range(nh):
        row = view[(y * h // nh) * w * 4:]
        out.append(b"".join(row[x:x + 4] for x in xs))
    return b"".join(out)


def crop(data, w, x, y, cw, ch):
    return b"".join(data[(y + row) * w * 4 + x * 4:(y + row) * w * 4 + (x + cw) * 4]
                    for row in range(ch))


def fit(w, h, max_w, max_h):
    k = min(max_w / w, max_h / h, 1.0)
    return max(1, int(w * k)), max(1, int(h * k)), k


# --------------------------------------------------------------------------
# Timed screen


class Timer(TopLevel):
    SECONDS = 10

    def __init__(self, main):
        self.main = main
        super().__init__("Timed Screen", 300, 250)
        self.started = time.monotonic()
        self.cancel = Button(self.window, 300 - 100, 250 - 42, 84, 26, "Cancel", self.close)
        self.done = False
        self.show()
        self.tick()

    def left(self):
        return max(0.0, self.SECONDS - (time.monotonic() - self.started))

    def tick(self):
        if self.done or self not in app.tops:
            return
        if self.left() <= 0:
            self.done = True
            self.close()
            self.main.screen()
            return
        self.draw()
        app.after(0.1, self.tick)

    def draw(self):
        p, w = self.p, self.width
        p.pinstripes(0, 0, w, self.height)
        left = self.left()
        stopwatch(p, 86, 112, 62, 1 - left / self.SECONDS, ticks=60)
        n = str(int(math.ceil(left)))
        p.text(170, 74, n, BIG, TEXT)
        p.text(170, 116, "seconds", BODY, TEXT_DIM)
        p.text(18, 208, "Arrange the screen.", SMALL, TEXT_DIM)
        p.text(18, 222, "Grab hides itself first.", SMALL, TEXT_DIM)

    def key(self, keysym, state):
        if keysym == 0xFF1B:
            self.close()

    def close(self):
        self.done = True
        super().close()


# --------------------------------------------------------------------------
# A capture


def write_png(path, w, h, bgrx):
    rgb = bytearray(w * h * 3)
    rgb[0::3] = bgrx[2::4]
    rgb[1::3] = bgrx[1::4]
    rgb[2::3] = bgrx[0::4]
    stride = w * 3
    raw = b"".join(b"\x00" + rgb[y * stride:(y + 1) * stride] for y in range(h))

    def chunk(kind, data):
        return (struct.pack(">I", len(data)) + kind + data
                + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF))

    with open(path, "wb") as f:
        f.write(b"\x89PNG\r\n\x1a\n")
        f.write(chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)))
        f.write(chunk(b"IDAT", zlib.compress(raw, 6)))
        f.write(chunk(b"IEND", b""))


def pictures_folder():
    home = os.path.expanduser("~")
    folder = os.path.join(home, "Pictures")
    return folder if os.path.isdir(folder) else home


class Preview(TopLevel):
    BAR = 48

    def __init__(self, w, h, data, what):
        app.captures += 1
        self.image = (w, h, data)
        self.what = what
        self.vw, self.vh, self.k = fit(w, h, 900, 560)
        self.view = scale(data, w, h, self.vw, self.vh)
        self.pad = 24
        width = max(self.vw + 2 * self.pad, 440)
        super().__init__("Untitled %d" % app.captures, width, self.vh + 2 * self.pad + self.BAR)
        self.message = "%s  ·  %d × %d pixels" % (what, w, h)
        by = self.height - self.BAR + 11
        Button(self.window, width - 16 - 84, by, 84, 26, "Save", self.save, default=True)
        Button(self.window, width - 16 - 84 - 10 - 84, by, 84, 26, "Close", self.close)
        self.show()

    def draw(self):
        p, w = self.p, self.width
        p.pinstripes(0, 0, w, self.height)
        x, y = (w - self.vw) // 2, self.pad
        # A soft shadow: rounded rings, lighter outwards.
        for i in range(8, 0, -1):
            p.round_rect(x - i, y - i + 3, self.vw + 2 * i, self.vh + 2 * i, i + 2,
                         mix(SHADOW, PINSTRIPE[0], i / 9))
        p.rect(x - 1, y - 1, self.vw + 2, self.vh + 2, 0x8E8E93)
        p.image(x, y, self.vw, self.vh, self.view)
        top = self.height - self.BAR
        p.line(0, top, w, top, BAR_LINE[1])
        p.gradient(0, top + 1, w, self.BAR - 1, *BAR_FOOT)
        p.text(16, top + 17, SMALL.fit(self.message, w - 230), SMALL, TEXT_DIM)

    def save(self):
        w, h, data = self.image
        name = time.strftime("Grab %Y-%m-%d at %H.%M.%S.png")
        path = os.path.join(pictures_folder(), name)
        try:
            write_png(path, w, h, data)
            self.message = "Saved to " + path
        except OSError as err:
            self.message = "Not saved: " + str(err)
        self.draw()

    def key(self, keysym, state):
        if keysym in (ord("s"), ord("S")):
            self.save()
        elif keysym == 0xFF1B:
            self.close()


def main():
    apply_theme()
    Main().show()
    app.run()


if __name__ == "__main__":
    try:
        main()
    except KeyboardInterrupt:
        sys.exit(0)
