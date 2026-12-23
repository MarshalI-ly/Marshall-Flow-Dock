// Desktop widgets (clock, music, weather): small layered windows on the main display, behind all apps.
use std::ffi::c_void;
use std::sync::Mutex;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, keybd_event, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, VK_LBUTTON, VK_RBUTTON};
use windows::Win32::UI::WindowsAndMessaging::*;

const SIZE: [(i32, i32); 3] = [(420, 130), (320, 130), (240, 130)];
const FONTS: [(&str, PCWSTR); 8] = [("Light", w!("Segoe UI Light")), ("Classic", w!("Georgia")), ("Mono", w!("Consolas")), ("Handwritten", w!("Segoe Script")), ("Bold", w!("Impact")), ("Modern", w!("Bahnschrift")), ("Gothic", w!("Pirata One")), ("Fraktur", w!("UnifrakturMaguntia"))];

#[derive(Clone, Copy)]
struct W { on: bool, x: i32, y: i32, font: usize, hwnd: isize }
struct State { w: [W; 3], light: bool, title: String, artist: String, playing: bool, weather: String, carry: Option<(usize, POINT)> }
static S: Mutex<State> = Mutex::new(State {
    w: [W { on: false, x: 80, y: 80, font: 0, hwnd: 0 }, W { on: false, x: 80, y: 230, font: 0, hwnd: 0 }, W { on: false, x: 80, y: 380, font: 0, hwnd: 0 }],
    light: false, title: String::new(), artist: String::new(), playing: false, weather: String::new(), carry: None,
});

fn file() -> std::path::PathBuf { crate::data_dir().join("placed-widgets.txt") }

fn save() {
    let text: String = S.lock().unwrap().w.iter().map(|w| format!("{} {} {} {}\n", w.on as u8, w.x, w.y, w.font)).collect();
    let _ = std::fs::write(file(), text);
}

pub fn is_on(i: usize) -> bool { S.lock().unwrap().w[i].on }

fn remove(i: usize) {
    S.lock().unwrap().w[i].on = false;
    save();
}

/// the mouse went down on this widget's tile in the top panel
pub fn pick_up(i: usize) {
    if is_on(i) {
        return remove(i);
    }
    let mut p = POINT::default();
    let _ = unsafe { GetCursorPos(&mut p) };
    S.lock().unwrap().carry = Some((i, p));
}

/// while the button is held the widget follows the mouse; letting go drops it on the desktop
unsafe fn carry() {
    let Some((i, from)) = S.lock().unwrap().carry else { return };
    let mut p = POINT::default();
    let _ = GetCursorPos(&mut p);
    let button = if GetSystemMetrics(SM_SWAPBUTTON) != 0 { VK_RBUTTON } else { VK_LBUTTON };
    let held = GetAsyncKeyState(button.0 as i32) < 0;
    // a plain click places nothing
    let dragged = (p.x - from.x).abs() + (p.y - from.y).abs() > 40;
    let (wd, ht) = ((SIZE[i].0 as f32 * scale()) as i32, (SIZE[i].1 as f32 * scale()) as i32);
    let x = snap(p.x - wd / 2, wd, GetSystemMetrics(SM_CXSCREEN));
    let y = snap(p.y - ht / 2, ht, GetSystemMetrics(SM_CYSCREEN));
    let hwnd = {
        let mut s = S.lock().unwrap();
        if dragged {
            (s.w[i].on, s.w[i].x, s.w[i].y) = (true, x, y);
        }
        if !held {
            s.carry = None;
        }
        s.w[i].hwnd
    };
    if dragged && hwnd != 0 {
        let h = HWND(hwnd as *mut c_void);
        let flags = SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
        let _ = SetWindowPos(h, if held { HWND_TOPMOST } else { HWND_NOTOPMOST }, x, y, 0, 0, flags);
        if held {
            show_grid(h);
        } else {
            settle(h);
        }
    }
    if !held {
        hide_grid();
        if dragged {
            save();
        }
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
        for (w, l) in s.w.iter_mut().zip(t.lines()) {
            let v: Vec<i32> = l.split(' ').filter_map(|n| n.parse().ok()).collect();
            if v.len() == 4 {
                (w.on, w.x, w.y, w.font) = (v[0] == 1, v[1], v[2], v[3] as usize % FONTS.len());
            }
        }
    }
    std::thread::spawn(|| loop {
        if !is_on(2) {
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

fn wide(s: &str) -> Vec<u16> { s.encode_utf16().collect() }

fn scale() -> f32 { unsafe { (GetSystemMetrics(SM_CYSCREEN) as f32 / 1080.0).max(1.0) } }

unsafe fn run() {
    // bundled blackletter fonts (SIL Open Font License, from Google Fonts)
    for f in [&include_bytes!("gothic.ttf")[..], &include_bytes!("fraktur.ttf")[..]] {
        let n = 0u32;
        let _ = AddFontMemResourceEx(f.as_ptr() as *const c_void, f.len() as u32, None, &n);
    }
    let Ok(inst) = GetModuleHandleW(None) else { return };
    let class = w!("MarshallFlowWidget");
    let wc = WNDCLASSW { lpfnWndProc: Some(proc), hInstance: inst.into(), lpszClassName: class, hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(), ..Default::default() };
    RegisterClassW(&wc);
    let mut last = [String::new(), String::new(), String::new()];
    let mut msg = MSG::default();
    loop {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        carry();
        for i in 0..3 {
            let (mut w, key, lines) = {
                let s = S.lock().unwrap();
                let lines = content(i, &s);
                (s.w[i], format!("{}{}{lines:?}", s.light, s.w[i].font), lines)
            };
            if w.on && w.hwnd == 0 {
                let Ok(h) = CreateWindowExW(WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, class, w!(""), WS_POPUP, w.x, w.y, 1, 1, None, None, inst, None) else { continue };
                w.hwnd = h.0 as isize;
                S.lock().unwrap().w[i].hwnd = w.hwnd;
                let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
                last[i].clear();
            } else if !w.on && w.hwnd != 0 {
                let _ = DestroyWindow(HWND(w.hwnd as *mut c_void));
                S.lock().unwrap().w[i].hwnd = 0;
                continue;
            }
            if w.on && last[i] != key {
                draw(i, HWND(w.hwnd as *mut c_void), &lines, w.font);
                last[i] = key;
            }
            if w.on && S.lock().unwrap().carry.is_none() {
                settle(HWND(w.hwnd as *mut c_void));
            }
        }
        let busy = S.lock().unwrap().carry.is_some();
        MsgWaitForMultipleObjects(None, false, if busy { 10 } else { 100 }, QS_ALLINPUT);
    }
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

/// (text, size, top)
fn content(i: usize, s: &State) -> Vec<(String, f32, f32)> {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    match i {
        0 => {
            let day = ["SUNDAY", "MONDAY", "TUESDAY", "WEDNESDAY", "THURSDAY", "FRIDAY", "SATURDAY"][t.wDayOfWeek as usize % 7];
            let day = if s.w[0].font >= 6 { format!("{}{}", &day[..1], day[1..].to_lowercase()) } else { day.to_string() };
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

/// white text on black gives a coverage mask, which is then tinted over a rounded glass panel
unsafe fn draw(i: usize, hwnd: HWND, lines: &[(String, f32, f32)], font: usize) {
    let k = scale();
    let (wd, ht) = ((SIZE[i].0 as f32 * k) as i32, (SIZE[i].1 as f32 * k) as i32);
    let dc = CreateCompatibleDC(None);
    let bi = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: wd, biHeight: -ht, biPlanes: 1, biBitCount: 32, ..Default::default() }, ..Default::default() };
    let mut bits: *mut c_void = std::ptr::null_mut();
    let Ok(bmp) = CreateDIBSection(dc, &bi, DIB_RGB_COLORS, &mut bits, None, 0) else { let _ = DeleteDC(dc); return };
    let old = SelectObject(dc, bmp);
    SetBkMode(dc, TRANSPARENT);
    SetTextColor(dc, COLORREF(0x00FF_FFFF));
    for (text, size, top) in lines {
        if text.is_empty() {
            continue;
        }
        let f = CreateFontW(-((size * k) as i32), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 4, 0, FONTS[font].1);
        let of = SelectObject(dc, f);
        let mut r = RECT { left: (14.0 * k) as i32, top: (top * k) as i32, right: wd - (14.0 * k) as i32, bottom: ht };
        let mut t = wide(text);
        DrawTextW(dc, &mut t, &mut r, DT_CENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX);
        SelectObject(dc, of);
        let _ = DeleteObject(f);
    }
    let _ = GdiFlush();
    let light = S.lock().unwrap().light;
    let (bg, fg, alpha) = if light { (235.0, 20.0, 205.0) } else { (22.0, 245.0, 195.0) };
    let px = std::slice::from_raw_parts_mut(bits as *mut u32, (wd * ht) as usize);
    let rad = 26.0 * k;
    for y in 0..ht {
        for x in 0..wd {
            let p = &mut px[(y * wd + x) as usize];
            let c = ((*p >> 8) & 255) as f32 / 255.0;
            let dx = (rad - x as f32 - 0.5).max(x as f32 + 0.5 - (wd as f32 - rad)).max(0.0);
            let dy = (rad - y as f32 - 0.5).max(y as f32 + 0.5 - (ht as f32 - rad)).max(0.0);
            let inside = (rad - (dx * dx + dy * dy).sqrt() + 0.5).clamp(0.0, 1.0);
            // the date floats with no panel (alpha 1 so it can still be grabbed anywhere)
            let (a, v) = if i == 0 {
                let a = (c * 255.0).max(1.0);
                (a, (fg * a / 255.0) as u32)
            } else {
                let a = (alpha + (255.0 - alpha) * c) * inside;
                (a, ((bg + (fg - bg) * c) * a / 255.0) as u32)
            };
            *p = ((a as u32) << 24) | (v << 16) | (v << 8) | v;
        }
    }
    let size = SIZE { cx: wd, cy: ht };
    let zero = POINT::default();
    let blend = BLENDFUNCTION { BlendOp: 0, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: 1 };
    let _ = UpdateLayeredWindow(hwnd, None, None, Some(&size), dc, Some(&zero), COLORREF(0), Some(&blend), ULW_ALPHA);
    SelectObject(dc, old);
    let _ = DeleteObject(bmp);
    let _ = DeleteDC(dc);
}

fn index(hwnd: HWND) -> Option<usize> { S.lock().unwrap().w.iter().position(|w| w.hwnd == hwnd.0 as isize) }

unsafe fn menu(hwnd: HWND, i: usize) {
    let Ok(m) = CreatePopupMenu() else { return };
    let font = S.lock().unwrap().w[i].font;
    for (n, f) in FONTS.iter().enumerate() {
        let t: Vec<u16> = format!("Font: {}\0", f.0).encode_utf16().collect();
        let _ = AppendMenuW(m, if n == font { MF_CHECKED } else { MF_STRING }, 100 + n, PCWSTR(t.as_ptr()));
    }
    let _ = AppendMenuW(m, MF_SEPARATOR, 0, None);
    let _ = AppendMenuW(m, MF_STRING, 200, w!("Remove widget"));
    let mut p = POINT::default();
    let _ = GetCursorPos(&mut p);
    let _ = SetForegroundWindow(hwnd);
    let c = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, p.x, p.y, 0, hwnd, None).0 as usize;
    let _ = DestroyMenu(m);
    if (100..100 + FONTS.len()).contains(&c) {
        S.lock().unwrap().w[i].font = c - 100;
        save();
    } else if c == 200 {
        remove(i);
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let k = scale();
    match msg {
        // drag from anywhere except the music buttons
        WM_NCHITTEST => {
            let mut r = RECT::default();
            let _ = GetWindowRect(hwnd, &mut r);
            let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32 - r.top;
            if index(hwnd) == Some(1) && y > (78.0 * k) as i32 { LRESULT(HTCLIENT as isize) } else { LRESULT(HTCAPTION as isize) }
        }
        WM_LBUTTONUP => {
            let x = (lp.0 & 0xFFFF) as i16 as f32 / k;
            let y = ((lp.0 >> 16) & 0xFFFF) as i16 as f32 / k;
            if index(hwnd) != Some(1) || y < 78.0 {
                return LRESULT(0);
            }
            let key: u8 = if x < 120.0 { 0xB1 } else if x > 200.0 { 0xB0 } else { 0xB3 };
            keybd_event(key, 0, KEYBD_EVENT_FLAGS(0), 0);
            keybd_event(key, 0, KEYEVENTF_KEYUP, 0);
            LRESULT(0)
        }
        WM_NCRBUTTONDOWN | WM_RBUTTONUP => {
            if let Some(i) = index(hwnd) {
                menu(hwnd, i);
            }
            LRESULT(0)
        }
        WM_ENTERSIZEMOVE => {
            show_grid(hwnd);
            LRESULT(0)
        }
        WM_MOVING => {
            let r = &mut *(lp.0 as *mut RECT);
            let (wd, ht) = (r.right - r.left, r.bottom - r.top);
            r.left = snap(r.left, wd, GetSystemMetrics(SM_CXSCREEN));
            r.top = snap(r.top, ht, GetSystemMetrics(SM_CYSCREEN));
            (r.right, r.bottom) = (r.left + wd, r.top + ht);
            LRESULT(1)
        }
        WM_EXITSIZEMOVE => {
            hide_grid();
            if let Some(i) = index(hwnd) {
                let mut r = RECT::default();
                let _ = GetWindowRect(hwnd, &mut r);
                // main display only
                let x = r.left.clamp(0, (GetSystemMetrics(SM_CXSCREEN) - (r.right - r.left)).max(0));
                let y = r.top.clamp(0, (GetSystemMetrics(SM_CYSCREEN) - (r.bottom - r.top)).max(0));
                let _ = SetWindowPos(hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
                settle(hwnd);
                { let mut s = S.lock().unwrap(); s.w[i].x = x; s.w[i].y = y; }
                save();
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
