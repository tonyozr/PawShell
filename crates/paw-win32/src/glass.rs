//! Live glass under the dock.
//!
//! A click-through window right below the dock's, over the same place. In
//! it Windows.UI.Composition draws a rounded pane that blurs what is under
//! the window, so it needs neither Explorer nor the accent policy's
//! acrylic. Along the edge the pane gathers light: a soft band, brighter
//! and more blurred, that takes its colour from what is beneath. The pane
//! moves inside the window, as the dock's pill does in its own; the rim,
//! the tint and everything else stay the dock's.
//!
//! DWM refreshes what a backdrop brush sees about 40 times a second,
//! whatever the display does.
//!
//! Why the edge does not really bend what is under it: backdrop brushes
//! cannot be moved ("Backdrop brushes cannot be transformed") nor copied
//! through a visual surface (it comes out empty). DWM's visual of all
//! windows (dwmapi ordinals 163 and 164) refuses every update on Windows 11
//! 26300. Its thumbnail visuals (ordinal 147), put together from the windows
//! beneath, made dwm.exe take 104 GB with four panes open: do not retry
//! that without a guard on its memory.
#![allow(non_snake_case)] // COM names

use std::cell::Cell;

use windows::Foundation::{IPropertyValue, PropertyValue};
use windows::Graphics::Effects::{
    IGraphicsEffect, IGraphicsEffect_Impl, IGraphicsEffectSource, IGraphicsEffectSource_Impl,
};
use windows::System::{DispatcherQueue, DispatcherQueueController};
use windows::UI::Color;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::{
    CompositionBorderMode, CompositionBrush, CompositionEffectSourceParameter,
    CompositionRoundedRectangleGeometry, CompositionVisualSurface, Compositor, ContainerVisual,
    RectangleClip, ShapeVisual, SpriteVisual,
};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::{
    CLSID_D2D1Composite, CLSID_D2D1Exposure, CLSID_D2D1GaussianBlur, CLSID_D2D1Saturation,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::Win32::System::WinRT::Graphics::Direct2D::{
    GRAPHICS_EFFECT_PROPERTY_MAPPING, IGraphicsEffectD2D1Interop, IGraphicsEffectD2D1Interop_Impl,
};
use windows::Win32::System::WinRT::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;
use windows_numerics::{Vector2, Vector3};

/// How much it blurs (deviation, logical px): lightly.
const BLUR: f32 = 5.;
const VIVID: f32 = 1.35;
/// The edge's light: its blur, colour, brightness (stops) and strength.
const EDGE_BLUR: f32 = 14.;
const EDGE_VIVID: f32 = 1.6;
const EDGE_EXPOSURE: f32 = 0.25;
const EDGE_LIGHT: f32 = 0.6;
/// The edge's width, as a share of the corners' radius.
const EDGE_WIDTH: f32 = 0.8;
/// The edge fades inwards in this many steps.
const EDGE_STEPS: usize = 24;

/// Where the glass is in its window, physical px.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Pane {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub radius: f32,
    pub opacity: f32,
}

pub struct Glass {
    window: HWND,
    root: ContainerVisual,
    clip: RectangleClip,
    layers: Vec<SpriteVisual>,
    edge: ShapeVisual,
    edge_surface: CompositionVisualSurface,
    outlines: Vec<CompositionRoundedRectangleGeometry>,
    pane: Cell<Option<Pane>>,
    _target: DesktopWindowTarget,
    /// The compositor sends its changes from this thread's queue.
    _queue: Option<DispatcherQueueController>,
}

#[derive(Clone, Copy)]
enum Property {
    Float(f32),
    Enum(u32),
}

/// A Direct2D effect described for the compositor (what Win2D would do).
#[implement(IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectD2D1Interop)]
struct Effect {
    id: GUID,
    properties: Vec<Property>,
    sources: Vec<IGraphicsEffectSource>,
}

impl Effect {
    fn node(
        id: GUID,
        properties: Vec<Property>,
        sources: Vec<IGraphicsEffectSource>,
    ) -> Result<IGraphicsEffectSource> {
        let effect: IGraphicsEffect = Self {
            id,
            properties,
            sources,
        }
        .into();
        effect.cast()
    }
}

fn parameter(name: &str) -> Result<IGraphicsEffectSource> {
    CompositionEffectSourceParameter::Create(&HSTRING::from(name))?.cast()
}

impl IGraphicsEffectSource_Impl for Effect_Impl {}

impl IGraphicsEffect_Impl for Effect_Impl {
    fn Name(&self) -> Result<HSTRING> {
        Ok(HSTRING::new())
    }
    fn SetName(&self, _: &HSTRING) -> Result<()> {
        Ok(())
    }
}

impl IGraphicsEffectD2D1Interop_Impl for Effect_Impl {
    fn GetEffectId(&self) -> Result<GUID> {
        Ok(self.id)
    }
    fn GetNamedPropertyMapping(
        &self,
        _: &PCWSTR,
        _: *mut u32,
        _: *mut GRAPHICS_EFFECT_PROPERTY_MAPPING,
    ) -> Result<()> {
        Err(E_INVALIDARG.into())
    }
    fn GetPropertyCount(&self) -> Result<u32> {
        Ok(self.properties.len() as u32)
    }
    fn GetProperty(&self, index: u32) -> Result<IPropertyValue> {
        match self.properties.get(index as usize) {
            Some(Property::Float(v)) => PropertyValue::CreateSingle(*v)?.cast(),
            Some(Property::Enum(v)) => PropertyValue::CreateUInt32(*v)?.cast(),
            None => Err(E_INVALIDARG.into()),
        }
    }
    fn GetSource(&self, index: u32) -> Result<IGraphicsEffectSource> {
        self.sources
            .get(index as usize)
            .cloned()
            .ok_or_else(|| E_INVALIDARG.into())
    }
    fn GetSourceCount(&self) -> Result<u32> {
        Ok(self.sources.len() as u32)
    }
}

fn white(alpha: f32) -> Color {
    Color {
        A: (alpha.clamp(0., 1.) * 255.) as u8,
        R: 255,
        G: 255,
        B: 255,
    }
}

impl Glass {
    /// Makes the glass for the dock's window; nothing shows until
    /// [`Self::set_pane`]. `scale`: physical px per logical one.
    pub fn new(dock: isize, scale: f32) -> Result<Self> {
        let queue = match DispatcherQueue::GetForCurrentThread() {
            Ok(_) => None,
            Err(_) => Some(unsafe {
                CreateDispatcherQueueController(DispatcherQueueOptions {
                    dwSize: size_of::<DispatcherQueueOptions>() as u32,
                    threadType: DQTYPE_THREAD_CURRENT,
                    apartmentType: DQTAT_COM_NONE,
                })?
            }),
        };
        let compositor = Compositor::new()?;
        let window = create_window(dock)?;
        Self::build(window, &compositor, queue, scale).inspect_err(|_| unsafe {
            let _ = DestroyWindow(window);
        })
    }

    fn build(
        window: HWND,
        compositor: &Compositor,
        queue: Option<DispatcherQueueController>,
        scale: f32,
    ) -> Result<Self> {
        let interop: ICompositorDesktopInterop = compositor.cast()?;
        let target = unsafe { interop.CreateDesktopWindowTarget(window, false)? };
        // The window's root stays put; the pane moves in it.
        let base = compositor.CreateContainerVisual()?;
        target.SetRoot(&base)?;
        let root = compositor.CreateContainerVisual()?;
        let clip = compositor.CreateRectangleClip()?;
        root.SetClip(&clip)?;
        root.SetBorderMode(CompositionBorderMode::Soft)?;
        base.Children()?.InsertAtTop(&root)?;

        // The mask of the edge: full at the very edge, fading inwards.
        let edge = compositor.CreateShapeVisual()?;
        let mut outlines = Vec::new();
        for i in 0..EDGE_STEPS {
            let outline = compositor.CreateRoundedRectangleGeometry()?;
            let stroke = compositor.CreateSpriteShapeWithGeometry(&outline)?;
            let fade = (1. - i as f32 / EDGE_STEPS as f32).powi(2);
            stroke.SetStrokeBrush(&compositor.CreateColorBrushWithColor(white(fade))?)?;
            edge.Shapes()?.Append(&stroke)?;
            outlines.push(outline);
        }
        let edge_surface = compositor.CreateVisualSurface()?;
        edge_surface.SetSourceVisual(&edge)?;
        let edge_mask = compositor
            .CreateSurfaceBrushWithSurface(&edge_surface)?
            .cast()?;

        // Light falling from above: brighter at the top, a hint at the bottom.
        let sheen = compositor.CreateLinearGradientBrush()?;
        sheen.SetEndPoint(Vector2 { X: 0., Y: 1. })?;
        for (at, alpha) in [(0., 0.16), (0.45, 0.02), (0.8, 0.), (1., 0.07)] {
            sheen
                .ColorStops()?
                .Append(&compositor.CreateColorGradientStopWithOffsetAndColor(at, white(alpha))?)?;
        }

        let brushes: [(CompositionBrush, f32); 3] = [
            (frosted(compositor, BLUR * scale, VIVID, None)?, 1.),
            (
                frosted(compositor, EDGE_BLUR * scale, EDGE_VIVID, Some(&edge_mask))?,
                EDGE_LIGHT,
            ),
            (sheen.cast()?, 1.),
        ];
        let layers = brushes
            .iter()
            .map(|(brush, opacity)| {
                let layer = compositor.CreateSpriteVisual()?;
                layer.SetBrush(brush)?;
                layer.SetOpacity(*opacity)?;
                root.Children()?.InsertAtTop(&layer)?;
                Ok(layer)
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            window,
            root,
            clip,
            layers,
            edge,
            edge_surface,
            outlines,
            pane: Cell::new(None),
            _target: target,
            _queue: queue,
        })
    }

    /// Puts the window over the same place as the dock's (physical px),
    /// right below it.
    pub fn set_frame(&self, x: i32, y: i32, width: i32, height: i32) {
        unsafe {
            let _ = SetWindowPos(self.window, None, x, y, width, height, SWP_NOACTIVATE);
        }
    }

    /// Back right below the dock, should something have come between.
    pub fn restack(&self) {
        unsafe {
            let dock = HWND(GetWindowLongPtrW(self.window, GWLP_USERDATA) as *mut _);
            if GetWindow(dock, GW_HWNDNEXT).ok() != Some(self.window) {
                let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
                let _ = SetWindowPos(self.window, None, 0, 0, 0, 0, flags);
            }
        }
    }

    /// Moves the glass, or takes the window away (`None`): full-screen apps
    /// draw faster with nothing over them.
    pub fn set_pane(&self, pane: Option<Pane>) -> Result<()> {
        let old = self.pane.get();
        if old == pane {
            return Ok(());
        }
        if let Some(pane) = pane {
            self.lay_out(old, pane)?;
        }
        self.pane.set(pane);
        if old.is_some() != pane.is_some() {
            let show = if pane.is_some() {
                SW_SHOWNOACTIVATE
            } else {
                SW_HIDE
            };
            unsafe {
                let _ = ShowWindow(self.window, show);
            }
            self.restack();
        }
        Ok(())
    }

    fn lay_out(&self, old: Option<Pane>, pane: Pane) -> Result<()> {
        self.root.SetOffset(Vector3 {
            X: pane.x,
            Y: pane.y,
            Z: 0.,
        })?;
        self.root.SetOpacity(pane.opacity)?;
        let (w, h, radius) = (pane.width, pane.height, pane.radius);
        if old.is_some_and(|o| (o.width, o.height, o.radius) == (w, h, radius)) {
            return Ok(());
        }
        let size = Vector2 { X: w, Y: h };
        self.root.SetSize(size)?;
        self.clip.SetRight(w)?;
        self.clip.SetBottom(h)?;
        let corner = Vector2 {
            X: radius,
            Y: radius,
        };
        self.clip.SetTopLeftRadius(corner)?;
        self.clip.SetTopRightRadius(corner)?;
        self.clip.SetBottomLeftRadius(corner)?;
        self.clip.SetBottomRightRadius(corner)?;
        for layer in &self.layers {
            layer.SetSize(size)?;
        }
        self.edge.SetSize(size)?;
        self.edge_surface.SetSourceSize(size)?;
        let step = radius * EDGE_WIDTH / EDGE_STEPS as f32;
        let shapes = self.edge.Shapes()?;
        for (i, outline) in self.outlines.iter().enumerate() {
            let depth = (i as f32 + 0.5) * step;
            outline.SetOffset(Vector2 { X: depth, Y: depth })?;
            outline.SetSize(Vector2 {
                X: (w - 2. * depth).max(0.),
                Y: (h - 2. * depth).max(0.),
            })?;
            let r = radius - depth;
            outline.SetCornerRadius(Vector2 { X: r, Y: r })?;
            if old.is_none_or(|o| o.radius != radius) {
                shapes
                    .GetAt(i as u32)?
                    .cast::<windows::UI::Composition::CompositionSpriteShape>()?
                    .SetStrokeThickness(step)?;
            }
        }
        Ok(())
    }
}

impl Drop for Glass {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.window);
        }
    }
}

/// What is under the glass, blurred and more vivid; with a mask, only
/// there, and lit.
fn frosted(
    compositor: &Compositor,
    blur: f32,
    vivid: f32,
    mask: Option<&CompositionBrush>,
) -> Result<CompositionBrush> {
    const DESTINATION_IN: u32 = 3;
    let mut node = Effect::node(
        CLSID_D2D1Saturation,
        vec![Property::Float(vivid)],
        vec![parameter("under")?],
    )?;
    node = Effect::node(
        CLSID_D2D1GaussianBlur,
        // Deviation; optimization: balanced; border: hard.
        vec![Property::Float(blur), Property::Enum(1), Property::Enum(1)],
        vec![node],
    )?;
    if mask.is_some() {
        // Only up: light, never a dark ring.
        node = Effect::node(
            CLSID_D2D1Exposure,
            vec![Property::Float(EDGE_EXPOSURE)],
            vec![node],
        )?;
        node = Effect::node(
            CLSID_D2D1Composite,
            vec![Property::Enum(DESTINATION_IN)],
            vec![node, parameter("mask")?],
        )?;
    }
    let brush = compositor
        .CreateEffectFactory(&node.cast::<IGraphicsEffect>()?)?
        .CreateBrush()?;
    brush.SetSourceParameter(h!("under"), &compositor.CreateBackdropBrush()?)?;
    if let Some(mask) = mask {
        brush.SetSourceParameter(h!("mask"), mask)?;
    }
    brush.cast()
}

/// The glass of a dock, if it has one.
pub(crate) fn under(dock: HWND) -> Option<HWND> {
    let mut last = None;
    loop {
        let class = w!("PawShellGlass");
        let glass = unsafe { FindWindowExW(None, last, class, None) }.ok()?;
        // Another shell's glass can be there too: its dock is not ours.
        if unsafe { GetWindowLongPtrW(glass, GWLP_USERDATA) } == dock.0 as isize {
            return Some(glass);
        }
        last = Some(glass);
    }
}

fn create_window(dock: isize) -> Result<HWND> {
    unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = w!("PawShellGlass");
        // Fails when it is there already: fine.
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            lpszClassName: class,
            ..Default::default()
        });
        // Layered and transparent: clicks go through, to other programs too.
        let window = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP
                | WS_EX_TOPMOST
                | WS_EX_TOOLWINDOW
                | WS_EX_NOACTIVATE
                | WS_EX_LAYERED
                | WS_EX_TRANSPARENT,
            class,
            w!("PawShell dock glass"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(instance),
            None,
        )?;
        SetWindowLongPtrW(window, GWLP_USERDATA, dock);
        crate::shell_role::leave_out_of_desktops(window);
        Ok(window)
    }
}

unsafe extern "system" fn window_proc(
    window: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            // Always right below the dock.
            WM_WINDOWPOSCHANGING => {
                let dock = HWND(GetWindowLongPtrW(window, GWLP_USERDATA) as *mut _);
                if IsWindow(Some(dock)).as_bool() {
                    let pos = &mut *(lparam.0 as *mut WINDOWPOS);
                    pos.hwndInsertAfter = dock;
                    pos.flags &= !SWP_NOZORDER;
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(window, msg, wparam, lparam),
        }
    }
}
