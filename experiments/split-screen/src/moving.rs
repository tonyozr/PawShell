//! `pawsplit --moving 1|2|panel [--exclusive] [--quiet]`: a program that
//! draws without a pause over a whole monitor, as a game does. Every frame
//! carries its number, which is looked for on that monitor and on the panel:
//! how many got there and when.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use windows::{
    Graphics::{
        Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem},
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
    },
    Win32::{
        System::{
            Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
            WinRT::{
                Direct3D11::CreateDirect3D11DeviceFromDXGIDevice,
                Graphics::Capture::IGraphicsCaptureItemInterop, RO_INIT_MULTITHREADED,
                RoInitialize,
            },
        },
        UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW},
    },
};

use super::*;

/// The number is a row of black and white squares, as HDR changes colours.
const BITS: usize = 12;
const NUMBERS: usize = 1 << BITS;
const CELL: u32 = 8;

fn now() -> i64 {
    let mut t = 0;
    unsafe { _ = QueryPerformanceCounter(&mut t) };
    t
}

/// When each number was last seen there.
type Seen = Arc<Mutex<Vec<i64>>>;

pub fn device(adapter: &IDXGIAdapter1) -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    let (mut device, mut context) = (None, None);
    unsafe {
        D3D11CreateDevice(
            adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )?;
    }
    Ok((device.unwrap(), context.unwrap()))
}

/// Reads the numbers off an output, the row being at `at` of it.
fn watch(name: &str, at: (u32, u32), seen: Seen, end: Arc<AtomicBool>) -> Result<()> {
    let (adapter, output, _) = output(name)?;
    unsafe {
        let (device, context) = device(&adapter)?;
        let width = CELL * BITS as u32;
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: 1,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            ..Default::default()
        };
        let mut row = None;
        device.CreateTexture2D(&desc, None, Some(&mut row))?;
        let row = row.unwrap();
        let mut copy = None;
        while !end.load(Ordering::Relaxed) {
            if copy.is_none() {
                copy = output.DuplicateOutput(&device).ok();
            }
            let Some(from) = &copy else {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            };
            let (mut info, mut frame) = (Default::default(), None);
            match from.AcquireNextFrame(50, &mut info, &mut frame) {
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => continue,
                Err(_) => {
                    copy = None;
                    continue;
                }
                Ok(()) => {}
            }
            if info.LastPresentTime != 0 {
                let frame: ID3D11Texture2D = frame.unwrap().cast()?;
                let area = piece(at.0, at.1 + CELL / 2, width, 1);
                context.CopySubresourceRegion(&row, 0, 0, 0, 0, &frame, 0, Some(&area));
                let mut map = Default::default();
                context.Map(&row, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
                let bytes = std::slice::from_raw_parts(map.pData as *const u8, width as usize * 4);
                let bit = |b: usize| {
                    let green = bytes[(b * CELL as usize + CELL as usize / 2) * 4 + 1];
                    usize::from(green > 100) << b
                };
                let number: usize = (0..BITS).map(bit).sum();
                context.Unmap(&row, 0);
                let mut seen = seen.lock().unwrap();
                if seen[number] == 0 {
                    seen[number] = info.LastPresentTime;
                }
            }
            from.ReleaseFrame()?;
        }
    }
    Ok(())
}

/// What a program that shares the screen gets: the size and frames a second.
fn share(name: &str) -> Result<String> {
    unsafe {
        _ = RoInitialize(RO_INIT_MULTITHREADED);
        let (adapter, output, _) = output(name)?;
        let (device, _context) = device(&adapter)?;
        let dxgi: IDXGIDevice = device.cast()?;
        let device: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?.cast()?;
        let make = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let item: GraphicsCaptureItem = make.CreateForMonitor(output.GetDesc()?.Monitor)?;
        let size = item.Size()?;
        let format = DirectXPixelFormat::B8G8R8A8UIntNormalized;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&device, format, 2, size)?;
        let session = pool.CreateCaptureSession(&item)?;
        session.StartCapture()?;
        let (start, mut frames) = (Instant::now(), 0);
        while start.elapsed() < Duration::from_secs(2) {
            if let Ok(frame) = pool.TryGetNextFrame() {
                frames += 1;
                frame.Close()?;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        session.Close()?;
        pool.Close()?;
        let name = item.DisplayName()?;
        Ok(format!(
            "{name:?} {}x{}, {} frames a second",
            size.Width,
            size.Height,
            frames / 2
        ))
    }
}

pub fn spread(mut all: Vec<f64>) -> String {
    if all.is_empty() {
        return "nothing".into();
    }
    all.sort_by(f64::total_cmp);
    let at = |q: f64| all[((all.len() - 1) as f64 * q) as usize];
    format!(
        "median {:.1}, 99% {:.1}, most {:.1} ms",
        at(0.5),
        at(0.99),
        at(1.0)
    )
}

pub fn run(which: &str, seconds: u64, exclusive: bool, quiet: bool) -> Result<()> {
    let all = displays()?;
    let all: Vec<_> = all.0.iter().map(names).collect();
    let gone = || Error::new(E_FAIL, "no such monitor");
    let panel = all.iter().find(|n| !own(&n.0)).ok_or_else(gone)?.1.clone();
    let name = match which {
        "panel" => panel.clone(),
        _ => {
            let wanted = format!("PawSplit {which}");
            let found = all.iter().find(|n| n.0 == wanted).ok_or_else(gone)?;
            found.1.clone()
        }
    };
    let (adapter, output, place) = output(&name)?;
    let size = (
        (place.right - place.left) as u32,
        (place.bottom - place.top) as u32,
    );
    let window = window(place)?;
    let end = Arc::new(AtomicBool::new(false));
    let new = || Arc::new(Mutex::new(vec![0; NUMBERS]));
    let (there, shown) = (new(), new());
    let mut threads = Vec::new();
    if !quiet {
        let mut places = vec![(name.clone(), (0, 0), there.clone())];
        if name != panel {
            // An area is on the panel where it is on the desktop.
            let at = (place.left as u32, place.top as u32);
            places.push((panel, at, shown.clone()));
        }
        for (name, at, seen) in places {
            let end = end.clone();
            threads.push(std::thread::spawn(move || watch(&name, at, seen, end)));
        }
    }
    let mut sent: Vec<i64> = Vec::new();
    unsafe {
        let (device, context) = device(&adapter)?;
        let context: ID3D11DeviceContext1 = context.cast()?;
        device.cast::<IDXGIDevice1>()?.SetMaximumFrameLatency(1)?;
        let factory: IDXGIFactory2 = adapter.GetParent()?;
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: size.0,
            Height: size.1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            ..Default::default()
        };
        let chain = factory.CreateSwapChainForHwnd(&device, window, &desc, None, None)?;
        if exclusive {
            let result = chain.SetFullscreenState(true, &output.cast::<IDXGIOutput>()?);
            println!("full screen: {result:?}");
            chain.ResizeBuffers(0, 0, 0, DXGI_FORMAT_UNKNOWN, Default::default())?;
        }
        std::thread::sleep(Duration::from_millis(500));
        let start = Instant::now();
        // Up to one round of the numbers, so that each is seen once.
        while start.elapsed() < Duration::from_secs(seconds) && (quiet || sent.len() < NUMBERS - 1)
        {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
            let buffer: ID3D11Texture2D = chain.GetBuffer(0)?;
            let mut view = None;
            device.CreateRenderTargetView(&buffer, None, Some(&mut view))?;
            let view = view.unwrap();
            context.ClearRenderTargetView(&view, &[0.12, 0.16, 0.22, 1.0]);
            let number = (sent.len() + 1) % NUMBERS;
            let x = (sent.len() * 8 % size.0 as usize) as i32;
            let bar = RECT {
                left: x,
                top: 200,
                right: x + 40,
                bottom: size.1 as i32 - 200,
            };
            context.ClearView(&view, &[0.9, 0.7, 0.3, 1.0], Some(&[bar]));
            for b in 0..BITS {
                let on = (number >> b & 1) as f32;
                let left = b as i32 * CELL as i32;
                let (right, bottom) = (left + CELL as i32, CELL as i32);
                let cell = RECT {
                    left,
                    top: 0,
                    right,
                    bottom,
                };
                context.ClearView(&view, &[on, on, on, 1.0], Some(&[cell]));
            }
            sent.push(now());
            chain.Present(1, DXGI_PRESENT(0)).ok()?;
        }
        let took = start.elapsed().as_secs_f64();
        std::thread::sleep(Duration::from_millis(100));
        end.store(true, Ordering::Relaxed);
        for t in threads {
            if let Err(e) = t.join().unwrap() {
                println!("watching: {e}");
            }
        }
        println!(
            "{name}: drawn {:.0} a second for {took:.0} s",
            sent.len() as f64 / took
        );
        if exclusive {
            _ = chain.SetFullscreenState(false, None);
        }
        _ = DestroyWindow(window);
    }
    if quiet {
        return Ok(());
    }
    let mut hz = 0;
    unsafe { _ = QueryPerformanceFrequency(&mut hz) };
    let ms = |t: i64| t as f64 * 1000.0 / hz as f64;
    let (there, shown) = (there.lock().unwrap(), shown.lock().unwrap());
    for (what, seen) in [("on the monitor", &there), ("on the panel", &shown)] {
        // The first ones go while the watching begins.
        let times: Vec<_> = (240.min(sent.len())..sent.len())
            .map(|i| (sent[i], seen[i + 1]))
            .collect();
        let got: Vec<_> = times.iter().filter(|t| t.1 != 0).collect();
        if got.is_empty() {
            println!("{what}: nothing seen");
            continue;
        }
        let part = got.len() as f64 * 100.0 / times.len() as f64;
        println!("{what}: {part:.1}% of the frames");
        println!(
            "  after the drawing: {}",
            spread(got.iter().map(|t| ms(t.1 - t.0)).collect())
        );
        let gaps = got.windows(2).map(|w| ms(w[1].1 - w[0].1)).collect();
        println!("  between frames: {}", spread(gaps));
    }
    let both = there
        .iter()
        .zip(shown.iter())
        .filter(|t| *t.0 != 0 && *t.1 != 0);
    println!(
        "from the monitor to the panel: {}",
        spread(both.map(|t| ms(t.1 - t.0)).collect())
    );
    Ok(())
}

pub fn shared(which: &str) -> Result<()> {
    for path in &displays()?.0 {
        let (monitor, name) = names(path);
        if monitor == format!("PawSplit {which}") || which == "panel" {
            println!("shared: {}", share(&name)?);
        }
    }
    Ok(())
}
