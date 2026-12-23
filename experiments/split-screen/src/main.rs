//! Splits one screen into several real monitors.
//!
//! Without arguments: the editor, in which the screen is cut. Nothing
//! changes until Enter, then it starts itself again as administrator with
//! `--session`, and that one holds the split: the driver's virtual monitors
//! are there only while it runs, and a window that covers the panel shows
//! what is on them. Ctrl+Alt+Shift+F12 ends it at any time.
//! With `--only` the editor only tells what was cut.
//! `--clean` takes away what a session that was cut short has left.
#![cfg_attr(not(test), windows_subsystem = "windows")]

mod colour;
mod editor;
mod layout;
mod moving;
mod session;

use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use windows::{
    Win32::{
        Devices::{Display::*, Enumeration::Pnp::*},
        Foundation::*,
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
            Direct3D11::*,
            Dxgi::{Common::*, *},
        },
        System::{LibraryLoader::GetModuleHandleW, Threading::*},
        UI::{HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    core::*,
};

type Paths = (Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>);

fn text(s: &[u16]) -> String {
    String::from_utf16_lossy(s.split(|&c| c == 0).next().unwrap_or_default())
}

/// The active displays, as Windows has them now.
fn displays() -> Result<Paths> {
    unsafe {
        let (mut n, mut m) = (0, 0);
        GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut n, &mut m).ok()?;
        let mut paths = vec![Default::default(); n as usize];
        let mut modes = vec![Default::default(); m as usize];
        QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut n,
            paths.as_mut_ptr(),
            &mut m,
            modes.as_mut_ptr(),
            None,
        )
        .ok()?;
        paths.truncate(n as usize);
        modes.truncate(m as usize);
        Ok((paths, modes))
    }
}

/// The monitor's own name and the one it has in GDI (`\\.\DISPLAY1`).
fn names(path: &DISPLAYCONFIG_PATH_INFO) -> (String, String) {
    let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
    target.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
    target.header.size = size_of_val(&target) as u32;
    target.header.adapterId = path.targetInfo.adapterId;
    target.header.id = path.targetInfo.id;
    let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
    source.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
    source.header.size = size_of_val(&source) as u32;
    source.header.adapterId = path.sourceInfo.adapterId;
    source.header.id = path.sourceInfo.id;
    unsafe {
        DisplayConfigGetDeviceInfo(&mut target.header);
        DisplayConfigGetDeviceInfo(&mut source.header);
    }
    (
        text(&target.monitorFriendlyDeviceName),
        text(&source.viewGdiDeviceName),
    )
}

fn source(paths: &Paths, path: usize) -> &DISPLAYCONFIG_SOURCE_MODE {
    unsafe {
        let mode = paths.0[path].sourceInfo.Anonymous.modeInfoIdx as usize;
        &paths.1[mode].Anonymous.sourceMode
    }
}

/// Set when Windows says that the monitors are others, or elsewhere.
static CHANGED: AtomicBool = AtomicBool::new(false);

/// How the virtual monitors are called, with a number after.
const OWN: &str = "PawSplit ";

fn own(name: &str) -> bool {
    name.starts_with(OWN)
}

/// Why showing ended.
#[derive(PartialEq, Debug)]
enum Why {
    End,
    /// The monitors are to be looked at anew.
    Look,
    /// The editor wants something.
    Asked,
    /// Something is shown that no program can copy.
    Secure,
}

/// A piece of an output, and where it goes in the window.
struct Part {
    output: IDXGIOutput5,
    copy: Option<IDXGIOutputDuplication>,
    from: D3D11_BOX,
    to: (u32, u32),
    frames: u32,
}

struct Screen {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    chain: IDXGISwapChain1,
    tear: bool,
    format: DXGI_FORMAT,
    /// What is seen, kept as the chain's buffers change.
    picture: ID3D11Texture2D,
    parts: Vec<Part>,
}

fn output(name: &str) -> Result<(IDXGIAdapter1, IDXGIOutput1, RECT)> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let mut a = 0;
        while let Ok(adapter) = factory.EnumAdapters1(a) {
            a += 1;
            let mut o = 0;
            while let Ok(output) = adapter.EnumOutputs(o) {
                o += 1;
                let desc = output.GetDesc()?;
                if text(&desc.DeviceName) == name {
                    return Ok((adapter, output.cast()?, desc.DesktopCoordinates));
                }
            }
        }
    }
    Err(Error::new(E_FAIL, format!("no output {name}")))
}

/// What a window shows; in scRGB for HDR, where 1.0 is 80 nits everywhere.
fn chain(
    adapter: &IDXGIAdapter1,
    device: &ID3D11Device,
    window: HWND,
    size: (u32, u32),
    hdr: bool,
    tear: bool,
) -> Result<IDXGISwapChain1> {
    unsafe {
        let factory: IDXGIFactory2 = adapter.GetParent()?;
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: size.0,
            Height: size.1,
            Format: if hdr {
                DXGI_FORMAT_R16G16B16A16_FLOAT
            } else {
                DXGI_FORMAT_B8G8R8A8_UNORM
            },
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 3,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            Flags: if tear {
                DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0 as u32
            } else {
                0
            },
            ..Default::default()
        };
        let chain = factory.CreateSwapChainForHwnd(device, window, &desc, None, None)?;
        if hdr {
            let chain: IDXGISwapChain3 = chain.cast()?;
            chain.SetColorSpace1(DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709)?;
        }
        Ok(chain)
    }
}

impl Screen {
    /// `parts`: the outputs' names, what of them, and where to.
    fn new(
        window: HWND,
        size: (u32, u32),
        parts: &[(String, D3D11_BOX, (u32, u32))],
        tear: bool,
    ) -> Result<Self> {
        unsafe {
            let (adapter, ..) = output(&parts[0].0)?;
            println!("drawn by {}", text(&adapter.GetDesc1()?.Description));
            let (device, context) = moving::device(&adapter)?;
            // In HDR if all of it is.
            let mut hdr = true;
            for part in parts {
                hdr &= colour::is_hdr(&output(&part.0)?.1);
            }
            println!("HDR: {hdr}");
            let chain = chain(&adapter, &device, window, size, hdr, tear)?;
            let format = chain.GetDesc1()?.Format;
            let desc = D3D11_TEXTURE2D_DESC {
                Width: size.0,
                Height: size.1,
                MipLevels: 1,
                ArraySize: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                ..Default::default()
            };
            let mut picture = None;
            device.CreateTexture2D(&desc, None, Some(&mut picture))?;
            let parts = parts.iter().map(|(name, from, to)| {
                Ok(Part {
                    output: output(name)?.1.cast()?,
                    copy: None,
                    from: *from,
                    to: *to,
                    frames: 0,
                })
            });
            Ok(Screen {
                parts: parts.collect::<Result<_>>()?,
                device,
                context,
                chain,
                tear,
                format,
                picture: picture.unwrap(),
            })
        }
    }

    /// Shows what is new; false if nothing is. Waits for no part: a still one
    /// would hold up the other, as the shortest wait is some 10 ms.
    fn draw(&mut self) -> Result<bool> {
        let mut new = false;
        for part in &mut self.parts {
            unsafe {
                if part.copy.is_none() {
                    part.copy = Some(part.output.DuplicateOutput1(
                        &self.device,
                        0,
                        &[self.format],
                    )?);
                }
                let copy = part.copy.as_ref().unwrap();
                let (mut info, mut frame) = (Default::default(), None);
                match copy.AcquireNextFrame(0, &mut info, &mut frame) {
                    Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => continue,
                    Err(e) => {
                        // Another mode, or the secure desktop.
                        part.copy = None;
                        return Err(e);
                    }
                    Ok(()) => {}
                }
                if info.LastPresentTime != 0 {
                    let frame: ID3D11Texture2D = frame.unwrap().cast()?;
                    let (x, y) = part.to;
                    let from = Some(&part.from as *const _);
                    (self.context).CopySubresourceRegion(
                        &self.picture,
                        0,
                        x,
                        y,
                        0,
                        &frame,
                        0,
                        from,
                    );
                    part.frames += 1;
                    new = true;
                }
                copy.ReleaseFrame()?;
            }
        }
        if new {
            unsafe {
                let buffer: ID3D11Texture2D = self.chain.GetBuffer(0)?;
                self.context.CopyResource(&buffer, &self.picture);
                // Without a queue: of the frames that are there at the panel's
                // next refresh, the latest is shown. Or torn, at once.
                let flags = if self.tear {
                    DXGI_PRESENT_ALLOW_TEARING
                } else {
                    DXGI_PRESENT(0)
                };
                self.chain.Present(0, flags).ok()?;
            }
        }
        Ok(new)
    }
}

unsafe extern "system" fn proc(w: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match m {
        WM_DISPLAYCHANGE => {
            CHANGED.store(true, Ordering::Relaxed);
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        _ => unsafe { DefWindowProcW(w, m, wp, lp) },
    }
}

fn window(r: RECT) -> Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?.into();
        let class = WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: instance,
            lpszClassName: w!("PawSplit"),
            ..Default::default()
        };
        RegisterClassW(&class);
        let window = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            w!("PawSplit"),
            w!("PawSplit"),
            WS_POPUP,
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            None,
            None,
            Some(instance),
            None,
        )?;
        // Not a full-screen program for the shell: no Do Not Disturb.
        _ = SetPropW(window, w!("NonRudeHWND"), Some(HANDLE(1 as _)));
        _ = ShowWindow(window, SW_SHOWNOACTIVATE);
        Ok(window)
    }
}

/// A wait of half a millisecond, which `sleep` may make longer.
struct Pause(HANDLE);
impl Pause {
    fn new() -> Result<Self> {
        let flags = CREATE_WAITABLE_TIMER_HIGH_RESOLUTION;
        let timer = unsafe { CreateWaitableTimerExW(None, None, flags, TIMER_ALL_ACCESS.0)? };
        Ok(Pause(timer))
    }
    fn wait(&self) {
        unsafe {
            if SetWaitableTimer(self.0, &-5000, 0, None, None, false).is_ok() {
                WaitForSingleObject(self.0, 100);
            }
        }
    }
}

fn hotkey() -> Result<()> {
    let keys = MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_NOREPEAT;
    unsafe { RegisterHotKey(None, 1, keys, VK_F12.0 as u32) }
}

/// Shows until something else is to be done.
fn run(screen: &mut Screen, end: Option<Instant>, follow: bool) -> Result<Why> {
    let pause = Pause::new()?;
    let (mut lost, mut told, mut shown) = (None::<Instant>, Instant::now(), 0);
    loop {
        let mut msg = MSG::default();
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            if msg.message == WM_HOTKEY || msg.message == WM_QUIT {
                return Ok(Why::End);
            }
            unsafe { DispatchMessageW(&msg) };
        }
        if end.is_some_and(|end| Instant::now() > end) {
            return Ok(Why::End);
        }
        if CHANGED.swap(false, Ordering::Relaxed) {
            return Ok(Why::Look);
        }
        if session::asked() {
            return Ok(Why::Asked);
        }
        match screen.draw() {
            Ok(new) => {
                shown += u32::from(new);
                lost = None;
                if !new {
                    pause.wait();
                }
            }
            Err(e) => {
                let since = *lost.get_or_insert_with(Instant::now);
                if since.elapsed() > Duration::from_secs(3) {
                    return Err(e);
                }
                std::thread::sleep(Duration::from_millis(50));
                if session::secure() {
                    return Ok(Why::Secure);
                }
            }
        }
        if told.elapsed() > Duration::from_secs(2) {
            let s = told.elapsed().as_secs_f32();
            let each = screen
                .parts
                .iter_mut()
                .map(|p| std::mem::take(&mut p.frames));
            let each: Vec<_> = each.map(|n| (n as f32 / s).round()).collect();
            println!("frames a second: {each:?}, shown {:.0}", shown as f32 / s);
            (told, shown) = (Instant::now(), 0);
            if follow && colour::follow(&displays()?) {
                return Ok(Why::Look);
            }
        }
    }
}

fn piece(left: u32, top: u32, w: u32, h: u32) -> D3D11_BOX {
    D3D11_BOX {
        left,
        top,
        front: 0,
        right: left + w,
        bottom: top + h,
        back: 1,
    }
}

fn test(seconds: Option<u64>) -> Result<()> {
    let all = displays()?;
    let (_, name) = names(&all.0[0]);
    let window = window(RECT {
        left: 3700,
        top: 100,
        right: 4980,
        bottom: 820,
    })?;
    // Where `--colours panel` draws.
    let parts = [(name.clone(), piece(800, 200, 1280, 720), (0, 0))];
    let mut screen = Screen::new(window, (1280, 720), &parts, false)?;
    hotkey()?;
    let end = seconds.map(|s| Instant::now() + Duration::from_secs(s));
    run(&mut screen, end, false).map(|_| ())
}

fn main() -> Result<()> {
    unsafe { _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let args: Vec<String> = std::env::args().collect();
    let seconds = args.iter().position(|a| a == "--seconds");
    let seconds = seconds.and_then(|i| args.get(i + 1)?.parse().ok());
    let has = |a: &str| args.iter().any(|b| b == a);
    let after = |a: &str| {
        args.iter()
            .position(|b| b == a)
            .and_then(|i| args.get(i + 1))
    };
    let done = if let Some(text) = after("--session") {
        session::run(text, seconds)
    } else if has("--clean") {
        session::clean();
        Ok(())
    } else if let Some(which) = after("--moving") {
        let seconds = seconds.unwrap_or(8);
        moving::run(which, seconds, has("--exclusive"), has("--quiet"))
    } else if let Some(which) = after("--colours") {
        colour::patches(which)
    } else if let Some(which) = after("--shared") {
        moving::shared(which)
    } else if has("--test") {
        test(seconds.or(Some(4)))
    } else {
        editor::run()
    };
    if let Err(e) = &done {
        println!("{e}");
        // The ones that a person starts.
        if args.len() == 1 || has("--session") {
            let text = HSTRING::from(e.message());
            unsafe {
                MessageBoxW(
                    None,
                    &text,
                    w!("Split Screen"),
                    MB_ICONWARNING | MB_SETFOREGROUND,
                )
            };
        }
    }
    done
}
