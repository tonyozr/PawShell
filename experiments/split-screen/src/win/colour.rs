//! HDR of the halves, which goes by the panel's.

use super::*;

/// What a monitor's colours are like.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Colour {
    pub hdr: bool,
    /// How bright the white of ordinary programs is, in 1/1000 of 80 nits.
    pub white: u32,
}

#[repr(C)]
#[derive(Default)]
struct Value {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    value: u32,
}

/// What Windows' own slider uses; not in the headers.
#[repr(C)]
#[derive(Default)]
struct SetWhite {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    white: u32,
    last: u32,
}

fn header(
    path: &DISPLAYCONFIG_PATH_INFO,
    kind: i32,
    size: usize,
) -> DISPLAYCONFIG_DEVICE_INFO_HEADER {
    DISPLAYCONFIG_DEVICE_INFO_HEADER {
        r#type: DISPLAYCONFIG_DEVICE_INFO_TYPE(kind),
        size: size as u32,
        adapterId: path.targetInfo.adapterId,
        id: path.targetInfo.id,
    }
}

pub fn colour(path: &DISPLAYCONFIG_PATH_INFO) -> Colour {
    let mut info = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO::default();
    info.header = header(path, 9, size_of_val(&info));
    let mut white = DISPLAYCONFIG_SDR_WHITE_LEVEL::default();
    white.header = header(path, 11, size_of_val(&white));
    unsafe {
        DisplayConfigGetDeviceInfo(&mut info.header);
        DisplayConfigGetDeviceInfo(&mut white.header);
        Colour {
            // Bit 1: on now.
            hdr: info.Anonymous.value & 2 != 0,
            white: white.SDRWhiteLevel,
        }
    }
}

/// Makes the halves like the panel. True if HDR was switched, after which
/// the monitors are to be looked at anew.
pub fn follow(all: &Paths) -> bool {
    let half = |p: &&DISPLAYCONFIG_PATH_INFO| own(&names(p).0);
    let Some(panel) = all.0.iter().find(|p| !half(p)).map(colour) else {
        return false;
    };
    let mut switched = false;
    for path in all.0.iter().filter(half) {
        let now = colour(path);
        let mut set = Value {
            value: u32::from(panel.hdr),
            ..Default::default()
        };
        if now.hdr != panel.hdr {
            // SET_HDR_STATE, or what older Windows has for it.
            let done = [16, 10].iter().any(|&kind| {
                set.header = header(path, kind, size_of::<Value>());
                unsafe { DisplayConfigSetDeviceInfo(&set.header) == 0 }
            });
            println!("{}: HDR {} set: {done}", names(path).0, panel.hdr);
            switched |= done;
        } else if now.hdr && now.white != panel.white {
            let mut set = SetWhite {
                white: panel.white,
                last: 1,
                ..Default::default()
            };
            set.header = header(path, 0xFFFFFFEE_u32 as i32, size_of::<SetWhite>());
            let result = unsafe { DisplayConfigSetDeviceInfo(&set.header) };
            println!(
                "{}: white {} -> {}: {result}",
                names(path).0,
                now.white,
                panel.white
            );
        }
    }
    switched
}

/// Whether the output is composed in HDR.
pub fn is_hdr(output: &IDXGIOutput1) -> bool {
    let desc = output
        .cast::<IDXGIOutput6>()
        .and_then(|o| unsafe { o.GetDesc1() });
    desc.is_ok_and(|d| d.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020)
}

fn half_float(h: u16) -> f32 {
    let (sign, exponent, rest) = (h >> 15, (h >> 10) & 31, h & 1023);
    let size = match exponent {
        0 => f32::from(rest) * 2f32.powi(-24),
        _ => (1.0 + f32::from(rest) / 1024.0) * 2f32.powi(i32::from(exponent) - 15),
    };
    if sign == 1 { -size } else { size }
}

/// The pixels of an output at these points, in scRGB (1.0 is 80 nits).
fn look(name: &str, points: &[(u32, u32)]) -> Result<Vec<[f32; 3]>> {
    let (adapter, output, _) = output(name)?;
    let (device, context) = moving::device(&adapter)?;
    unsafe {
        let output: IDXGIOutput5 = output.cast()?;
        let copy = output.DuplicateOutput1(&device, 0, &[DXGI_FORMAT_R16G16B16A16_FLOAT])?;
        let start = Instant::now();
        let mut found = Vec::new();
        while start.elapsed() < Duration::from_millis(700) {
            let (mut info, mut frame) = (Default::default(), None);
            if copy.AcquireNextFrame(100, &mut info, &mut frame).is_err() {
                continue;
            }
            if info.LastPresentTime != 0 || found.is_empty() {
                let frame: ID3D11Texture2D = frame.unwrap().cast()?;
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                frame.GetDesc(&mut desc);
                desc.Usage = D3D11_USAGE_STAGING;
                desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                (desc.BindFlags, desc.MiscFlags) = (0, 0);
                let mut kept = None;
                device.CreateTexture2D(&desc, None, Some(&mut kept))?;
                let kept = kept.unwrap();
                context.CopyResource(&kept, &frame);
                let mut map = D3D11_MAPPED_SUBRESOURCE::default();
                context.Map(&kept, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
                let at = |&(x, y): &(u32, u32)| {
                    let row = (map.pData as *const u8).add((y * map.RowPitch) as usize);
                    let pixel = (row as *const [u16; 4]).add(x as usize).read();
                    [
                        half_float(pixel[0]),
                        half_float(pixel[1]),
                        half_float(pixel[2]),
                    ]
                };
                found = points.iter().map(at).collect();
                context.Unmap(&kept, 0);
            }
            copy.ReleaseFrame()?;
        }
        Ok(found)
    }
}

/// Patches from black to brighter than white and out of sRGB, drawn on a
/// monitor and read back from it and from the panel.
pub fn patches(which: &str) -> Result<()> {
    const PATCHES: [[f32; 3]; 8] = [
        [0.0, 0.0, 0.0],
        [0.02, 0.02, 0.02],
        [0.25, 0.25, 0.25],
        [1.0, 1.0, 1.0],
        [2.25, 2.25, 2.25],
        [5.0, 5.0, 5.0],
        [10.0, 10.0, 10.0],
        [2.0, -0.2, -0.05],
    ];
    let all = displays()?;
    let wanted = format!("PawSplit {which}");
    let gone = || Error::new(E_FAIL, "no such monitor");
    for path in &all.0 {
        println!("{}: {:?}", names(path).0, colour(path));
    }
    let find = |ok: &dyn Fn(&str) -> bool| {
        let mut all = all.0.iter().map(names);
        all.find(|n| ok(&n.0)).map(|n| n.1).ok_or_else(gone)
    };
    let panel = find(&|n| !own(n))?;
    let name = if which == "panel" {
        panel.clone()
    } else {
        find(&|n| n == wanted)?
    };
    let (adapter, _, place) = output(&name)?;
    let (left, top) = (place.left + 800, place.top + 200);
    let window = window(RECT {
        left,
        top,
        right: left + 800,
        bottom: top + 100,
    })?;
    unsafe {
        let (device, context) = moving::device(&adapter)?;
        let context: ID3D11DeviceContext1 = context.cast()?;
        let chain = chain(&adapter, &device, window, (800, 100), true, false)?;
        // Every buffer, for whichever is shown.
        for _ in 0..4 {
            let buffer: ID3D11Texture2D = chain.GetBuffer(0)?;
            let mut view = None;
            device.CreateRenderTargetView(&buffer, None, Some(&mut view))?;
            let view = view.unwrap();
            for (i, [r, g, b]) in PATCHES.into_iter().enumerate() {
                let left = i as i32 * 100;
                let patch = RECT {
                    left,
                    top: 0,
                    right: left + 100,
                    bottom: 100,
                };
                context.ClearView(&view, &[r, g, b, 1.0], Some(&[patch]));
            }
            chain.Present(1, DXGI_PRESENT(0)).ok()?;
        }
    }
    std::thread::sleep(Duration::from_millis(400));
    let points = |x: u32| -> Vec<_> { (0..8).map(|i| (x + 850 + i * 100, 250)).collect() };
    let there = look(&name, &points(0))?;
    let shown = if which == "panel" {
        // The copy that `--test` makes, if it runs.
        let copy: Vec<_> = (0..8).map(|i| (3750 + i * 100, 150)).collect();
        look(&panel, &copy)?
    } else {
        {
            // An area is on the panel where it is on the desktop.
            let at = |(x, y): (u32, u32)| (x + place.left as u32, y + place.top as u32);
            look(&panel, &points(0).into_iter().map(at).collect::<Vec<_>>())?
        }
    };
    unsafe { _ = DestroyWindow(window) };
    println!(
        "{:>24} {:>24} {:>24}",
        "drawn", "on the monitor", "on the panel"
    );
    for (i, patch) in PATCHES.iter().enumerate() {
        let show = |c: &[f32; 3]| format!("{:.3} {:.3} {:.3}", c[0], c[1], c[2]);
        println!(
            "{:>24} {:>24} {:>24}",
            show(patch),
            show(&there[i]),
            show(&shown[i])
        );
    }
    Ok(())
}
