//! Where the screen is cut. The pointer cuts: moved left and right it holds
//! a vertical line, up and down a horizontal one. Nothing changes before
//! Enter.

use std::cell::RefCell;

use windows::Win32::{
    Graphics::{
        Direct2D::{Common::*, *},
        DirectComposition::*,
        DirectWrite::*,
    },
    System::DataExchange::COPYDATASTRUCT,
    UI::Shell::{SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW},
};
use windows_numerics::Vector2;

use super::*;
use layout::{Area, Layout, Node, snap};

/// Of the length: 1/2 is (1, 2).
type Share = Option<(i32, i32)>;

struct State {
    node: Node,
    tear: bool,
    pointer: (i32, i32),
    vertical: bool,
    /// How far the pointer went lately, each way.
    gone: (f32, f32),
    changed: bool,
    /// Enter, or Escape.
    done: Option<bool>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

impl State {
    fn moved(&mut self, to: (i32, i32)) {
        let went = |a: i32, b: i32| (a - b).abs() as f32;
        self.gone.0 = self.gone.0 * 0.9 + went(to.0, self.pointer.0);
        self.gone.1 = self.gone.1 * 0.9 + went(to.1, self.pointer.1);
        // Not at once, for the line not to jump at a slanting move.
        let (one, other) = if self.vertical {
            self.gone
        } else {
            (self.gone.1, self.gone.0)
        };
        if other > one * 1.5 && other > 4.0 {
            self.vertical = !self.vertical;
        }
        self.pointer = to;
    }

    /// The area under the pointer, where the cut goes, and its share.
    fn cut(&self) -> Option<(Area, i32, Share)> {
        let (x, y) = self.pointer;
        let area = self.node.areas().into_iter().find(|a| a.has(x, y))?;
        let (at, share) = if self.vertical {
            snap(area.x, area.w, x)
        } else {
            snap(area.y, area.h, y)
        };
        Some((area, at, share))
    }
}

unsafe extern "system" fn proc(w: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let point = || {
        (
            (lp.0 & 0xffff) as i16 as i32,
            (lp.0 >> 16 & 0xffff) as i16 as i32,
        )
    };
    let known = STATE.with_borrow_mut(|state| {
        let Some(s) = state else {
            return false;
        };
        match m {
            WM_MOUSEMOVE => s.moved(point()),
            WM_LBUTTONDOWN => {
                s.pointer = point();
                if let Some((_, at, _)) = s.cut() {
                    s.node.cut(s.pointer, s.vertical, at);
                }
            }
            WM_RBUTTONDOWN => s.node.join(point()),
            WM_KEYDOWN => match VIRTUAL_KEY(wp.0 as u16) {
                VK_RETURN => s.done = Some(true),
                VK_ESCAPE => s.done = Some(false),
                VK_T => s.tear = !s.tear,
                _ => return false,
            },
            WM_CLOSE => s.done = Some(false),
            _ => return false,
        }
        s.changed = true;
        true
    });
    match m {
        _ if known => LRESULT(0),
        // The line is the pointer.
        WM_SETCURSOR => {
            unsafe { SetCursor(None) };
            LRESULT(1)
        }
        _ => unsafe { DefWindowProcW(w, m, wp, lp) },
    }
}

struct Canvas {
    chain: IDXGISwapChain1,
    context: ID2D1DeviceContext,
    brush: ID2D1SolidColorBrush,
    write: IDWriteFactory,
    big: IDWriteTextFormat,
    small: IDWriteTextFormat,
    size: (f32, f32),
    _composition: (
        IDCompositionDevice,
        IDCompositionTarget,
        IDCompositionVisual,
    ),
}

// Greys with a steel tint, from the darkest.
const DARK: (f32, f32, f32) = (0.05, 0.065, 0.08);
const PLATE: (f32, f32, f32) = (0.12, 0.14, 0.165);
const EDGE: (f32, f32, f32) = (0.36, 0.41, 0.46);
const STEEL: (f32, f32, f32) = (0.62, 0.68, 0.74);
const LIGHT: (f32, f32, f32) = (0.90, 0.93, 0.96);

impl Canvas {
    fn new(window: HWND, size: (i32, i32), adapter: &IDXGIAdapter1) -> Result<Self> {
        unsafe {
            let (device, _) = moving::device(adapter)?;
            let dxgi: IDXGIDevice = device.cast()?;
            let factory: IDXGIFactory2 = adapter.GetParent()?;
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: size.0 as u32,
                Height: size.1 as u32,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                ..Default::default()
            };
            let chain = factory.CreateSwapChainForComposition(&device, &desc, None)?;
            let composition: IDCompositionDevice = DCompositionCreateDevice(&dxgi)?;
            let target = composition.CreateTargetForHwnd(window, true)?;
            let visual = composition.CreateVisual()?;
            visual.SetContent(&chain)?;
            target.SetRoot(&visual)?;
            composition.Commit()?;
            let d2d: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let context = d2d
                .CreateDevice(&dxgi)?
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            context.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let brush = context.CreateSolidColorBrush(&colour(LIGHT, 1.0), None)?;
            let write: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let format = |size: f32| -> Result<IDWriteTextFormat> {
                let format = write.CreateTextFormat(
                    w!("Segoe UI"),
                    None,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!("en-us"),
                )?;
                format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
                format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                Ok(format)
            };
            Ok(Canvas {
                big: format(22.0)?,
                small: format(15.0)?,
                chain,
                context,
                brush,
                write,
                size: (size.0 as f32, size.1 as f32),
                _composition: (composition, target, visual),
            })
        }
    }

    fn fill(&self, r: D2D_RECT_F, of: (f32, f32, f32), alpha: f32) {
        unsafe {
            self.brush.SetColor(&colour(of, alpha));
            self.context.FillRectangle(&r, &self.brush);
        }
    }

    /// Text on a dark plate, with its middle at the point.
    fn plate(
        &self,
        text: &str,
        format: &IDWriteTextFormat,
        (x, y): (f32, f32),
        of: (f32, f32, f32),
    ) -> Result<()> {
        unsafe {
            let text: Vec<u16> = text.encode_utf16().collect();
            let all = self.write.CreateTextLayout(&text, format, 4000.0, 400.0)?;
            let mut m = DWRITE_TEXT_METRICS::default();
            all.GetMetrics(&mut m)?;
            // On whole pixels, for the edge to be sharp.
            let (w, h) = (
                (m.width / 2.0 + 14.0).round(),
                (m.height / 2.0 + 7.0).round(),
            );
            let (x, y) = (x.round() + 0.5, y.round() + 0.5);
            // Whole on the screen.
            let x = x.clamp(w + 8.0, (self.size.0 - w - 8.0).max(w + 8.0));
            let y = y.clamp(h + 8.0, (self.size.1 - h - 8.0).max(h + 8.0));
            let plate = D2D1_ROUNDED_RECT {
                rect: rect(x - w, y - h, x + w, y + h),
                radiusX: 2.0,
                radiusY: 2.0,
            };
            self.brush.SetColor(&colour(PLATE, 0.94));
            self.context.FillRoundedRectangle(&plate, &self.brush);
            self.brush.SetColor(&colour(EDGE, 1.0));
            (self.context).DrawRoundedRectangle(&plate, &self.brush, 1.0, None);
            self.brush.SetColor(&colour(of, 1.0));
            let at = Vector2 {
                X: x - 2000.0,
                Y: y - 200.0,
            };
            self.context
                .DrawTextLayout(at, &all, &self.brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
        }
        Ok(())
    }

    fn draw(&self, s: &State) -> Result<()> {
        unsafe {
            let surface: IDXGISurface = self.chain.GetBuffer(0)?;
            let target = self.context.CreateBitmapFromDxgiSurface(&surface, None)?;
            self.context.SetTarget(&target);
            self.context.BeginDraw();
            self.context.Clear(Some(&colour(DARK, 0.6)));
        }
        let areas = s.node.areas();
        let cut = s.cut();
        let sides = cut.and_then(|(area, at, _)| {
            area.cut(s.vertical, at)
                .filter(|_| areas.len() < layout::MOST)
        });
        for a in &areas {
            // The cuts there are: half of each line is on either side.
            let r = rect(
                a.x as f32,
                a.y as f32,
                (a.x + a.w) as f32,
                (a.y + a.h) as f32,
            );
            if cut.is_some_and(|c| c.0 == *a) {
                self.fill(r, STEEL, 0.10);
            }
            unsafe {
                self.brush.SetColor(&colour(STEEL, 1.0));
                self.context.DrawRectangle(&r, &self.brush, 2.0, None);
            }
            if sides.is_none() || cut.is_some_and(|c| c.0 != *a) {
                self.size_of(a, STEEL)?;
            }
        }
        if let Some((a, at, share)) = cut {
            let at = at as f32;
            let of = if sides.is_some() { LIGHT } else { EDGE };
            // Wider where it sticks.
            let half = if share.is_some() { 2.0 } else { 1.0 };
            let (x, y) = (s.pointer.0 as f32, s.pointer.1 as f32);
            let line = if s.vertical {
                rect(at - half, a.y as f32, at + half, (a.y + a.h) as f32)
            } else {
                rect(a.x as f32, at - half, (a.x + a.w) as f32, at + half)
            };
            self.fill(line, of, 1.0);
            for side in sides.iter().flatten() {
                self.size_of(side, LIGHT)?;
            }
            // By the pointer, off the line.
            let near = if s.vertical {
                (at + 60.0, y)
            } else {
                (x, at - 46.0)
            };
            if let (Some((n, d)), true) = (share, sides.is_some()) {
                self.plate(&format!("{n}/{d}"), &self.big, near, LIGHT)?;
            } else if areas.len() >= layout::MOST {
                self.plate("No more than 8", &self.small, near, STEEL)?;
            } else if sides.is_none() {
                self.plate("Too small", &self.small, near, STEEL)?;
            }
        }
        let tear = if s.tear { "on" } else { "off" };
        let hint = format!(
            "Move left and right for a vertical cut, up and down for a horizontal one\n\
             Click: cut     Right click: remove the cut     Enter: apply     Esc: no split\n\
             T: less delay for games, may tear ({tear})"
        );
        self.plate(
            &hint,
            &self.small,
            (self.size.0 / 2.0, self.size.1 - 80.0),
            STEEL,
        )?;
        unsafe {
            self.context.EndDraw(None, None)?;
            self.context.SetTarget(None);
            self.chain.Present(1, DXGI_PRESENT(0)).ok()
        }
    }

    fn size_of(&self, a: &Area, of: (f32, f32, f32)) -> Result<()> {
        let middle = ((a.x + a.w / 2) as f32, (a.y + a.h / 2) as f32);
        self.plate(&format!("{} × {}", a.w, a.h), &self.big, middle, of)
    }
}

fn colour((r, g, b): (f32, f32, f32), a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}

fn rect(left: f32, top: f32, right: f32, bottom: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left,
        top,
        right,
        bottom,
    }
}

/// How the screen is split now, which the session has as its window's name.
fn present(session: Option<HWND>) -> Result<Layout> {
    let Some(session) = session else {
        let (w, h) = session::Panel::find()?.size;
        let areas = vec![Area { x: 0, y: 0, w, h }];
        return Ok(Layout { areas, tear: false });
    };
    let mut name = [0; 400];
    let n = unsafe { GetWindowTextW(session, &mut name) } as usize;
    let text = String::from_utf16_lossy(&name[..n]);
    let size = session::Panel::find()?.size;
    Layout::parse(&text, size).ok_or_else(|| Error::new(E_FAIL, "The split is not ready yet."))
}

/// Cuts till Enter or Escape. The layout wanted, one whole for none.
fn edit(whole: Area, node: Node, tear: bool) -> Result<Layout> {
    unsafe {
        let instance = GetModuleHandleW(None)?.into();
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: instance,
            lpszClassName: w!("PawSplitEditor"),
            ..Default::default()
        });
        let mut pointer = POINT::default();
        _ = GetCursorPos(&mut pointer);
        STATE.set(Some(State {
            node,
            tear,
            pointer: (pointer.x, pointer.y),
            vertical: true,
            gone: (0.0, 0.0),
            changed: true,
            done: None,
        }));
        let window = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP,
            w!("PawSplitEditor"),
            w!("Split Screen"),
            WS_POPUP,
            0,
            0,
            whole.w,
            whole.h,
            None,
            None,
            Some(instance),
            None,
        )?;
        let all = displays()?;
        let gdi = names(&all.0[0]).1;
        let canvas = Canvas::new(window, (whole.w, whole.h), &output(&gdi)?.0)?;
        // Not a full-screen program for the shell: no Do Not Disturb.
        _ = SetPropW(window, w!("NonRudeHWND"), Some(HANDLE(1 as _)));
        _ = ShowWindow(window, SW_SHOW);
        _ = SetForegroundWindow(window);
        _ = SetFocus(Some(window));
        let wanted = loop {
            let state = STATE.with_borrow_mut(|s| {
                let s = s.as_mut().unwrap();
                if std::mem::take(&mut s.changed) && s.done.is_none() {
                    canvas.draw(s)?;
                }
                Ok::<_, Error>(s.done.map(|apply| {
                    let areas = if apply { s.node.areas() } else { vec![whole] };
                    Layout {
                        areas,
                        tear: s.tear,
                    }
                }))
            })?;
            if let Some(wanted) = state {
                break wanted;
            }
            let mut msg = MSG::default();
            if !GetMessageW(&mut msg, None, 0, 0).as_bool() {
                break Layout {
                    areas: vec![whole],
                    tear,
                };
            }
            DispatchMessageW(&msg);
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
        };
        _ = DestroyWindow(window);
        STATE.set(None);
        Ok(wanted)
    }
}

/// Asks for administrator's rights and starts the session.
fn start(layout: &Layout) -> Result<()> {
    let exe = HSTRING::from(
        std::env::current_exe()
            .map_err(|e| Error::new(E_FAIL, e.to_string()))?
            .as_os_str(),
    );
    let args = HSTRING::from(format!("--session {}", layout.text()));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(exe.as_ptr()),
        lpParameters: PCWSTR(args.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    match unsafe { ShellExecuteExW(&mut info) } {
        // They said no, which is an answer.
        Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => Ok(()),
        other => other,
    }
}

pub fn run() -> Result<()> {
    if unsafe { FindWindowW(w!("PawSplitEditor"), None) }.is_ok() {
        return Ok(());
    }
    let session = unsafe { FindWindowW(session::CLASS, None) }.ok();
    let before = present(session)?;
    let end = |of: fn(&Area) -> i32| before.areas.iter().map(of).max().unwrap_or(0);
    let whole = Area {
        x: 0,
        y: 0,
        w: end(|a| a.x + a.w),
        h: end(|a| a.y + a.h),
    };
    let node = Node::from(whole, &before.areas).unwrap_or(Node::Whole(whole));
    let wanted = edit(whole, node, before.tear)?;
    let split = wanted.areas.len() > 1;
    println!("{}", wanted.text());
    let only = std::env::args().any(|a| a == "--only");
    if only || wanted == before {
        return Ok(());
    }
    let Some(session) = session else {
        return if split { start(&wanted) } else { Ok(()) };
    };
    let text = if split {
        wanted.text()
    } else {
        session::END.into()
    };
    let data = COPYDATASTRUCT {
        dwData: 0,
        cbData: text.len() as u32,
        lpData: text.as_ptr() as _,
    };
    let data = LPARAM(&data as *const _ as isize);
    unsafe {
        SendMessageTimeoutW(
            session,
            WM_COPYDATA,
            WPARAM(0),
            data,
            SMTO_ABORTIFHUNG,
            3000,
            None,
        )
    };
    Ok(())
}
