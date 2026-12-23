// Desktop widgets (date, music, weather, photo, GIF): layered windows on the main display, behind all apps.
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Mutex;
use std::result::Result::Ok; // GDI+ also exports an "Ok"
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::GdiPlus::*;
use windows::Win32::Media::Audio::{eMultimedia, eRender, Endpoints::IAudioMeterInformation, IMMDeviceEnumerator, MMDeviceEnumerator};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::Dialogs::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{keybd_event, GetAsyncKeyState, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, VK_LBUTTON, VK_RBUTTON};
use windows::Win32::UI::WindowsAndMessaging::*;

const NAMES: [&str; 5] = ["Date", "Music", "Weather", "Photo", "GIF"];
const BASE: [(i32, i32); 5] = [(420, 130), (320, 130), (240, 130), (260, 200), (200, 200)];
const FONTS: [(&str, PCWSTR); 8] = [("Light", w!("Segoe UI Light")), ("Classic", w!("Georgia")), ("Mono", w!("Consolas")), ("Handwritten", w!("Segoe Script")), ("Bold", w!("Impact")), ("Modern", w!("Bahnschrift")), ("Gothic", w!("Pirata One")), ("Fraktur", w!("UnifrakturMaguntia"))];

#[derive(Clone, Default)]
struct W { id: usize, kind: usize, x: i32, y: i32, w: i32, h: i32, font: usize, path: String, hwnd: isize }
/// what the mouse is doing to a widget
#[derive(Clone, Copy)]
struct Drag { id: usize, from: POINT, start: [i32; 4], grab: (i32, i32) }
struct State { list: Vec<W>, next: usize, light: bool, title: String, artist: String, playing: bool, weather: String, drag: Option<Drag>, placing: Option<(usize, bool)>, add: bool }
static S: Mutex<State> = Mutex::new(State { list: Vec::new(), next: 1, light: false, title: String::new(), artist: String::new(), playing: false, weather: String::new(), drag: None, placing: None, add: false });

fn file() -> std::path::PathBuf { crate::data_dir().join("widgets-v2.txt") }

fn save() {
    let text: String = S.lock().unwrap().list.iter().map(|w| format!("{}|{}|{}|{}|{}|{}|{}\n", w.kind, w.x, w.y, w.w, w.h, w.font, w.path)).collect();
    let _ = std::fs::write(file(), text);
}

/// names of the widgets shown as tiles in the top panel (three fit, plus the + tile)
pub fn tiles() -> Vec<&'static str> { S.lock().unwrap().list.iter().take(3).map(|w| NAMES[w.kind]).collect() }

/// changes whenever the tiles need redrawing
pub fn sig() -> usize { S.lock().unwrap().list.iter().take(3).fold(0, |a, w| a * 6 + w.kind + 1) }

/// a tile in the top panel was pressed: remove that widget, or open the add menu for the + tile
pub fn tile(k: usize) {
    let mut s = S.lock().unwrap();
    if k < s.list.len().min(3) {
        s.list.remove(k);
        drop(s);
        save();
    } else {
        s.add = true;
    }
}

pub fn is_light() -> bool { S.lock().unwrap().light }

/// called by the dock: theme colour and what's playing
pub fn sync(light: bool, title: &str, artist: &str, playing: bool) {
    let mut s = S.lock().unwrap();
    s.light = light;
    s.title = title.to_string();
    s.artist = artist.to_string();
    s.playing = playing;
}

pub fn start() {
    if let Ok(t) = std::fs::read_to_string(file()) {
        let mut s = S.lock().unwrap();
        for l in t.lines() {
            let p: Vec<&str> = l.splitn(7, '|').collect();
            if p.len() < 7 {
                continue;
            }
            let v: Vec<i32> = p[..6].iter().filter_map(|n| n.parse().ok()).collect();
            if v.len() == 6 && (v[0] as usize) < NAMES.len() {
                let id = s.next;
                s.next += 1;
                s.list.push(W { id, kind: v[0] as usize, x: v[1], y: v[2], w: v[3], h: v[4], font: v[5] as usize % FONTS.len(), path: p[6].into(), hwnd: 0 });
            }
        }
    }
    std::thread::spawn(|| loop {
        if !S.lock().unwrap().list.iter().any(|w| w.kind == 2) {
            std::thread::sleep(std::time::Duration::from_secs(5));
            continue;
        }
        let out = crate::curl(&["-s", "-m", "10", "https://wttr.in/?m&format=%t|%C|%l"]);
        let text = out.ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
        let ok = text.matches('|').count() == 2;
        if ok {
            S.lock().unwrap().weather = text;
        }
        std::thread::sleep(std::time::Duration::from_secs(if ok { 1800 } else { 60 }));
    });
    std::thread::spawn(|| unsafe { run() });
}

/// the window that shows the desktop icons (Progman, or a WorkerW)
unsafe fn desktop() -> HWND {
    let progman = FindWindowW(w!("Progman"), None).unwrap_or_default();
    if FindWindowExW(progman, None, w!("SHELLDLL_DefView"), None).is_ok() {
        return progman;
    }
    let mut after = HWND::default();
    while let Ok(wk) = FindWindowExW(None, after, w!("WorkerW"), None) {
        if FindWindowExW(wk, None, w!("SHELLDLL_DefView"), None).is_ok() {
            return wk;
        }
        after = wk;
    }
    progman
}

/// directly above the desktop: behind every app, never behind the wallpaper (also after Show Desktop)
unsafe fn settle(h: HWND) {
    let above = GetWindow(desktop(), GW_HWNDPREV).unwrap_or_default();
    if above == h {
        return;
    }
    let topmost = !above.is_invalid() && GetWindowLongW(above, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0;
    let after = if above.is_invalid() || topmost { HWND_TOP } else { above };
    if GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0 {
        let _ = SetWindowPos(h, HWND_NOTOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    }
    let _ = SetWindowPos(h, after, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
}

static GRID: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// snap to the grid, or to the middle of the screen when close to it
fn snap(pos: i32, len: i32, screen: i32) -> i32 {
    let step = (20.0 * scale()) as i32;
    let mid = (screen - len) / 2;
    let v = if (pos - mid).abs() < step { mid } else { (pos + step / 2).div_euclid(step) * step };
    v.clamp(0, (screen - len).max(0))
}

/// dots and centre lines over the main display, just under the widget being dragged
unsafe fn show_grid(under: HWND) {
    let mut h = HWND(GRID.load(std::sync::atomic::Ordering::Relaxed) as *mut c_void);
    let (wd, ht) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
    if h.is_invalid() {
        let style = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let Ok(n) = CreateWindowExW(style, w!("STATIC"), w!(""), WS_POPUP, 0, 0, wd, ht, None, None, None, None) else { return };
        h = n;
        let dc = CreateCompatibleDC(None);
        let bi = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: wd, biHeight: -ht, biPlanes: 1, biBitCount: 32, ..Default::default() }, ..Default::default() };
        let mut bits: *mut c_void = std::ptr::null_mut();
        if let Ok(bmp) = CreateDIBSection(dc, &bi, DIB_RGB_COLORS, &mut bits, None, 0) {
            let old = SelectObject(dc, bmp);
            let px = std::slice::from_raw_parts_mut(bits as *mut u32, (wd * ht) as usize);
            let step = (20.0 * scale()) as i32;
            for y in 0..ht {
                for x in 0..wd {
                    let (dx, dy) = (x % step, y % step);
                    // premultiplied ARGB: centre lines, dots, then a faint shade
                    px[(y * wd + x) as usize] = if (x - wd / 2).abs() < 1 || (y - ht / 2).abs() < 1 { 0x9060_6090 } else if dx < 2 && dy < 2 { 0x80_808080 } else { 0x2800_0000 };
                }
            }
            let size = SIZE { cx: wd, cy: ht };
            let zero = POINT::default();
            let blend = BLENDFUNCTION { BlendOp: 0, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: 1 };
            let _ = UpdateLayeredWindow(h, None, Some(&zero), Some(&size), dc, Some(&zero), COLORREF(0), Some(&blend), ULW_ALPHA);
            SelectObject(dc, old);
            let _ = DeleteObject(bmp);
        }
        let _ = DeleteDC(dc);
        GRID.store(h.0 as isize, std::sync::atomic::Ordering::Relaxed);
    }
    let _ = SetWindowPos(h, under, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
}

unsafe fn hide_grid() {
    let h = GRID.swap(0, std::sync::atomic::Ordering::Relaxed);
    if h != 0 {
        let _ = DestroyWindow(HWND(h as *mut c_void));
    }
}

unsafe fn sunk(h: HWND) -> bool {
    let mut n = GetWindow(desktop(), GW_HWNDNEXT);
    while let Ok(w) = n {
        if w == h {
            return true;
        }
        n = GetWindow(w, GW_HWNDNEXT);
    }
    false
}

/// (text, size, top)
fn content(i: usize, font: usize, s: &State) -> Vec<(String, f32, f32)> {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    match i {
        0 => {
            let day = ["SUNDAY", "MONDAY", "TUESDAY", "WEDNESDAY", "THURSDAY", "FRIDAY", "SATURDAY"][t.wDayOfWeek as usize % 7];
            let day = if font >= 6 { format!("{}{}", &day[..1], day[1..].to_lowercase()) } else { day.to_string() };
            vec![(day, 58.0, 14.0), (format!("{:02}  |  {:02}  |  {}", t.wDay, t.wMonth, t.wYear), 22.0, 90.0)]
        }
        1 => {
            let title = if s.title.is_empty() { "Nothing playing".into() } else { s.title.clone() };
            let play = if s.playing { "\u{2759}\u{2759}" } else { "\u{25B6}" };
            vec![(title, 20.0, 14.0), (s.artist.clone(), 14.0, 46.0), (format!("\u{25C0}\u{25C0}          {play}          \u{25B6}\u{25B6}"), 20.0, 84.0)]
        }
        _ => {
            let p: Vec<&str> = s.weather.split('|').collect();
            if p.len() == 3 {
                vec![(p[0].trim_start_matches('+').into(), 40.0, 10.0), (p[1].into(), 17.0, 68.0), (p[2].trim().into(), 12.0, 98.0)]
            } else {
                vec![("Loading weather\u{2026}".into(), 17.0, 48.0)]
            }
        }
    }
}

fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain(Some(0)).collect() }

fn scale() -> f32 { unsafe { (GetSystemMetrics(SM_CYSCREEN) as f32 / 1080.0).max(1.0) } }

fn screen() -> (i32, i32) { unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) } }

unsafe fn pick_file(gif: bool) -> Option<String> {
    let filter: Vec<u16> = if gif { "GIF\0*.gif\0\0" } else { "Pictures\0*.jpg;*.jpeg;*.png;*.bmp\0\0" }.encode_utf16().collect();
    let mut buf = [0u16; 520];
    let mut o = OPENFILENAMEW { lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32, lpstrFilter: PCWSTR(filter.as_ptr()), lpstrFile: PWSTR(buf.as_mut_ptr()), nMaxFile: buf.len() as u32, Flags: OFN_FILEMUSTEXIST | OFN_NOCHANGEDIR, ..Default::default() };
    GetOpenFileNameW(&mut o).as_bool().then(|| String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(0)]))
}

/// the + tile: choose a widget, it follows the mouse until you click the desktop spot
unsafe fn add_menu(owner: HWND) {
    let Ok(m) = CreatePopupMenu() else { return };
    for (n, name) in NAMES.iter().enumerate() {
        let t = wide(&format!("Add {name} widget"));
        let _ = AppendMenuW(m, MF_STRING, n + 1, PCWSTR(t.as_ptr()));
    }
    let mut p = POINT::default();
    let _ = GetCursorPos(&mut p);
    let _ = SetForegroundWindow(owner);
    let c = TrackPopupMenu(m, TPM_RETURNCMD, p.x, p.y, 0, owner, None).0 as usize;
    let _ = DestroyMenu(m);
    if c == 0 {
        return;
    }
    let kind = c - 1;
    let path = if kind >= 3 { let Some(f) = pick_file(kind == 4) else { return }; f } else { String::new() };
    let k = scale();
    let mut s = S.lock().unwrap();
    let id = s.next;
    s.next += 1;
    let (wd, ht) = ((BASE[kind].0 as f32 * k) as i32, (BASE[kind].1 as f32 * k) as i32);
    s.list.push(W { id, kind, x: p.x - wd / 2, y: p.y - ht / 2, w: wd, h: ht, font: 0, path, hwnd: 0 });
    s.placing = Some((id, false));
    drop(s);
    save();
}

/// a newly added widget sticks to the mouse until the next click
unsafe fn placing() {
    let Some((id, armed)) = S.lock().unwrap().placing else { return };
    let down = GetAsyncKeyState(VK_LBUTTON.0 as i32) < 0;
    let mut p = POINT::default();
    let _ = GetCursorPos(&mut p);
    let mut s = S.lock().unwrap();
    let Some(w) = s.list.iter_mut().find(|w| w.id == id) else { s.placing = None; return };
    w.x = snap(p.x - w.w / 2, w.w, screen().0);
    w.y = snap(p.y - w.h / 2, w.h, screen().1);
    let (x, y, hwnd) = (w.x, w.y, HWND(w.hwnd as *mut c_void));
    let done = armed && down;
    s.placing = if done { None } else { Some((id, armed || !down)) };
    drop(s);
    if !hwnd.is_invalid() {
        let _ = SetWindowPos(hwnd, if done { HWND_NOTOPMOST } else { HWND_TOPMOST }, x, y, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
        if done {
            hide_grid();
            settle(hwnd);
            save();
        } else {
            show_grid(hwnd);
        }
    }
}

/// which side or corner is under the cursor
fn grab_at(it: &W, x: i32, y: i32) -> (i32, i32) {
    let e = (24.0 * scale()) as i32;
    let side = |v: i32, len: i32| if v < e.min(len / 4) { -1 } else if v > len - e.min(len / 4) { 1 } else { 0 };
    (side(x, it.w), side(y, it.h))
}

/// height / width of the picture, for photo and GIF widgets
unsafe fn shape(path: &str) -> Option<f32> {
    let mut img: *mut GpImage = std::ptr::null_mut();
    GdipLoadImageFromFile(PCWSTR(wide(path).as_ptr()), &mut img);
    if img.is_null() {
        return None;
    }
    let (mut w, mut h) = (0u32, 0u32);
    GdipGetImageWidth(img, &mut w);
    GdipGetImageHeight(img, &mut h);
    GdipDisposeImage(img);
    (w > 0 && h > 0).then(|| h as f32 / w as f32)
}

/// follows the cursor itself: a window that isn't focused stops getting mouse messages once the cursor leaves it
unsafe fn dragging(shapes: &mut HashMap<String, Option<f32>>) {
    let Some(d) = S.lock().unwrap().drag else { return };
    if GetAsyncKeyState(VK_LBUTTON.0 as i32) >= 0 && GetAsyncKeyState(VK_RBUTTON.0 as i32) >= 0 {
        S.lock().unwrap().drag = None;
        hide_grid();
        save();
        return;
    }
    let Some(it) = S.lock().unwrap().list.iter().find(|w| w.id == d.id).cloned() else { return };
    let mut p = POINT::default();
    let _ = GetCursorPos(&mut p);
    let (dx, dy) = (p.x - d.from.x, p.y - d.from.y);
    let [mut x, mut y, mut w, mut h] = d.start;
    let (sw, sh) = screen();
    let step = (20.0 * scale()) as i32;
    let (gx, gy) = d.grab;
    if (gx, gy) == (0, 0) {
        (x, y) = (snap(x + dx, w, sw), snap(y + dy, h, sh));
    } else {
        w = ((w + gx * dx) / step * step).clamp(step * 5, sw);
        h = ((h + gy * dy) / step * step).clamp(step * 4, sh);
        if it.kind >= 3 {
            // the frame keeps the picture's shape, so nothing gets cut off
            if let Some(r) = *shapes.entry(it.path.clone()).or_insert_with(|| shape(&it.path)) {
                if gx == 0 {
                    w = (h as f32 / r) as i32;
                } else {
                    h = (w as f32 * r) as i32;
                }
            }
        }
        if gx < 0 {
            x = d.start[0] + d.start[2] - w;
        }
        if gy < 0 {
            y = d.start[1] + d.start[3] - h;
        }
    }
    edit(d.id, |e| (e.x, e.y, e.w, e.h) = (x, y, w, h));
    let _ = SetWindowPos(HWND(it.hwnd as *mut c_void), None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
}

const SIDE: usize = 256;

/// a tall enough music widget gets the disc and visualizer; returns its scale
fn big(it: &W) -> Option<f32> {
    let k = it.w as f32 / 320.0;
    (it.kind == 1 && it.h as f32 >= 260.0 * k).then_some(k)
}

/// how loud the PC is right now, 0..1
unsafe fn peak(meter: &mut Option<IAudioMeterInformation>) -> f32 {
    if meter.is_none() {
        *meter = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .and_then(|e| e.GetDefaultAudioEndpoint(eRender, eMultimedia))
            .and_then(|d| d.Activate::<IAudioMeterInformation>(CLSCTX_ALL, None))
            .ok();
    }
    match meter.as_ref().map(|m| m.GetPeakValue()) {
        Some(Ok(v)) => v,
        _ => {
            *meter = None; // the output device changed
            0.0
        }
    }
}

/// the song's cover, centre-cropped to a square; a music note colour if there is none
unsafe fn load_cover() -> Vec<u32> {
    let mut px = vec![0xFF3A_3A46u32; SIDE * SIDE];
    let path = wide(&crate::data_dir().join("cover.img").to_string_lossy());
    let mut img: *mut GpImage = std::ptr::null_mut();
    GdipLoadImageFromFile(PCWSTR(path.as_ptr()), &mut img);
    if img.is_null() {
        return px;
    }
    let (mut w, mut h) = (0u32, 0u32);
    GdipGetImageWidth(img, &mut w);
    GdipGetImageHeight(img, &mut h);
    let mut surface: *mut GpBitmap = std::ptr::null_mut();
    let n = SIDE as i32;
    GdipCreateBitmapFromScan0(n, n, n * 4, 0x000E_200B, Some(px.as_mut_ptr() as *const u8), &mut surface);
    let mut g: *mut GpGraphics = std::ptr::null_mut();
    GdipGetImageGraphicsContext(surface as *mut GpImage, &mut g);
    let z = n as f32 / w.min(h).max(1) as f32;
    let (dw, dh) = ((w as f32 * z) as i32, (h as f32 * z) as i32);
    GdipDrawImageRectI(g, img, (n - dw) / 2, (n - dh) / 2, dw, dh);
    GdipDeleteGraphics(g);
    GdipDisposeImage(surface as *mut GpImage);
    GdipDisposeImage(img);
    px
}

/// spinning disc and bouncing bars, painted over the finished panel
fn disc(px: &mut [u32], it: &W, k: f32, cover: &[u32], angle: f32, bars: &[f32; 24], fg: u32) {
    let (wd, ht) = (it.w as f32, it.h as f32);
    let r = ((wd - 60.0 * k).min(ht - 175.0 * k) / 2.0).max(10.0);
    let (cx, cy) = (wd / 2.0, (ht - 155.0 * k) / 2.0);
    let (sin, cos) = angle.sin_cos();
    let grey = |v: u32| 0xFF00_0000 | v << 16 | v << 8 | v;
    for y in (cy - r).max(0.0) as i32..((cy + r) as i32 + 1).min(it.h) {
        for x in (cx - r).max(0.0) as i32..((cx + r) as i32 + 1).min(it.w) {
            let (dx, dy) = (x as f32 + 0.5 - cx, y as f32 + 0.5 - cy);
            let d = (dx * dx + dy * dy).sqrt() / r;
            if d > 1.0 {
                continue;
            }
            px[(y * it.w + x) as usize] = if d < 0.07 {
                grey(12) // spindle hole
            } else if d < 0.66 {
                let at = |v: f32| (((v / (r * 0.66) + 1.0) * 0.5 * SIDE as f32) as usize).min(SIDE - 1);
                cover[at(dy * cos - dx * sin) * SIDE + at(dx * cos + dy * sin)] | 0xFF00_0000
            } else {
                // vinyl grooves with a soft moving shine
                let shine = (dy.atan2(dx) * 2.0 + 1.0).cos().max(0.0).powi(6) * 34.0;
                grey((14.0 + if (d * r / 3.0) as i32 % 2 == 0 { 9.0 } else { 0.0 } + shine) as u32)
            };
        }
    }
    let slot = (wd - 48.0 * k) / 24.0;
    let bottom = ht - 126.0 * k;
    for (i, v) in bars.iter().enumerate() {
        let tall = 3.0 * k + v.min(1.0) * 24.0 * k;
        let left = (24.0 * k + i as f32 * slot) as i32;
        for y in (bottom - tall).max(0.0) as i32..(bottom as i32).min(it.h) {
            for x in left..(left + (slot * 0.6).max(1.0) as i32).min(it.w) {
                px[(y * it.w + x) as usize] = grey(fg);
            }
        }
    }
}

unsafe fn image(cache: &mut HashMap<String, (usize, u32)>, path: &str) -> (usize, u32) {
    *cache.entry(path.to_string()).or_insert_with(|| {
        let mut img: *mut GpImage = std::ptr::null_mut();
        GdipLoadImageFromFile(PCWSTR(wide(path).as_ptr()), &mut img);
        let mut n = 1u32;
        if !img.is_null() && path.to_lowercase().ends_with(".gif") {
            GdipImageGetFrameCount(img, &FrameDimensionTime, &mut n);
        }
        (img as usize, n.max(1))
    })
}

unsafe fn run() {
    // bundled blackletter fonts (SIL Open Font License, from Google Fonts)
    for f in [&include_bytes!("gothic.ttf")[..], &include_bytes!("fraktur.ttf")[..]] {
        let n = 0u32;
        let _ = AddFontMemResourceEx(f.as_ptr() as *const c_void, f.len() as u32, None, &n);
    }
    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    let mut meter = None;
    let mut bars = [0.0f32; 24];
    let mut angle = 0.0f32;
    let mut cover: Vec<u32> = Vec::new();
    let mut cover_at = None;
    let mut token = 0usize;
    let input = GdiplusStartupInput { GdiplusVersion: 1, ..Default::default() };
    GdiplusStartup(&mut token, &input, std::ptr::null_mut());
    let Ok(inst) = GetModuleHandleW(None) else { return };
    let class = w!("MarshallFlowWidget");
    let wc = WNDCLASSW { lpfnWndProc: Some(proc), hInstance: inst.into(), lpszClassName: class, hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(), ..Default::default() };
    RegisterClassW(&wc);
    let owner = CreateWindowExW(WS_EX_TOOLWINDOW, w!("STATIC"), w!(""), WS_POPUP, 0, 0, 0, 0, None, None, inst, None).unwrap_or_default();
    let mut images: HashMap<String, (usize, u32)> = HashMap::new();
    let mut shown: HashMap<usize, (isize, String)> = HashMap::new();
    let start = std::time::Instant::now();
    let (mut last, mut checked) = (start, start);
    let mut shapes: HashMap<String, Option<f32>> = HashMap::new();
    let mut msg = MSG::default();
    loop {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if std::mem::take(&mut S.lock().unwrap().add) {
            add_menu(owner);
        }
        // windows of removed widgets
        let ids: Vec<usize> = S.lock().unwrap().list.iter().map(|w| w.id).collect();
        shown.retain(|id, v| {
            let keep = ids.contains(id);
            if !keep {
                let _ = DestroyWindow(HWND(v.0 as *mut c_void));
            }
            keep
        });
        dragging(&mut shapes);
        let dt = last.elapsed().as_secs_f32().min(0.1);
        last = std::time::Instant::now();
        let check = checked.elapsed().as_millis() > 500;
        if check {
            checked = last;
        }
        let mut animated = false;
        let (any_big, playing) = { let s = S.lock().unwrap(); (s.list.iter().any(|w| big(w).is_some()), s.playing) };
        if any_big {
            let loud = if playing { peak(&mut meter) } else { 0.0 };
            let t = start.elapsed().as_secs_f32();
            for (i, b) in bars.iter_mut().enumerate() {
                let wave = 0.3 + 0.7 * ((i as f32 * 1.7 + t * 7.0).sin() * (i as f32 * 0.6 - t * 4.0).cos()).abs();
                *b = (loud * wave * 1.3).max(*b * (-6.0 * dt).exp());
            }
            if playing {
                angle = (angle + 1.1 * dt) % std::f32::consts::TAU;
            }
            animated = playing || bars.iter().any(|b| *b > 0.02);
            let at = std::fs::metadata(crate::data_dir().join("cover.img")).and_then(|m| m.modified()).ok();
            if cover.is_empty() || at != cover_at {
                cover_at = at;
                cover = load_cover();
            }
        }
        for id in ids {
            let (mut w, light, lines) = {
                let s = S.lock().unwrap();
                let Some(w) = s.list.iter().find(|w| w.id == id).cloned() else { continue };
                let lines = if w.kind < 3 { content(w.kind, w.font, &s) } else { Vec::new() };
                (w, s.light, lines)
            };
            if w.hwnd == 0 {
                let Ok(h) = CreateWindowExW(WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, class, w!(""), WS_POPUP, w.x, w.y, 1, 1, None, None, inst, None) else { continue };
                w.hwnd = h.0 as isize;
                if let Some(e) = S.lock().unwrap().list.iter_mut().find(|e| e.id == id) {
                    e.hwnd = w.hwnd;
                }
                let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
                settle(h);
                shown.insert(id, (w.hwnd, String::new()));
            }
            let mut img = (0usize, 1u32);
            if w.kind >= 3 {
                img = image(&mut images, &w.path);
                // give the frame the picture's shape (new widget, or picture changed)
                if let Some(r) = *shapes.entry(w.path.clone()).or_insert_with(|| shape(&w.path)) {
                    let h = ((w.w as f32 * r) as i32).max(1);
                    if (h - w.h).abs() > 2 {
                        edit(id, |e| e.h = h);
                        w.h = h;
                    }
                }
            }
            let frame = (start.elapsed().as_millis() / 80) as u32 % img.1;
            animated |= img.1 > 1;
            let music = big(&w).map(|_| (cover.as_slice(), angle, bars));
            let moving = if music.is_some() { format!("{angle}{bars:?}{cover_at:?}") } else { String::new() };
            let key = format!("{light}{}{}x{}{frame}{moving}{lines:?}", w.font, w.w, w.h);
            let h = HWND(w.hwnd as *mut c_void);
            if let Some(v) = shown.get_mut(&id) {
                if v.1 != key {
                    draw(&w, h, light, &lines, img.0 as *mut GpImage, frame, music);
                    v.1 = key;
                }
            }
            let busy = { let s = S.lock().unwrap(); s.drag.is_some() || s.placing.is_some() };
            if !busy && check && sunk(h) {
                settle(h);
            }
        }
        placing();
        let busy = { let s = S.lock().unwrap(); s.placing.is_some() || s.drag.is_some() };
        MsgWaitForMultipleObjects(None, false, if busy { 10 } else if animated { 15 } else { 100 }, QS_ALLINPUT);
    }
}

/// GDI+ paints the picture, GDI paints a white-on-black text mask that is tinted over a rounded panel
unsafe fn draw(it: &W, hwnd: HWND, light: bool, lines: &[(String, f32, f32)], img: *mut GpImage, frame: u32, music: Option<(&[u32], f32, [f32; 24])>) {
    let (wd, ht) = (it.w.max(1), it.h.max(1));
    let k = (wd as f32 / BASE[it.kind].0 as f32).min(ht as f32 / BASE[it.kind].1 as f32);
    let dc = CreateCompatibleDC(None);
    let bi = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: wd, biHeight: -ht, biPlanes: 1, biBitCount: 32, ..Default::default() }, ..Default::default() };
    let mut bits: *mut c_void = std::ptr::null_mut();
    let Ok(bmp) = CreateDIBSection(dc, &bi, DIB_RGB_COLORS, &mut bits, None, 0) else { let _ = DeleteDC(dc); return };
    let old = SelectObject(dc, bmp);
    SetBkMode(dc, TRANSPARENT);
    SetTextColor(dc, COLORREF(0x00FF_FFFF));
    let px = std::slice::from_raw_parts_mut(bits as *mut u32, (wd * ht) as usize);
    let k = big(it).unwrap_or(k);
    for (n, (text, size, top)) in lines.iter().enumerate() {
        if text.is_empty() {
            continue;
        }
        let f = CreateFontW(-((size * k) as i32), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 4, 0, FONTS[it.font].1);
        let of = SelectObject(dc, f);
        let mid = (ht - (BASE[it.kind].1 as f32 * k) as i32) / 2;
        // the big layout puts title, artist and buttons under the disc
        let y = if big(it).is_some() { ht - ([116.0, 90.0, 50.0][n.min(2)] * k) as i32 } else { mid + (top * k) as i32 };
        let mut r = RECT { left: (14.0 * k) as i32, top: y, right: wd - (14.0 * k) as i32, bottom: ht };
        let mut t: Vec<u16> = text.encode_utf16().collect();
        DrawTextW(dc, &mut t, &mut r, DT_CENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX);
        SelectObject(dc, of);
        let _ = DeleteObject(f);
    }
    let _ = GdiFlush();
    if it.kind >= 3 && !img.is_null() {
        // fill the frame, cropping the overflow
        let (mut iw, mut ih) = (0u32, 0u32);
        GdipGetImageWidth(img, &mut iw);
        GdipGetImageHeight(img, &mut ih);
        GdipImageSelectActiveFrame(img, &FrameDimensionTime, frame);
        let mut surface: *mut GpBitmap = std::ptr::null_mut();
        // 0x000E200B = 32-bit premultiplied ARGB
        GdipCreateBitmapFromScan0(wd, ht, wd * 4, 0x000E_200B, Some(bits as *const u8), &mut surface);
        let mut g: *mut GpGraphics = std::ptr::null_mut();
        GdipGetImageGraphicsContext(surface as *mut GpImage, &mut g);
        let z = (wd as f32 / iw.max(1) as f32).max(ht as f32 / ih.max(1) as f32);
        let (dw, dh) = ((iw as f32 * z) as i32, (ih as f32 * z) as i32);
        GdipDrawImageRectI(g, img, (wd - dw) / 2, (ht - dh) / 2, dw, dh);
        GdipDeleteGraphics(g);
        GdipDisposeImage(surface as *mut GpImage);
    }
    let (bg, fg, alpha) = if light { (235.0, 20.0, 205.0) } else { (22.0, 245.0, 195.0) };
    let rad = (26.0 * k).min(ht as f32 / 3.0);
    for y in 0..ht {
        for x in 0..wd {
            let p = &mut px[(y * wd + x) as usize];
            let dx = (rad - x as f32 - 0.5).max(x as f32 + 0.5 - (wd as f32 - rad)).max(0.0);
            let dy = (rad - y as f32 - 0.5).max(y as f32 + 0.5 - (ht as f32 - rad)).max(0.0);
            let inside = (rad - (dx * dx + dy * dy).sqrt() + 0.5).clamp(0.0, 1.0);
            if it.kind >= 3 {
                let cut = |s: u32| (((*p >> s) & 255) as f32 * inside) as u32;
                *p = cut(24).max(1) << 24 | cut(16) << 16 | cut(8) << 8 | cut(0);
                continue;
            }
            let c = ((*p >> 8) & 255) as f32 / 255.0;
            // the date floats with no panel (alpha 1 so it can still be grabbed anywhere)
            let (a, v) = if it.kind == 0 {
                let a = (c * 255.0).max(1.0);
                (a, (fg * a / 255.0) as u32)
            } else {
                let a = (alpha + (255.0 - alpha) * c) * inside;
                (a.max(1.0), ((bg + (fg - bg) * c) * a / 255.0) as u32)
            };
            *p = ((a as u32) << 24) | (v << 16) | (v << 8) | v;
        }
    }
    if let (Some(k), Some((cover, angle, bars))) = (big(it), music) {
        disc(px, it, k, cover, angle, &bars, fg as u32);
    }
    let size = SIZE { cx: wd, cy: ht };
    let zero = POINT::default();
    let blend = BLENDFUNCTION { BlendOp: 0, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: 1 };
    let _ = UpdateLayeredWindow(hwnd, None, None, Some(&size), dc, Some(&zero), COLORREF(0), Some(&blend), ULW_ALPHA);
    SelectObject(dc, old);
    let _ = DeleteObject(bmp);
    let _ = DeleteDC(dc);
}

fn find(hwnd: HWND) -> Option<W> { S.lock().unwrap().list.iter().find(|w| w.hwnd == hwnd.0 as isize).cloned() }

fn edit(id: usize, f: impl FnOnce(&mut W)) {
    if let Some(w) = S.lock().unwrap().list.iter_mut().find(|w| w.id == id) {
        f(w);
    }
}

unsafe fn menu(hwnd: HWND, it: &W) {
    let Ok(m) = CreatePopupMenu() else { return };
    if it.kind < 3 {
        for (n, f) in FONTS.iter().enumerate() {
            let t = wide(&format!("Font: {}", f.0));
            let _ = AppendMenuW(m, if n == it.font { MF_CHECKED } else { MF_STRING }, 100 + n, PCWSTR(t.as_ptr()));
        }
    } else {
        let _ = AppendMenuW(m, MF_STRING, 201, w!("Change picture\u{2026}"));
    }
    let _ = AppendMenuW(m, MF_STRING, 200, w!("Remove widget"));
    let mut p = POINT::default();
    let _ = GetCursorPos(&mut p);
    let _ = SetForegroundWindow(hwnd);
    let c = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, p.x, p.y, 0, hwnd, None).0 as usize;
    let _ = DestroyMenu(m);
    if (100..100 + FONTS.len()).contains(&c) {
        edit(it.id, |w| w.font = c - 100);
    } else if c == 200 {
        S.lock().unwrap().list.retain(|w| w.id != it.id);
    } else if c == 201 {
        if let Some(f) = pick_file(it.kind == 4) {
            edit(it.id, |w| w.path = f);
        }
    }
    save();
}

/// drag the middle to move, drag a corner to resize
unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let x = (lp.0 & 0xFFFF) as i16 as i32;
    let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
    match msg {
        WM_LBUTTONDOWN => {
            let Some(it) = find(hwnd) else { return LRESULT(0) };
            if S.lock().unwrap().placing.is_some() {
                return LRESULT(0);
            }
            let k = (it.w as f32 / BASE[it.kind].0 as f32).min(it.h as f32 / BASE[it.kind].1 as f32);
            let mid = (it.h - (BASE[it.kind].1 as f32 * k) as i32) / 2;
            let grab = grab_at(&it, x, y);
            // music buttons
            let buttons = match big(&it) {
                Some(b) => y as f32 > it.h as f32 - 56.0 * b,
                None => (y - mid) as f32 > 78.0 * k,
            };
            if grab == (0, 0) && it.kind == 1 && buttons {
                let key: u8 = if x < it.w * 3 / 8 { 0xB1 } else if x > it.w * 5 / 8 { 0xB0 } else { 0xB3 };
                keybd_event(key, 0, KEYBD_EVENT_FLAGS(0), 0);
                keybd_event(key, 0, KEYEVENTF_KEYUP, 0);
                return LRESULT(0);
            }
            let mut from = POINT::default();
            let _ = GetCursorPos(&mut from);
            S.lock().unwrap().drag = Some(Drag { id: it.id, from, start: [it.x, it.y, it.w, it.h], grab });
            show_grid(hwnd);
        }
        WM_SETCURSOR => {
            let Some(it) = find(hwnd) else { return LRESULT(0) };
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            let id = match grab_at(&it, p.x - it.x, p.y - it.y) {
                (0, 0) => IDC_SIZEALL,
                (0, _) => IDC_SIZENS,
                (_, 0) => IDC_SIZEWE,
                (a, b) if a == b => IDC_SIZENWSE,
                _ => IDC_SIZENESW,
            };
            SetCursor(LoadCursorW(None, id).unwrap_or_default());
            return LRESULT(1);
        }
        WM_RBUTTONUP => {
            if let Some(it) = find(hwnd) {
                menu(hwnd, &it);
            }
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}
