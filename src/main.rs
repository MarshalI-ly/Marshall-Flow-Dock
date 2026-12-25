// Marshall Flow v0.4 - Rust + Direct3D 11 "liquid glass" dock for Windows 11
// Pipeline: DirectComposition swap chain (per-pixel alpha) + Desktop Duplication backdrop
// + one HLSL pass for the glass (refraction, dispersion, frost, tint, specular rim)
// + one textured quad per icon.  No WebView, no GDI painting.
#![windows_subsystem = "windows"]

mod widgets;

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender, Receiver};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering::Relaxed};
use windows::Win32::Media::Audio::{eMultimedia, eRender, IMMDeviceEnumerator, MMDeviceEnumerator};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
use std::time::{Duration, Instant};

use windows::core::{s, w, Interface, Result, PCSTR, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D::Fxc::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Diagnostics::Debug::{AddVectoredExceptionHandler, EXCEPTION_POINTERS};
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{SendInput, SetFocus, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_UNICODE, VIRTUAL_KEY};
use windows::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETWORKAREA, SPI_SETWORKAREA, SPIF_SENDCHANGE, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED};
use windows::Win32::System::Power::*;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSessionManager as SessionMgr,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as PlayStatus,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Controls::{IImageList, WM_MOUSELEAVE};
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{keybd_event, KEYEVENTF_KEYUP, KEYBD_EVENT_FLAGS};
use windows::Win32::UI::WindowsAndMessaging::*;
// ---------------------------------------------------------------- layout constants (96 dpi px)
const ICON: f32 = 34.0;
const GAP: f32 = 4.0;
const PAD: f32 = 14.0;
const BODY_H: f32 = 64.0;
const MARGIN_BOTTOM: f32 = 10.0;
const HEAD: f32 = 36.0; // headroom above the dock for the hover pop
const MARGIN_X: f32 = 24.0;
const WIN_H: f32 = BODY_H + MARGIN_BOTTOM + HEAD;
const MAX_SCALE: f32 = 1.45;
const SIGMA: f32 = 50.0;
const MAX_ITEMS: usize = 96;
const PUCK: f32 = 48.0;
const WM_ALTSPACE: u32 = WM_APP + 2;
const LW: f32 = 620.0;
const LHEAD: f32 = 66.0;
const LROW: f32 = 58.0;
const LROWS: usize = 5;
const LH: f32 = LHEAD + LROWS as f32 * LROW + 12.0;
const MENU_W: f32 = 250.0;
const WM_WINKEY: u32 = WM_APP + 1;
const RADIUS: f32 = 28.0;

const SEP_W: f32 = 17.0;
const SEARCH_W: f32 = 200.0;
const MEDIA_W: f32 = 200.0;
const CLOCK_W: f32 = 90.0;
const QS_W: f32 = 130.0;
const BELL_W: f32 = 40.0;
const DESK_W: f32 = 20.0;
const TRAY_W: f32 = 28.0; // the little ^ button for background apps
const TRAY_COLS: usize = 5;
const APPS_X: f32 = PAD + SEARCH_W + SEP_W; // where the app icons start inside the dock
const OFF: [f32; 4] = [-9999.0, 0.0, 1.0, 1.0]; // parking spot for widgets that moved to the top island

// top island (the notch that slides down)
const IW: f32 = 620.0; // expanded size (design px)
const IH: f32 = 340.0;
const PILL_W: f32 = 120.0; // collapsed size
const PILL_H: f32 = 30.0;
const IR: f32 = 26.0;
/// colour choices in Settings (first = no tint)
const TINTS: [(&str, u32); 10] = [
    ("None", 0xB4B4B4), ("Blue", 0x3B82F6), ("Purple", 0x8B5CF6), ("Pink", 0xEC4899), ("Red", 0xEF4444),
    ("Orange", 0xF97316), ("Yellow", 0xEAB308), ("Green", 0x22C55E), ("Teal", 0x14B8A6), ("Black", 0x020202),
];
/// "Black" tint (stored as 020202 so it can't be mistaken for "no tint"); makes the glass really black
const BLACK_TINT: u32 = 0x02_0202;
/// outline (glass rim) colours you can pick
const OUTLINES: [u32; 10] = [0xFFFFFF, 0x000000, 0x3B82F6, 0x8B5CF6, 0xEC4899, 0xEF4444, 0xF97316, 0xEAB308, 0x22C55E, 0x14B8A6];
static TEXT_BLACK: AtomicBool = AtomicBool::new(false);
static OUTLINE_ON: AtomicBool = AtomicBool::new(true);
static OUTLINE_COL: AtomicU32 = AtomicU32::new(0xFFFFFF);

/// text really drawn black? (never on the black glass, it would vanish)
fn text_black() -> bool {
    TEXT_BLACK.load(Relaxed) && (TINT.load(Relaxed) & 0xFF_FFFF) != BLACK_TINT
}

/// outline colour for the shader: rgb + on/off
fn user_rim() -> [f32; 4] {
    let c = OUTLINE_COL.load(Relaxed);
    [((c >> 16) & 255) as f32 / 255.0, ((c >> 8) & 255) as f32 / 255.0, (c & 255) as f32 / 255.0, if OUTLINE_ON.load(Relaxed) { 1.0 } else { 0.0 }]
}
/// 0 = no tint, otherwise 0x01RRGGBB
static TINT: AtomicU32 = AtomicU32::new(0);
static APP: AtomicIsize = AtomicIsize::new(0);
const TRAY_CW: f32 = 52.0; // one tray icon cell
const TRAY_CH: f32 = 50.0;
const TRAY_PW: f32 = 12.0 * 2.0 + TRAY_COLS as f32 * TRAY_CW;

const POPUP_W: f32 = 330.0;
const POPUP_H: f32 = 128.0;
const POPUP_GAP: f32 = 10.0;
const DEFAULT_REPO: &str = "MarshalI-ly/Marshall-Flow-Dock"; // GitHub "owner/repo" that /checkupd looks at (override with repo= in config.txt)

const PANEL_W: f32 = 560.0;
const PANEL_H: f32 = 424.0;
const COLS: usize = 6;
const TILES: usize = 24;

static UWP: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
static UWP_AT: Mutex<Option<Instant>> = Mutex::new(None);

/// Many apps have no Start Menu shortcut file, so also ask Windows for its own app list.
fn uwp_refresh() {
    std::thread::spawn(|| {
        let out = hidden_cmd(
            "WindowsPowerShell\\v1.0\\powershell.exe",
            &[
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "[Console]::OutputEncoding=[Text.Encoding]::UTF8; Get-StartApps | ForEach-Object { $_.Name + '|' + $_.AppID }",
            ],
        )
        .output();
        let Ok(o) = out else { return };
        let txt = String::from_utf8_lossy(&o.stdout).to_string();
        let mut v: Vec<(String, String)> = Vec::new();
        for line in txt.lines() {
            let Some((name, id)) = line.trim().rsplit_once('|') else { continue };
            let (name, id) = (name.trim(), id.trim());
            if name.is_empty() || id.starts_with("http") || name.to_lowercase().contains("uninstall") {
                continue;
            }
            v.push((name.to_string(), format!("shell:AppsFolder\\{id}")));
        }
        if let Ok(mut g) = UWP.lock() {
            *g = v;
        }
    });
}

fn uwp_apps() -> Vec<(String, String)> {
    let stale = match UWP_AT.lock() {
        Ok(mut g) => {
            let st = g.map_or(true, |t| t.elapsed() > Duration::from_secs(60));
            if st {
                *g = Some(Instant::now());
            }
            st
        }
        Err(_) => false,
    };
    if stale {
        uwp_refresh();
    }
    UWP.lock().map(|g| g.clone()).unwrap_or_default()
}

/// Tools and leftovers nobody browses for: left out of "All apps", still found by typing.
fn is_junk(name: &str) -> bool {
    let n = name.to_lowercase();
    const PARTS: &[&str] = &[
        "help", "readme", "read me", "documentation", "manual", "website", "release notes", "license", "setup", "installer",
        "check for", "about java", "configure java", "application verifier", "administrative tools", "windows tools",
        "recovery", "diagnostic", "debug", "odbc", "iscsi", "command prompt", "powershell", "developer",
    ];
    const EXACT: &[&str] = &[
        "character map", "component services", "computer management", "disk cleanup", "event viewer", "performance monitor",
        "print management", "registry editor", "resource monitor", "services", "steps recorder", "system configuration",
        "system information", "task scheduler", "defragment and optimize drives", "magnifier", "narrator", "on-screen keyboard",
        "speech recognition", "windows speech recognition", "math input panel", "windows fax and scan", "run",
    ];
    PARTS.iter().any(|w| n.contains(w)) || EXACT.contains(&n.as_str())
}

/// Start menu shortcuts + Store apps: (name, path), sorted by name.
fn scan_apps() -> Vec<(String, String)> {
    fn walk(d: &Path, out: &mut Vec<(String, String)>, deep: bool) {
        let Ok(rd) = std::fs::read_dir(d) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                if deep {
                    walk(&p, out, deep);
                }
                continue;
            }
            let ext = p.extension().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default();
            if ext != "lnk" && ext != "url" {
                continue;
            }
            let name = p.file_stem().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
            if !name.to_lowercase().contains("uninstall") {
                out.push((name, p.to_string_lossy().to_string()));
            }
        }
    }
    let mut v = Vec::new();
    for var in ["ProgramData", "APPDATA"] {
        if let Ok(r) = std::env::var(var) {
            walk(&Path::new(&r).join("Microsoft\\Windows\\Start Menu\\Programs"), &mut v, true);
        }
    }
    for var in ["PUBLIC", "USERPROFILE", "OneDrive"] {
        if let Ok(r) = std::env::var(var) {
            walk(&Path::new(&r).join("Desktop"), &mut v, false);
        }
    }
    v.extend(uwp_apps());
    v.sort_by_key(|a| a.0.to_lowercase());
    v.dedup_by_key(|a| a.0.to_lowercase());
    v
}

unsafe fn open_path(path: &str) {
    let wp = wide(path);
    ShellExecuteW(None, w!("open"), PCWSTR(wp.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
}

const TIMER_FRAME: usize = 1;
const TIMER_SLOW: usize = 2;

fn body_w_design(n: usize, div: bool) -> f32 {
    let mut apps = if n == 0 { 0.0 } else { n as f32 * ICON + (n as f32 - 1.0) * GAP };
    if div {
        apps += SEP_W - GAP;
    }
    // [M search][sep][apps ...][sep][^ background apps][time][show desktop]
    2.0 * PAD + apps + 2.0 * SEP_W + SEARCH_W + TRAY_W + CLOCK_W + DESK_W
}

fn win_w_px(n: usize, div: bool, ui: f32) -> i32 {
    ((body_w_design(n, div) + 2.0 * MARGIN_X) * ui).round() as i32
}

// ---------------------------------------------------------------- shader
const SHADER: &str = r#"
cbuffer CB : register(b0) {
    float4 rect;   // quad x,y,w,h in window px
    float4 win;    // window w,h
    float4 body;   // dock body x,y,w,h in window px
    float4 opts;   // radius, light(0/1), has_backdrop(0/1), mouse_x (or -1)
    float4 tint;   // custom colour rgb + strength (0 = none)
    float4 rimc;   // outline colour rgb + on/off
};
Texture2D tex : register(t0);
SamplerState smp : register(s0);

struct VSO { float4 pos : SV_Position; float2 uv : TEXCOORD0; };

VSO vs_main(uint id : SV_VertexID) {
    float2 c = float2(id & 1, id >> 1);
    float2 p = rect.xy + c * rect.zw;
    VSO o;
    o.pos = float4(p.x / win.x * 2.0 - 1.0, 1.0 - p.y / win.y * 2.0, 0.0, 1.0);
    o.uv = c;
    return o;
}

float4 ps_icon(VSO i) : SV_Target { return tex.Sample(smp, i.uv); }

float sdRound(float2 p, float2 hs, float r) {
    float2 q = abs(p) - hs + r;
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

// 12-tap spiral blur of the captured backdrop (frost)
float3 frost(float2 px, float radius) {
    float3 acc = 0;
    [unroll] for (int k = 0; k < 12; k++) {
        float a = k * 2.399963;
        float r = radius * sqrt((k + 0.5) / 12.0);
        float2 o = float2(cos(a), sin(a)) * r;
        acc += tex.SampleLevel(smp, (px + o) / win.xy, 0).rgb;
    }
    return acc / 12.0;
}


// soft translucent pill / separator / bar: opts = (radius, fill alpha, ring alpha, -)
float4 ps_pill(VSO i) : SV_Target {
    float2 p  = rect.xy + i.uv * rect.zw;
    float2 hs = rect.zw * 0.5;
    float  r  = min(opts.x, min(hs.x, hs.y));
    float  d  = sdRound(p - (rect.xy + hs), hs, r);
    float  cover = saturate(0.5 - d);
    float  ring  = (1.0 - smoothstep(0.0, 1.3, abs(d + 0.6))) * cover;
    // ring alpha above 0.95 = always white (used for the "selected" circles); otherwise the outline colour
    float3 rcol = opts.z > 0.95 ? float3(1.0, 1.0, 1.0) : rimc.rgb;
    float  ron  = opts.z > 0.95 ? 1.0 : rimc.a;
    float  f = cover * opts.y;
    float  g = ring * opts.z * ron;
    float  a = saturate(f + g);
    return float4(saturate(float3(f, f, f) + rcol * g), a);
}

float4 ps_glass(VSO i) : SV_Target {
    float2 p  = rect.xy + i.uv * rect.zw;
    float2 hs = body.zw * 0.5;
    float2 lp = p - (body.xy + hs);
    float  r  = opts.x;
    float  d  = sdRound(lp, hs, r);
    float  cover = saturate(0.5 - d);
    if (cover <= 0.0) return float4(0, 0, 0, 0);

    // outward normal from the SDF gradient
    float2 n = float2(
        sdRound(lp + float2(1, 0), hs, r) - sdRound(lp - float2(1, 0), hs, r),
        sdRound(lp + float2(0, 1), hs, r) - sdRound(lp - float2(0, 1), hs, r));
    n = normalize(n + 1e-5);

    // (2) refraction: strongest near the rim, fades to zero inside the bevel
    float depth = saturate(-d / 18.0);
    float bend  = pow(1.0 - depth, 3.0);
    float2 off  = -n * bend * 26.0;          // <- tweak: refraction strength
    float disp  = 0.14;                       // <- tweak: chromatic dispersion

    float3 col;
    if (opts.z > 1.5) {
        col = float3(0.16, 0.18, 0.24);
    } else if (opts.z > 0.5) {
        // (1)+(3) captured backdrop, frosted
        float fr = 7.0;                       // <- tweak: frost radius
        col.r = frost(p + off * (1.0 + disp), fr).r;
        col.g = frost(p + off,                fr).g;
        col.b = frost(p + off * (1.0 - disp), fr).b;
    } else {
        col = lerp(float3(0.12, 0.14, 0.20), float3(0.30, 0.34, 0.45), saturate(p.y / win.y));
    }

    // saturation lift (liquid glass feel)
    float lum = dot(col, float3(0.299, 0.587, 0.114));
    col = lerp(lum.xxx, col, 1.25);

    // tint: dark (default) or light
    if (opts.y > 0.5) {
        col = lerp(col, float3(1.0, 1.0, 1.0), 0.28) + 0.02;
    } else {
        col = lerp(col, float3(0.05, 0.06, 0.09), 0.30) + 0.03;
    }

    // user colour (Settings > Tint)
    if (tint.a > 0.85) {
        col = lerp(col, tint.rgb, tint.a);              // black glass
    } else {
        float gy = saturate(lp.y / hs.y * 0.5 + 0.5);   // 0 = top edge, 1 = bottom edge
        float3 tc;
        float ta;
        if (opts.y > 0.5) {
            // light glass: soft, light shades of the colour
            tc = lerp(tint.rgb, float3(1.0, 1.0, 1.0), 0.50 - 0.25 * gy);
            ta = tint.a * 1.1;
        } else {
            // dark glass: deep, dark shades of the colour (darker towards the bottom)
            tc = tint.rgb * (0.75 - 0.40 * gy);
            ta = tint.a * 1.6;
        }
        col = lerp(col, tc, saturate(ta));
    }

    // soft top sheen + hover glow that follows the mouse
    float vy = saturate(lp.y / hs.y * 0.5 + 0.5);
    col += (1.0 - vy) * 0.05;
    if (opts.w > -0.5) {
        float g = exp(-pow((p.x - opts.w) / 90.0, 2.0)) * 0.07;
        col += g * (1.0 - vy * 0.6);
    }

    // (4) crisp specular rim, lit from the top-left
    float2 L = normalize(float2(-0.5, -1.0));
    float rim  = 1.0 - smoothstep(0.0, 2.2, -d);
    float dirl = saturate(dot(n, L));
    float back = saturate(dot(n, -L));
    float rw = rim * (0.20 + 0.75 * dirl + 0.25 * back) + (1.0 - smoothstep(0.0, 1.2, abs(d + 0.6))) * 0.10;   // rim + hairline
    col = lerp(col, rimc.rgb, saturate(rw) * rimc.a);

    float a = cover;
    if (opts.z > 1.5) a *= saturate((opts.y > 0.5 ? 0.45 : 0.38) + rw * 0.6 + tint.a * 0.3);
    return float4(saturate(col) * a, a);
}
"#;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CB {
    rect: [f32; 4],
    win: [f32; 4],
    body: [f32; 4],
    opts: [f32; 4],
    tint: [f32; 4],
    rimc: [f32; 4],
}
// ---------------------------------------------------------------- helpers
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn msgbox(text: &str) {
    let t = wide(text);
    MessageBoxW(None, PCWSTR(t.as_ptr()), w!("Marshall Flow"), MB_OK | MB_ICONERROR);
}

fn data_dir() -> PathBuf {
    let mut p = PathBuf::from(std::env::var("APPDATA").unwrap_or_else(|_| ".".into()));
    p.push("MarshallFlow");
    let _ = std::fs::create_dir_all(&p);
    p
}

fn load_pinned() -> Vec<String> {
    let f = data_dir().join("pinned.txt");
    if !f.exists() {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        let mut d = vec![
            format!("{root}\\explorer.exe"),
            format!("{root}\\System32\\notepad.exe"),
            format!("{root}\\System32\\calc.exe"),
        ];
        for ff in [
            "C:\\Program Files\\Mozilla Firefox\\firefox.exe",
            "C:\\Program Files (x86)\\Mozilla Firefox\\firefox.exe",
        ] {
            if Path::new(ff).exists() {
                d.insert(1, ff.to_string());
                break;
            }
        }
        let _ = std::fs::write(&f, d.join("\r\n"));
    }
    std::fs::read_to_string(&f)
        .unwrap_or_default()
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

fn save_pinned(v: &[String]) {
    let _ = std::fs::write(data_dir().join("pinned.txt"), v.join("\r\n"));
}

fn load_repo() -> String {
    let s = std::fs::read_to_string(data_dir().join("config.txt")).unwrap_or_default();
    for l in s.lines() {
        if let Some(r) = l.trim().strip_prefix("repo=") {
            if r.contains('/') && !r.contains(' ') {
                return r.trim().to_string();
            }
        }
    }
    DEFAULT_REPO.to_string()
}

fn load_cfg() -> (bool, bool, bool) {
    // (light glass, auto-hide dock, hide the Windows taskbar)
    let s = std::fs::read_to_string(data_dir().join("config.txt")).unwrap_or_default();
    (s.contains("glass=light"), !s.contains("autohide=0"), !s.contains("hidetaskbar=0"))
}

fn save_cfg(light: bool, autohide: bool, hide_tb: bool) {
    let _ = std::fs::write(
        data_dir().join("config.txt"),
        format!(
            "glass={}\r\nautohide={}\r\nhidetaskbar={}\r\ntint={:06X}\r\ntext={}\r\noutline={}\r\nrepo={}\r\n",
            if light { "light" } else { "dark" },
            if autohide { 1 } else { 0 },
            if hide_tb { 1 } else { 0 },
            TINT.load(Relaxed) & 0xFF_FFFF,
            if TEXT_BLACK.load(Relaxed) { "black" } else { "white" },
            if OUTLINE_ON.load(Relaxed) { format!("{:06X}", OUTLINE_COL.load(Relaxed) & 0xFF_FFFF) } else { "off".to_string() },
            load_repo()
        ),
    );
}

/// saved tint colour (0 = none)
fn load_tint() -> u32 {
    let s = std::fs::read_to_string(data_dir().join("config.txt")).unwrap_or_default();
    for l in s.lines() {
        if let Some(h) = l.trim().strip_prefix("tint=") {
            if let Ok(v) = u32::from_str_radix(h.trim(), 16) {
                if v != 0 {
                    return v | 0x0100_0000;
                }
            }
        }
    }
    0
}

/// text colour + outline from config.txt: (text is black, outline on, outline colour)
fn load_look() -> (bool, bool, u32) {
    let s = std::fs::read_to_string(data_dir().join("config.txt")).unwrap_or_default();
    let (mut black, mut on, mut col) = (false, true, 0xFFFFFFu32);
    for l in s.lines() {
        let l = l.trim();
        if let Some(v) = l.strip_prefix("text=") {
            black = v.trim() == "black";
        } else if let Some(v) = l.strip_prefix("outline=") {
            if v.trim() == "off" {
                on = false;
            } else if let Ok(c) = u32::from_str_radix(v.trim(), 16) {
                col = c & 0xFF_FFFF;
            }
        }
    }
    (black, on, col)
}

/// glass colour for the shader: rgb + strength (strength 0 = untouched)
fn user_tint() -> [f32; 4] {
    let t = TINT.load(Relaxed);
    if t == 0 {
        return [0.0; 4];
    }
    if t & 0xFF_FFFF == BLACK_TINT {
        return [0.0, 0.0, 0.0, 0.92];
    }
    [((t >> 16) & 255) as f32 / 255.0, ((t >> 8) & 255) as f32 / 255.0, (t & 255) as f32 / 255.0, 0.38]
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

unsafe fn class_name(h: HWND) -> String {
    let mut b = [0u16; 64];
    let n = GetClassNameW(h, &mut b);
    String::from_utf16_lossy(&b[..n.max(0) as usize])
}

unsafe fn set_taskbar(show: bool) {
    let cmd = if show { SW_SHOW } else { SW_HIDE };
    if let Ok(h) = FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()) {
        let mut bar = APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: h, ..Default::default() };
        let now = SHAppBarMessage(ABM_GETSTATE, &mut bar) as u32;
        let saved = data_dir().join("taskbar.txt");
        if !show && now & ABS_AUTOHIDE == 0 {
            let _ = std::fs::write(&saved, now.to_string());
            bar.lParam = LPARAM((now | ABS_AUTOHIDE) as isize);
            SHAppBarMessage(ABM_SETSTATE, &mut bar);
        } else if show {
            if let Some(old) = std::fs::read_to_string(&saved).ok().and_then(|t| t.trim().parse::<u32>().ok()) {
                bar.lParam = LPARAM(old as isize);
                SHAppBarMessage(ABM_SETSTATE, &mut bar);
                let _ = std::fs::remove_file(&saved);
            }
        }
    }
    for cls in [w!("Shell_TrayWnd"), w!("Shell_SecondaryTrayWnd")] {
        if let Ok(h) = FindWindowW(cls, PCWSTR::null()) {
            let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
            let ghost = WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0;
            if show {
                let _ = SetLayeredWindowAttributes(h, COLORREF(0), 255, LWA_ALPHA);
                SetWindowLongW(h, GWL_EXSTYLE, (ex & !WS_EX_TRANSPARENT.0) as i32);
            } else {
                SetWindowLongW(h, GWL_EXSTYLE, (ex | ghost) as i32);
                let _ = SetLayeredWindowAttributes(h, COLORREF(0), 0, LWA_ALPHA);
            }
            let _ = ShowWindow(h, cmd);
        }
    }
}
unsafe fn taskbar_visible() -> bool {
    FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()).map(|h| IsWindowVisible(h).as_bool()).unwrap_or(false)
}

fn workarea_file() -> PathBuf {
    data_dir().join("workarea.txt")
}

/// Hiding the taskbar leaves an empty strip where maximized windows stop. Give that space back.
unsafe fn set_work_area(wa: RECT) {
    if !workarea_file().exists() {
        let mut cur = RECT::default();
        if SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut cur as *mut RECT as *mut c_void), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)).is_ok() {
            let _ = std::fs::write(workarea_file(), format!("{} {} {} {}", cur.left, cur.top, cur.right, cur.bottom));
        }
    }
    let mut r = wa;
    let _ = SystemParametersInfoW(SPI_SETWORKAREA, 0, Some(&mut r as *mut RECT as *mut c_void), SPIF_SENDCHANGE);
}

unsafe fn restore_work_area() {
    if let Ok(t) = std::fs::read_to_string(workarea_file()) {
        let v: Vec<i32> = t.split_whitespace().filter_map(|x| x.parse().ok()).collect();
        if v.len() == 4 {
            let mut r = RECT { left: v[0], top: v[1], right: v[2], bottom: v[3] };
            let _ = SystemParametersInfoW(SPI_SETWORKAREA, 0, Some(&mut r as *mut RECT as *mut c_void), SPIF_SENDCHANGE);
        }
        let _ = std::fs::remove_file(workarea_file());
    }
}

unsafe fn autostart_enabled() -> bool {
    let mut k = HKEY::default();
    if RegOpenKeyExW(HKEY_CURRENT_USER, w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run"), 0, KEY_READ, &mut k).is_err() {
        return false;
    }
    let ok = RegQueryValueExW(k, w!("MarshallFlow"), None, None, None, None).is_ok();
    let _ = RegCloseKey(k);
    ok
}

unsafe fn set_autostart(on: bool) {
    let mut k = HKEY::default();
    if RegOpenKeyExW(HKEY_CURRENT_USER, w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run"), 0, KEY_SET_VALUE, &mut k).is_err() {
        return;
    }
    if on {
        if let Ok(exe) = std::env::current_exe() {
            let v = wide(&format!("\"{}\"", exe.display()));
            let bytes = std::slice::from_raw_parts(v.as_ptr() as *const u8, v.len() * 2);
            let _ = RegSetValueExW(k, w!("MarshallFlow"), 0, REG_SZ, Some(bytes));
        }
    } else {
        let _ = RegDeleteValueW(k, w!("MarshallFlow"));
    }
    let _ = RegCloseKey(k);
}

// ---------------------------------------------------------------- running apps
unsafe extern "system" fn enum_cb(h: HWND, lp: LPARAM) -> BOOL {
    let v = &mut *(lp.0 as *mut Vec<HWND>);
    if !IsWindowVisible(h).as_bool() {
        return BOOL(1);
    }
    if let Ok(o) = GetWindow(h, GW_OWNER) {
        if !o.0.is_null() {
            return BOOL(1);
        }
    }
    if GetWindowTextLengthW(h) == 0 {
        return BOOL(1);
    }
    let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
    if ex & WS_EX_TOOLWINDOW.0 != 0 {
        return BOOL(1);
    }
    let mut cloaked = 0u32;
    let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut c_void, 4);
    if cloaked != 0 {
        return BOOL(1);
    }
    v.push(h);
    BOOL(1)
}

unsafe fn exe_of(h: HWND) -> Option<(String, u32)> {
    let mut pid = 0u32;
    GetWindowThreadProcessId(h, Some(&mut pid));
    if pid == 0 {
        return None;
    }
    let ph = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
    let mut buf = [0u16; 520];
    let mut len = buf.len() as u32;
    let r = QueryFullProcessImageNameW(ph, PROCESS_NAME_FORMAT(0), PWSTR(buf.as_mut_ptr()), &mut len);
    let _ = CloseHandle(ph);
    r.ok()?;
    Some((String::from_utf16_lossy(&buf[..len as usize]), pid))
}

/// (exe path, window) for each visible top-level app window, first window per exe.
unsafe fn enum_running() -> Vec<(String, HWND)> {
    let mut wins: Vec<HWND> = Vec::new();
    let _ = EnumWindows(Some(enum_cb), LPARAM(&mut wins as *mut Vec<HWND> as isize));
    let me = GetCurrentProcessId();
    let mut out: Vec<(String, HWND)> = Vec::new();
    for h in wins {
        let cls = class_name(h);
        if matches!(cls.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd") {
            continue;
        }
        let Some((path, pid)) = exe_of(h) else { continue };
        if pid == me {
            continue;
        }
        let low = path.to_lowercase();
        if low.ends_with("applicationframehost.exe") || low.ends_with("textinputhost.exe") {
            continue;
        }
        if !out.iter().any(|(p, _)| p.to_lowercase() == low) {
            out.push((path, h));
        }
    }
    out
}
// ---------------------------------------------------------------- icons
unsafe fn icon_pixels(hicon: HICON) -> Option<(u32, u32, Vec<u8>)> {
    let mut ii = ICONINFO::default();
    GetIconInfo(hicon, &mut ii).ok()?;
    let result = (|| {
        if ii.hbmColor.is_invalid() {
            return None;
        }
        let mut bm = BITMAP::default();
        if GetObjectW(
            HGDIOBJ(ii.hbmColor.0),
            size_of::<BITMAP>() as i32,
            Some(&mut bm as *mut BITMAP as *mut c_void),
        ) == 0
        {
            return None;
        }
        let (wd, ht) = (bm.bmWidth, bm.bmHeight);
        if wd <= 0 || ht <= 0 {
            return None;
        }
        let hdc = GetDC(None);
        let mut bi = BITMAPINFO::default();
        bi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: wd,
            biHeight: -ht,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        let mut px = vec![0u8; (wd * ht * 4) as usize];
        let n = GetDIBits(hdc, ii.hbmColor, 0, ht as u32, Some(px.as_mut_ptr() as *mut c_void), &mut bi, DIB_RGB_COLORS);
        if n == 0 {
            ReleaseDC(None, hdc);
            return None;
        }
        if px.chunks(4).all(|p| p[3] == 0) {
            // icon without alpha: derive alpha from the AND mask
            let mut mk = vec![0u8; (wd * ht * 4) as usize];
            let mut bi2 = bi;
            let ok = !ii.hbmMask.is_invalid()
                && GetDIBits(hdc, ii.hbmMask, 0, ht as u32, Some(mk.as_mut_ptr() as *mut c_void), &mut bi2, DIB_RGB_COLORS) != 0;
            for i in 0..(wd * ht) as usize {
                px[i * 4 + 3] = if !ok || mk[i * 4] == 0 { 255 } else { 0 };
            }
        }
        ReleaseDC(None, hdc);
        for p in px.chunks_mut(4) {
            let a = p[3] as u32;
            p[0] = ((p[0] as u32 * a + 127) / 255) as u8;
            p[1] = ((p[1] as u32 * a + 127) / 255) as u8;
            p[2] = ((p[2] as u32 * a + 127) / 255) as u8;
        }
        Some((wd as u32, ht as u32, px))
    })();
    let _ = DeleteObject(HGDIOBJ(ii.hbmColor.0));
    let _ = DeleteObject(HGDIOBJ(ii.hbmMask.0));
    result
}

#[link(name = "shell32")]
extern "system" {
    fn SHParseDisplayName(name: PCWSTR, bc: *mut c_void, pidl: *mut *mut c_void, attrs: u32, out: *mut u32) -> i32;
}

/// Store apps (WhatsApp) run from a WindowsApps folder whose exe has no icon; their icon lives under an app id.
fn store_id(path: &str) -> Option<String> {
    let rest = &path[path.to_lowercase().find("\\windowsapps\\")? + "\\windowsapps\\".len()..];
    // folder name: Name_Version_Arch__Publisher
    let parts: Vec<&str> = rest.split('\\').next()?.split('_').collect();
    if parts.len() < 2 {
        return None;
    }
    let family = format!("shell:AppsFolder\\{}_{}!", parts[0], parts[parts.len() - 1]);
    let listed = uwp_apps().into_iter().map(|a| a.1).find(|id| id.starts_with(&family));
    Some(listed.unwrap_or(family + "App"))
}

unsafe fn load_icon_pixels(path: &str) -> Option<(u32, u32, Vec<u8>)> {
    if let Some(px) = store_id(path).and_then(|id| load_icon_pixels(&id)) {
        return Some(px);
    }
    let wp = wide(path);
    let mut sfi = SHFILEINFOW::default();
    let r = if path.starts_with("shell:") {
        // Store apps: no file on disk, so go through a shell item id
        let mut pidl: *mut c_void = std::ptr::null_mut();
        let hr = SHParseDisplayName(PCWSTR(wp.as_ptr()), std::ptr::null_mut(), &mut pidl, 0, std::ptr::null_mut());
        if hr < 0 || pidl.is_null() {
            return None;
        }
        let r = SHGetFileInfoW(
            PCWSTR(pidl as *const u16),
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut sfi),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_SYSICONINDEX | SHGFI_PIDL,
        );
        windows::Win32::System::Com::CoTaskMemFree(Some(pidl as *const c_void));
        r
    } else {
        SHGetFileInfoW(
            PCWSTR(wp.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut sfi),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_SYSICONINDEX,
        )
    };
    if r == 0 {
        return None;
    }
    let il: IImageList = SHGetImageList(2).ok()?; // SHIL_EXTRALARGE = 48 px
    let hicon = il.GetIcon(sfi.iIcon, 1).ok()?; // ILD_TRANSPARENT
    let px = icon_pixels(hicon);
    let _ = DestroyIcon(hicon);
    px
}

unsafe fn make_icon_srv(dev: &ID3D11Device, path: &str) -> Option<ID3D11ShaderResourceView> {
    let (wd, ht, px) = load_icon_pixels(path).unwrap_or_else(|| (48, 48, vec![140u8; 48 * 48 * 4]));
    srv_from_pixels(dev, wd, ht, &px)
}

unsafe fn srv_from_pixels(dev: &ID3D11Device, wd: u32, ht: u32, px: &[u8]) -> Option<ID3D11ShaderResourceView> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: wd,
        Height: ht,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_IMMUTABLE,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        ..Default::default()
    };
    let init = D3D11_SUBRESOURCE_DATA { pSysMem: px.as_ptr() as *const c_void, SysMemPitch: wd * 4, SysMemSlicePitch: 0 };
    let mut tex: Option<ID3D11Texture2D> = None;
    dev.CreateTexture2D(&desc, Some(&init), Some(&mut tex)).ok()?;
    let tex = tex?;
    let mut srv: Option<ID3D11ShaderResourceView> = None;
    dev.CreateShaderResourceView(&tex, None, Some(&mut srv)).ok()?;
    srv
}
// ---------------------------------------------------------------- text / logo textures
unsafe fn text_tex(dev: &ID3D11Device, w: i32, h: i32, draw: &dyn Fn(HDC)) -> Option<ID3D11ShaderResourceView> {
    text_tex_c(dev, w, h, draw, text_black())
}

unsafe fn text_tex_c(dev: &ID3D11Device, w: i32, h: i32, draw: &dyn Fn(HDC), black: bool) -> Option<ID3D11ShaderResourceView> {
    if w <= 0 || h <= 0 {
        return None;
    }
    let hdc = CreateCompatibleDC(None);
    let mut bi = BITMAPINFO::default();
    bi.bmiHeader = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w,
        biHeight: -h,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        ..Default::default()
    };
    let mut bits: *mut c_void = std::ptr::null_mut();
    let bmp = CreateDIBSection(hdc, &bi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
    let old = SelectObject(hdc, HGDIOBJ(bmp.0));
    SetBkMode(hdc, TRANSPARENT);
    draw(hdc);
    let _ = GdiFlush();
    let px = std::slice::from_raw_parts_mut(bits as *mut u8, (w * h * 4) as usize);
    // white-on-black GDI drawing -> premultiplied white with alpha = brightness
    for p in px.chunks_mut(4) {
        let a = p[0].max(p[1]).max(p[2]);
        let c = if black { 0 } else { a };
        p[0] = c;
        p[1] = c;
        p[2] = c;
        p[3] = a;
    }
    let out = srv_from_pixels(dev, w as u32, h as u32, px);
    SelectObject(hdc, old);
    let _ = DeleteObject(HGDIOBJ(bmp.0));
    let _ = DeleteDC(hdc);
    out
}

unsafe fn dt(hdc: HDC, text: &str, face: PCWSTR, height: i32, weight: i32, gray: u8, mut r: RECT, flags: DRAW_TEXT_FORMAT) {
    let f = CreateFontW(
        height, 0, 0, 0, weight, 0, 0, 0,
        DEFAULT_CHARSET.0 as u32, OUT_DEFAULT_PRECIS.0 as u32, CLIP_DEFAULT_PRECIS.0 as u32, ANTIALIASED_QUALITY.0 as u32, 0, face,
    );
    let old = SelectObject(hdc, HGDIOBJ(f.0));
    SetTextColor(hdc, COLORREF((gray as u32) * 0x0001_0101));
    let mut t: Vec<u16> = text.encode_utf16().collect();
    if !t.is_empty() {
        t.extend_from_slice(&[0, 0, 0, 0, 0, 0]); // slack so GDI never reads/writes past the buffer
        let n = t.len() - 6;
        DrawTextW(hdc, &mut t[..n], &mut r, flags);
    }
    SelectObject(hdc, old);
    let _ = DeleteObject(HGDIOBJ(f.0));
}

fn clock_strings() -> (String, String) {
    let t = unsafe { GetLocalTime() };
    (format!("{:02}:{:02}", t.wHour, t.wMinute), format!("{:02}/{:02}/{}", t.wDay, t.wMonth, t.wYear))
}

/// (battery percent if a battery exists, plugged in)
fn battery() -> Option<(u32, bool)> {
    let mut sp = SYSTEM_POWER_STATUS::default();
    unsafe {
        if GetSystemPowerStatus(&mut sp).is_err() || sp.BatteryFlag == 128 || sp.BatteryLifePercent > 100 {
            return None;
        }
    }
    Some((sp.BatteryLifePercent as u32, sp.ACLineStatus == 1))
}

fn battery_glyph() -> Option<String> {
    let (pct, plug) = battery()?;
    let idx = (pct / 10).min(10);
    let code = if plug {
        if idx >= 10 { 0xE83E } else { 0xE85A + idx }
    } else if idx >= 10 {
        0xE83F
    } else {
        0xE850 + idx
    };
    char::from_u32(code).map(|c| c.to_string())
}

// the M logo, traced from the logo image (1024 x 1024 space), rasterised once at startup
const M_PTS: [(f32, f32); 124] = [(847.0, 91.0), (843.0, 93.0), (824.0, 123.0), (796.0, 159.0), (743.0, 212.0), (715.0, 234.0), (675.0, 260.0), (642.0, 277.0), (616.0, 287.0), (618.0, 290.0), (653.0, 292.0), (668.0, 298.0), (676.0, 305.0), (680.0, 313.0), (679.0, 329.0), (664.0, 360.0), (528.0, 582.0), (522.0, 577.0), (442.0, 425.0), (383.0, 308.0), (365.0, 267.0), (353.0, 219.0), (353.0, 183.0), (358.0, 152.0), (365.0, 127.0), (364.0, 121.0), (328.0, 169.0), (298.0, 199.0), (259.0, 229.0), (201.0, 261.0), (157.0, 277.0), (127.0, 285.0), (131.0, 288.0), (161.0, 291.0), (186.0, 298.0), (203.0, 307.0), (214.0, 317.0), (225.0, 335.0), (230.0, 352.0), (236.0, 410.0), (238.0, 591.0), (231.0, 660.0), (222.0, 682.0), (204.0, 702.0), (182.0, 715.0), (154.0, 723.0), (156.0, 727.0), (172.0, 730.0), (195.0, 740.0), (210.0, 754.0), (218.0, 772.0), (219.0, 797.0), (214.0, 820.0), (204.0, 847.0), (185.0, 884.0), (156.0, 928.0), (155.0, 934.0), (166.0, 926.0), (224.0, 866.0), (300.0, 772.0), (325.0, 746.0), (340.0, 735.0), (366.0, 725.0), (365.0, 722.0), (345.0, 715.0), (321.0, 700.0), (305.0, 682.0), (295.0, 658.0), (291.0, 623.0), (291.0, 509.0), (296.0, 404.0), (299.0, 400.0), (361.0, 496.0), (438.0, 631.0), (476.0, 714.0), (487.0, 747.0), (499.0, 797.0), (504.0, 808.0), (507.0, 805.0), (515.0, 755.0), (524.0, 721.0), (540.0, 677.0), (557.0, 639.0), (591.0, 573.0), (636.0, 494.0), (690.0, 404.0), (694.0, 400.0), (696.0, 402.0), (703.0, 471.0), (706.0, 547.0), (706.0, 600.0), (702.0, 658.0), (697.0, 677.0), (688.0, 694.0), (671.0, 710.0), (657.0, 717.0), (639.0, 722.0), (638.0, 725.0), (664.0, 733.0), (689.0, 747.0), (714.0, 770.0), (726.0, 786.0), (738.0, 808.0), (748.0, 835.0), (757.0, 873.0), (764.0, 924.0), (767.0, 923.0), (774.0, 880.0), (783.0, 844.0), (795.0, 812.0), (808.0, 788.0), (821.0, 770.0), (845.0, 747.0), (869.0, 733.0), (895.0, 725.0), (896.0, 723.0), (857.0, 708.0), (845.0, 700.0), (830.0, 685.0), (818.0, 660.0), (811.0, 616.0), (809.0, 372.0), (812.0, 258.0), (823.0, 176.0)];


fn raster_m(size: usize) -> Vec<u8> {
    const SS: usize = 4;
    let (mut minx, mut maxx, mut miny, mut maxy) = (f32::MAX, f32::MIN, f32::MAX, f32::MIN);
    for &(x, y) in M_PTS.iter() {
        minx = minx.min(x);
        maxx = maxx.max(x);
        miny = miny.min(y);
        maxy = maxy.max(y);
    }
    let span = (maxx - minx).max(maxy - miny);
    let scale = size as f32 / span;
    let ox = (minx + maxx) / 2.0 - span / 2.0;
    let oy = (miny + maxy) / 2.0 - span / 2.0;
    let n = M_PTS.len();
    let mut acc = vec![0u32; size * size];
    let mut xs: Vec<f32> = Vec::new();
    for sy in 0..size * SS {
        let ys = (sy as f32 + 0.5) / (SS as f32 * scale) + oy;
        xs.clear();
        for i in 0..n {
            let (x0, y0) = M_PTS[i];
            let (x1, y1) = M_PTS[(i + 1) % n];
            if (y0 <= ys) != (y1 <= ys) {
                xs.push(x0 + (ys - y0) / (y1 - y0) * (x1 - x0));
            }
        }
        xs.sort_by(|a, b| a.partial_cmp(b).unwrap());
        for pair in xs.chunks(2) {
            if pair.len() < 2 {
                break;
            }
            let a = (((pair[0] - ox) * scale * SS as f32) - 0.5).ceil().max(0.0) as usize;
            let b = (((pair[1] - ox) * scale * SS as f32) - 0.5).floor();
            if b < 0.0 {
                continue;
            }
            let b = (b as usize).min(size * SS - 1);
            for sx in a..=b {
                acc[(sy / SS) * size + sx / SS] += 1;
            }
        }
    }
    let mut px = vec![0u8; size * size * 4];
    for i in 0..size * size {
        let a = ((acc[i] * 255) / (SS * SS) as u32).min(255) as u8;
        px[i * 4..i * 4 + 4].copy_from_slice(&[a, a, a, a]);
    }
    px
}

// the "Marshall" wordmark in blackletter (256 x 97, 8-bit alpha, base64)
const MARSHALL_W: usize = 256;
const MARSHALL_H: usize = 97;
const MARSHALL_B64: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAQECAAEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAgJbCgACAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAQEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAwBGiwAEAgEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAEBAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAQAvVkABQEBAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAR8gAAEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAMATPAYAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAgCILQACAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAECBti/AAIBAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAwE0xAYBAgAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAEAGP/egAGAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAwEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAICAQAAAAAAAAAAAAAAAAAAAAECAAAAAAAAAAAAAAAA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AAAAAAUAcv/6//73/Pz8/f////z/gwAEAQEDAgEBAgEBBAQAADzM//r8/P7+/f34//+5VBUAAAACHgIBBQBl/f37/Pz9+f+5BAYDuf/4/Pz5/9UOAgIAAAMFAwAGdvj//P/9/fz8+v7////////74BIAAwUAf//6/f39/P7uIwAHADLk//r9/v/9+v+OAAEDAQEBAAAAAAMFAAA3vf/5+v39/v/++v//w10VAAAAABgBAAAAAQC8//z////9/8QAAAAAAAAAAwCL//r9/f79/98SAAEAAAAAAAAAAAAAAAADAFn/+/z/5Hv+/fv8/Pz8/fz98ysAAgEBAAAAAAAAAAAAAAEBDNn++f7Eof/7///////7/4QABAEBAQECAwMGAwAAHZH4//r9/v39/f39/Pn5///ltI6V0KUBBQBo/vr7/vz8/f3+9ywAh//6/P39/Pr/mQADAAMCAABAxP/4+/v9/v39/v/8/Pr6/Pr1/38AAwAEAH3//P39//7/8CQCADno//n9/f39/f32/5MCAAQAAAAAAwIAABiD8//4+v7//f39/f379///5LaRicqpAgEAAAEAvP/8/////P/FAAABAAAAAAMAi//6/f3+/f/fEQABAAAAAAAAAAAAAAAAAwBU//v8/+sduv/4/P39/v//+v+DAAQBAQAAAAAAAAAAAAADAF///fr/W3P/+f3+////+/+EAAQBAQEBAgMEAAAzjuf/////+vz9/fz8/fz7/Pn7/////+IhAAB7/vf5/P3+/v39+/9KSv74+/z9/fz8+v9wAAIAADSl///6+Pv/+Pr+/v39/f39/fz6/eMVAQIABAB8//z9/f/+//MpAELt/Pb9/f39/f39+/n/sR4AAAAAAAAALYfh//////r9/f39/f39/Pv5+v/////sLAACAAABALz//P////z/xQAAAQAAAAADAIv/+v39/f3/3xEAAQAAAAAAAAAAAAAAAAMAS//8+//oC0T+9/v9/f7///v/2Q0AAQAAAAAAAAAAAAAAAQbK//v+5AZz//r9/v////v/gwAEAQEBAQECBWu+9P/7/7N45v/++vz9/f38/P3+/vv59vY/AAKP////+fz8/v39/fz+ruH69fr+/f39/Pz6/18HYLP5//35/95Nx//8+vv8/f39/f39+P91AAQAAAMAe//7/v7//v/0F0zv9/38+/39/f3+/v7++//kdAgBAgBXuPL/+v+9euH///r8/f39/f39/f38+vj6TgADAAAAAQC7//z////8/8QAAQEAAAAAAwCL//r9/f39/94QAAEAAAAAAAAAAAAAAAADAEj//Pv/3BACt/75/P3+///9+/9XAAMAAAAAAAAAAAAAAwBL/Pz7/3oAZv/7/f7////7/4IABAEBAQEBAQLM//j1/pcDAB2V9v/8+fz9/f3+//79+v+tAAYCbGpMx//6/f39/f39/v/7/f72/P39/f38/PU8Lf///Pr8+//hAwuA6f////r6+fz9+v/MDgQCAAADAHr/+/////7/7pP1+f/a6v/6/f3+///////2/6gGAgQAo//38v+qCQAZiPH///r9/f39/f39/fr/vwEEAAAAAAEAu//8/////P/DAAIBAAAAAAMAi//6/f3+/f/eEAABAAAAAAAAAAAAAAAAAwBB//z7/9UOAEX++/z9/v///fr/sgABAAAAAAAAAAAAAQIEv//4/uUXAVL/+/3+////+/+CAAQBAQIBAQQAj/z2/90MAAYAADKm+P/6+/79/v/+/fr/XAEFAQAAAA/L/vz9/f39/f35/6B3//j9/f39+v9oADj5+/z9/vz/3Q8AACGByvH//////Pz4OwAHAgEAAwB5//v//////vz//P6HDSe1//n7/f7////9/t4SAAEDAGL99vzqGgAHAAAqnPT//fr8/f39/v36/28ABQAAAAABALv//P////z/wgACAQAAAAADAIv/+v39//3/3Q8AAQAAAAAAAAAAAAAAAAIAOPz9+v/PBwIDvv/6/f7///38/fQrAAIAAAAAAAAAAAMATf359/+AAABB//z8/v////z/ggAEAAADAgEEAFX/9/+pAAMAAgQAADiv///7/f7//vz++DEAAwADBAcAY//6/f39/f36/8EJALb/+/39+v+fAAEy+/3+///9/9YKAQcAAAInVHNwy/3/iQAEAwEBAAMAef/7//7///79+f1tAAAADMX++P7/////+/+MAAMAAgAr9Pv/xAADAQIEAAAuoPf/+/39/v/++/9IAAMAAAAAAQC7//z////8/8EAAwEAAAAAAwCL//r9/f/9/9wOAAEAAAAAAAAAAAAAAAACADT6/Pr/ywMEAEz9/P3+///9/fj/hAAEAAAAAAAAAAEDA7v/9/3nGgIANPz//f7////8/4IABAEAAQAAAwET4f3/oAEDAAAAAwMAAEve/fv+//78/+gaAAEAAAEEATH5/vz9/f38/uYiAAEx+P3++v/cEwQAK/j+/v///f/WCQACAwUAAAAALun/1Q0CAwIBAQEEAHn/+//9///+/PxnAAYDBQA/+fv+//////v/XAEEAAEBA8T+/78AAgEBAQMEAAA4zv38/f7//v74MQAEAQAAAAEAu//8/////P/AAAMCAAAAAAMAi//6/f3//f/cDwABAAAAAAAAAAAAAAAAAgAx+fz6/8YCAgMDwf/6/v///f36/tMMAgEAAAAAAAADAEH7+/j/ggAIACb0//z+/////P+CAAQBAAEAAAIGAI3//7MAAQAAAAEBBAYAk//5/v///f/gEwABAAAAAwAY6f/7/P39+v+dAAYEAKL/+vv5QgAIACn2//7///3/1QgAAgEBAQIHCMj//koAAwEBAAAAAwB5//v//////f53AAkEAwMCBcr//P/////8/1MAAwAABABv///QBgABAAABAQMIAH3/+/////7/7iAAAwEAAAABALv//P////z/wAABAgABAAAEAIv/+/////z/3Q8AAQAAAAAAAAAAAAAAAAIAL/f9+v/CAQEFAFP/+/3///39/Pv/TwAEAAAAAAAAAgK3//f77iIBBQAb7P/8/v////z/ggAFAQAAAAAAAwEi6/7VDgABAAABAAEEA5T/+f7///3/3Q4AAQAAAAIAD9//+/39/fn/fQEFBQA5+/r/hAAFBAAo9P/+///9/9YJAAEBAgAFAHH//5gABAABAAAAAAMAef/7/////v/xHQIEAwMBBACO//r//////P9XAAQBAAECE9//6h0AAgAAAAAABAKD//v////9/+saAAIBAAAAAQC7//z////8/78AAQIAAQAABACL//v////8/90PAAEAAAAAAAAAAAAAAAACADD5/fv/vgABAQIGyf/7///9/f35/6kAAgAAAAAAAwA8/Pv3/5UAAwIAE+b/+/7////8/4IABQEAAAAAAAADAG//+EkBAwAAAQABBACT//n+///9/9gJAAEAAAACAA3d//v9/f35/3kABQEBA8T+zgoCAQIAKPT//v///f/WCQABAgIEACzv/9QSAgEAAAAAAAADAHr/+/////7/7yIAAwMCAAQAav/6/v7+/vv/XgAEAQAABQBW/vtbAAMAAAAAAAMAgf/8/////f/oFgACAAAAAAEAu//8/////P+/AAEBAAEAAAQAi//7/////P/dDwABAAAAAAAAAAAAAAAAAgAv+v/8/70AAQADAFr//P///f39+/3zKAACAAAAAAMAq//4/PMuAAMCAA3d//v+/////P+DAAUBAAAAAAAAAQMErP+mAAMAAAAAAAQBlP/5/v///f/VBgABAAAAAgAN3P/7/f39+f95AAQABAB7/0gAAwACACj1//7///3/2QoDAQEDBAS///hAAAQCAQEBAAAAAwB5//v////+/+4gAAMCAQADAFP/+/39/f36/2kABQAAAAIGAI//uQMDAAAAAAADAYH/+/////3/5hUAAgAAAAACALr//P////z/vgABAQABAAADAIv/+/////3/3Q8AAQAAAAAAAAAAAAAAAAIAMPr//P+9AAEAAAEJ0v/9//79/fz5/4EABAAAAAIBLfj8+P+vAAIAAQAG1P/7/v////z/hQAEAQAAAAAAAAEBAg26/y4AAwAAAAIGAIf/+v7///3/1AUAAQAAAAEAC9r/+/39/fn/egAFAQQATbcABAIAAgAl8f/+///9/+gUAAQDBQBy//+PAAMBAgEBAQAAAAMAef/7/////v/uHwACAQAAAwA9//78/f39+f93AAUAAAAAAgMGpP9UAAMAAAACBgBw//z////9/+YVAAIAAAAAAgC6//z////8/74AAQEAAQAABACL//v////9/90PAAEAAAAAAAAAAAAAAAACAC74//n/twACAAAEAGf/+/39//7++/7ZCwEBAAEDAJX/+Pv+SwAEAAEAA87/+/7////8/4cAAwAAAAAAAAAAAAICC6bHDgMEBgEAABet/vv9/f37/9IEAAEAAAABAArZ//v9/f36/3cABAAAABIgAQIBAAIAJPH//P39/f39xkcAAAEr8v/NBwUDAAAAAAAAAAADAHj/+/////7/7iAAAgIBAAIALPf//P39/fn/hQAGAQAAAQEDAgOY6SMBBQUBAAAWn/79/////v/nFQACAAABAQIAuf/6/v///P++AAEBAQEAAAMAiv/7/v39/f/dDwABAAAAAAAAAAAAAAAAAgAt9f35/7EAAwABAgEO3f76/f////35/1gABAADASHu/fn/xwQDAQABAAHL//v+/////P+KAAQBAAAAAAABAAAAAwAAZ1AEBAACNpHh//v9/f39+//OAwABAAAAAQAJ1//8/f39+v93AAQAAAAAAAIBAQACACPw//z9/f39+//9oCIAuv/7yTMAAAUBAAAAAAAAAwB5//v////+/+4gAAIBAAACACTw//3+/v76/5IABQAAAAEBAQMDAF5vBwMAADSQ2/r7//////7/5xUAAgAAAQECALn/+v7///z/vQABAQEBAAADAIr/+/79/f3/3A8AAQAAAAAAAAAAAAAAAAIALff++f+xAAMAAAADAHz/+f3+//79+f+5AgMBBACL//f6/10ABAEBAQAAxf/6/v////z/jAAEAQAAAAAAAQAAAQABAwAAABJkwPf///79/f39/fv/zQIAAQAAAAEACdb//P39/fr/dwAEAAAAAQQCAQAAAgAk8f/8/f39/fz5+v/mtP78+//4kiEAAAMAAAAAAQQAef/7/////f/uIAACAAAAAgAb6f/+////+/+eAAQAAAABAQECAgMAAgAJVrr2///6+//////+/+YVAAMAAAEBAgC5//r+///8/70AAQEBAQAAAwCL//v+/f79/90PAAEAAAAAAAAAAAAAAAACAC73//n/sAACAAAAAgEZ5v78/v/+/f39+TcBBQEY6P33/tkOAQMBAgEAAMT/+v7////8/40ABAAAAAAAAAAAAAAAAwAAGnzb////5Iav//v9/f37/80CAAEAAAABAAjV//v9/f36/3cABAAAAAABAAAAAAIAJ/P//P39/f38/fz6///8/P37/f/qdQsAAAMAAAEEAHn/+/////3/7h8AAgAAAAEAEuH//v////v/qQAEAAAAAQEBAQQAAAtr0f///+SBm//9/////v/mFQACAAABAQIAuf/6/v///P+9AAEBAQEAAAMAiv/7/v3//f/eDwABAAAAAAAAAAAAAAAAAgAu9/75/6wAAwAAAAACAIv/+v7//v39+v+YAAYAdf/5+P92AAYCAQIBAgDB//r+/////P+OAAMAAAAAAAAAAAABBAAUhen////QbB8Ai//6/f39+//MAgABAAAAAQAJ1P/7/f39+v93AAQAAAAAAAAAAAACAC34/Pz9/f39/f39/fz8/v39/f35///NUgEAAgEBAwB6//v////9/+4fAAIAAAABAArY//3////7/7AAAgAAAAAAAQMACGfS////3ncdAGr//P////7/5xUAAgAAAQECALn/+v7///z/vgABAQEBAAADAIr/+/79//3/3g8AAQAAAAAAAAAAAAAAAAIAL/j++f+qAAIAAAAAAgAu9v38/f39/fz97CIBENv++P3kFgEFAgEBAAIAv//6/v////z/jgADAQAAAAAAAAACAABZ3f/8++dyCwADA5H/+f7///z/ywEAAQAAAAEACdT/+/3+//z/dwAEAAAAAAAAAAAAAgEk6v/7+/39/f39/f39/f39/v/+/fv5///BRwMCAAMAev/7///9/f/uIAACAgEAAQAG0v/9////+/+4AAIBAAAAAQAARsv//vvyghYAAAN3//z////+/+cVAAIAAAEBAQC6//z////8/78AAQEAAQAAAwCM//v////9/94QAAEAAAAAAAAAAAAAAAACADD6/vn/pQADAAAAAAIFAKf/+v39/f39+f+CAHD/+fn/jwADAgMBAQEDAL3/+v7////8/5AAAwAAAAAAAAADAAeX///1/d4tAAIFCACQ//n+///8/8sBAAEAAQEBAAjT//v9/v/8/3cABAAAAAAAAAAAAAEDAyil///6/P39/f39+/39/f7//v38+/n1/9MEAQADAHr/+////f3/7iAAAgIBAAEAA8z//f////z/vQABAAAAAgEDjf//9PjmOwAABAUAff/7/////v/mFAACAAABAQEAuv/8/////P/AAAEBAAAAAAMAi//7/////f/eEQABAAAAAAAAAAAAAAAAAwA1/P35/6MAAwAAAAABBgBH/vz9/f39/fv+0hfT/vj89DAAAgABAwIDBAC9//z//////P+VAAQAAAAAAAACABG8//v6/PU5AAYCAAYAkP/5/v///f/KAQEBAAAAAQAI0//7/f7//P93AAQAAAAAAAAAAAAAAgIAAE/X///5/Pz8/P/6+/3////9/f38+vzFAQEBBAB5//v///38/+4fAAMBAQABAAHH//3////8/8QAAQEAAQILrv/9+fr+UAAHAgADAID/+/////7/5RQAAgAAAgEBALv//P////z/wQABAQAAAAADAIv/+/////3/3xIAAQAAAAAAAAAAAAAAAAMAOPz7+f+gAAMAAAAAAAMDCcv/+/39/f38/fnF/P36/60AAgAAAQECBAQAvf/7//////z/mAAEAAAAAAABAwm4//j++v+rAAQAAAAEAJH/+f7///3/ywEBAQAAAAEACNP/+/3+//z/dwAEAAAAAAAAAAAAAAEAAgMAEYXx//z8+/bf//76/////f39/Pz/xAAAAQQAef/7///9/P/uHwADAQAAAQAAxv/9/////P/GAAEBAQMCp//6/vv/xQIDAQEABACA//v////+/+UTAAIAAAIBAQC7//z////8/8IAAAEAAAAAAwCL//v////+/+ETAAEAAAAAAAAAAAAAAAACADr8+/j/ngADAAAAAAACBwBk//r9/f39/Pz8//39+/9RAAQAAAEBAQIDAL3/+v7////8/5kABAEBAAAAAgCH//f9//r/agEEAAAABACS//n+///9/8sAAAEAAAABAAjT//v9/v/8/3cABAAAAAAAAAAAAAAAAAAABAAALrT5+f+aEHnw//39//39/fz8/8IAAAEEAHr/+////fz/7iAAAwIAAAEAAMX//P////z/yQEAAAMAbP/3/f75/3wABQAAAAQAgP/8/////v/lEwACAAACAQEAvP/8/////P/CAAACAAAAAAMAi//7/////v/iFAABAAAAAAAAAAAAAAAAAwBD//z4/54AAwAAAAAAAgMBEN3++vz9/f39/f39+/7cDQEBAAABAQECAwHE//r+/////P+eAAQBAQAABAAs9vv7/P38/kQABAAAAQQAkv/5/v///f/LAQABAAEAAQAI1P/9/f7//P92AAUAAAAAAAAAAAAAAAAAAAECBwAl8f7eGAAAKKv///n8/f38+v/BAAIDBQB8//v////+/+4hAAMBAAAAAADD//z////9/8oBAAIAHuj8+v39+/9TAAQAAAADAH///P////7/5RQAAQEAAQIBAL7//P////3/xQAAAQAAAAADAI3/+/////3/4xQAAQAAAAAAAAAAAAAAAAMAS//8+P+eAAMAAQEAAAAAAwB9//f7/P39/f39/fr/iwAFAAAAAgEAAQECxv/6/v////z/pgAEAwIBAQYAjP/5/Pz8//ImAAQBAAAEAI//+v7///3/zgEAAQABAAEACdP//f////z/dwAEAAAAAAAAAAAAAAAAAAAAAAMBrv/+UAAGBAAAUNX6+v39/Pr/wQACAgUAfv/6/////v/vIgADAQAAAQIBwv/8/////P/JAgAEAHf/+Pz9/P3+NwADAAAAAwB+//z////+/+UVAAIBAAEBAgC///z////9/8UAAAEAAAAAAwCN//v////9/+MUAAEAAAAAAAAAAAAAAAADAFL/+/r/oQAEAAAAAAAAAAIBIO38+/z9/v///f39+DMABAAAAAEBAAEBA8r/+/7////8/64AAwMCAQIBDtr++vz8+//oGwADAQEAAwCQ//n+///9/88CAAEAAAABAArX//v////8/3gABAAAAAAAAAAAAAAAAAAAAAMAW///nAAEAgMDBgBF//v+/v36/8EAAAADAIL/+v////3/8CIAAgIAAAACAcL//f////z/yAIBAQXC/vn8/Pz++SwAAwAAAAQAff/8/////v/mFQACAQABAQEAwP/8/////P/FAAABAAAAAAMAj//5/v///v/jFAABAAAAAAAAAAAAAAAAAwBh//v6/6kABAABAQEBAQAAAgCi//n+/v7+/v36/7sBAgEAAAAAAQEBAQbR//v+/////P+/AAICAAAEADb9/fz8/Pv/5BgABAIBAAMAk//5/v///f/PAgABAAAAAQAK2P/7/////P94AAQAAAAAAAAAAAAAAAAAAAMBHuT/1RIBAgACAgQDO//9//79+v/BAAEAAwCE//r////9//AiAAICAAABAQDD//3////8/8YBAwAf7v/8/Pz8/vcqAAIAAAAEAH3//P////7/5xYAAgEAAQEBAMD//f////z/xgEBAQAAAAADAJD/+f7///3/4xQAAQAAAAAAAAAAAAAAAAMAbf/6+v+zAAMAAQEBAQEAAAMAQv38/v7+/f39+/9ZAAMAAAAAAAEBAgAJ1//7/v////3/yQIBAQAABABQ//v8/Pz7/+YaAAQCAQADAJP/+v7///3/0AMAAQAAAAEAC9j//P////v/eQAEAAAAAAAAAAAAAAAAAAEFAK3//UkAAwAAAQEDAD3//v/+/fr/wQACAQQAh//6/////f/vIgADAQAAAQIBwv/8/////P++AAUAPv79/P39/P73KwACAAAABAB9//v+/v79/+cWAAIBAAEBAQDG//3////8/8cCAgEAAAAAAwCR//r+///9/+QUAAEAAAAAAAAAAAAAAAAEAID/+vv/yAMAAQEBAAAAAAAAAQbO//r9/f39+//gEgACAQAAAAAAAQIADd7//P7////9/9wQAAMAAAMAXv/7/f39+//rHwACAAEABACU//v////9/9EEAAEAAAABAAvZ//3////6/3oABAAAAAAAAAAAAAAAAAAFAFz//5oABAAAAAABAwA8//3//v36/8EAAQIEAIn/+v////7/8iUAAgAAAQIDAsb//f////v/tAAFAFH/+/3+/vz+/DQAAgAAAAQAff/6/f39/P/nFgADAQAAAAEByP/9/////P/HAgIBAAABAQMAkv/6/v///v/pGQABAAAAAAAAAAAAAAAAAgCm//z7/+MRAAMBAQAAAAAAAAQAeP/6/f39/fn/kQAFAQEAAAAAAAECAB7q//3//////v/3KwADAAADAGf/+/39/f39+jQAAgABAQQAmP/6/v/++//UBwABAAAAAgAO3v/9/v//+v+BAAQAAAAAAAAAAAAAAAACAhzj/9YUAwIAAAAAAAMAO//9//79+v/BAAEBAwCM//r////+//QnAAIAAAECAQTL//3////7/6cABgBT//z9/f39/P5BAAQAAAAEAH3/+v39/fz/7BoAAwAAAAABAsr//f////3/yQMBAQAAAQEDAJX/+v7//f7/7R4AAgAAAAAAAAAAAAAAAQIJ0//7/P75MgAEAQEBAQEBAQACACPz/vz9/f39+j0BBAEBAAAAAAABBAA5+/79/v/////7/1MBAwAAAwBh//v9/f39+/9VAQMAAAEGAJj/+f3//vv/3AwAAgAAAAIAFOT//v////v/igAFAAAAAAAAAAAAAAIDBACp//xNAAgGAwEAAAADADr//f39/fr/wQACAgMAl//7/////v/3LQADAAABAgIGzv/9////+/+UAAYAUP/9/f39/fr/aQAEAAAABQCA//r9/f38//MlAAIAAAABAgbQ//v9/f38/9MIAAEAAAEBAgCb//r+//3+//EiAAIAAAAAAAAAAAAAAQUBN/v9/P36/28ABgEBAQEBAQEAAQMBsP/6/f37/9IHAAEBAQAAAAAAAQQBXf/6/f7/////+v+cAAIAAAMAW//7/f39/fr/jwAEAAABBwGN//n9/v37/+IUAAIAAAADABzr//7////7/5cABQAAAAAAAAAAAAACBgBk//6RAAAAAAAAAwIAAgA6/v39/f36/8EAAgIDAJ7/+v7+/v3++zQABAAAAAIBCNP//f////v/gAAHAEj//v39/f36/64AAwAAAQYCef/6/f39/P74MAADAAAAAgAP2v/8/f39/P/gEgABAAABAQIApf/6/v/9/P73LwACAAAAAAAAAAAAAAEHAIf/+v7++v++AAQBAQEAAAEBAAEEAFv/+vz8+P+NAAQBAQEAAAAAAAEEAJb/+f3+//////v95hgBAgEDAE7/+/39/f37/tsOAgIAAgUAqv/6/f39+/7zKQEDAgIBBQAw+f79/v7++/+7AAIAAAAAAAAAAAAAAwAm7P33pJabk3RHDQAAAwQAOv/9/f39+v/CAAICAwCo//n8/P38/P8/AAQBAQACAAjV//3////7/2kABwA2/v/9/f39/fzwJAEDAAEGAJj/+/39/fz8/kABBAACAAEAGOf//P39/fz+8ygCAwAAAAABALr/+/7+/fz6/0gBAwABAAABAQAAAAAFABji/vz+/v38/EkACAIBAgMBAQAAAQET4P76/Pr+SgAFAQAAAAAAAAEEAhPj/vv9/v////78+P+TAAYDAwA0+v78/f39/Pr/dgAHAwQAfvz7/f39/fz6/2IACQIABAgCUP/7/f39/fz98icABQEDAwEBAAAAAQMCuv/6/P///////9iMMAAAAzr+/f39/fr9vgACAgEDxv/6/Pz9/fr/bQEFAQEAAQAL2f/9/////P9PAAYAIe7//P39/f35/5kABwMEAGX5/P79/f38+f95AAcAAAMDATX5/vz9/f38+f9uAAcCBAMBARDa//v9/f38+f+KAAYDBQUBAwMBAAMGAAKv//v9/f3++/3eIAAGAgECAQEAAAADAJn/9/v/4RAAAgAAAAAAAAEGBwCV//r9/f7////+/fv4+2EAAwYBEeP/+/39/f37/PI9AAAAfv/7+/39/f39+/7REQAOLQAJAJz/+v39/f39+v+tAgABAAADAQAAAAMAcf/7/v77+vn6+/3///aiKwA+//z9/fv3/9kHAQcAMfP7/Pz8/f36/78ABwMAAAEAEeD//f///v/6MwAEAwfN//v9/f39/fv8WAAAAGT8//z+/fz9/fv93RsABTcDCQCE//v9/f39/fv74ScAAAAABwBL/vv7/P39/Pv780IAAAAAAQMCAQMAABCr//b9/f39/fz5/dc8AAABAwIBAAAABAFU//n5/6wAAwIBAAAAAAAAAABv//v8/f3+//////38+vn8fAIAAACr/vr9/f39/Pv/62gukP//7Pv9/f39/f38/8JgveYTAEj0/Pv8/Pz8/Pz5/7EzCUtLAQIAAAIAMPH5/P39/f39/f39+/n9/+9ZMv38+/v//958BgIAAa3/+f3//f///vr9aAAAAQABABzs//7///7/7R8ABAcAj//5/f39/f38/PdqGnb5//j8/v39/fz8+f/KXaz+MQAv7vz8/f39/f39+f/eVBZhYQAKxP/6+/39/fz8+v3tbx0+cAcEAQADFF3W//n8/f39/fz9/fj/94kpBgEBAQAAAAIAHef++f9tAAUAAAAAAQEBCC2W//38/f39/v/////9/Pz5+v+9Tx4CXP/5/Pz8/fz8+///9///nlr//f39/f3+/Pj///+CD2vw/fv8/Pz8/P38+/f/9OH2UgEDAAECCsn/+Pv7/P39/f39/f39/fn/+r34+f//y2MRAAACFp7/+Pz+//3///77+/ieLgQCAgAq9v/+///7/80IAwUFADn4+/z8/P39/fv8/+n7/65V/P/8/P79/Pv6////qxtC3v76/Pz8/Pz9/fz7//7u/2wmu//7/fz8/Pz8/P38///w/5QEAgIARdb///j8/fz8/Pz8/Pz8+f//zSABAwEAAAACAgG7//r8OAADAAAAAAECAFvp//j7/v39/f7//////fz8/Pr1//+nFhDe/fn8/P39/f369vr/lwAb8f78/f39/vz2+vNmADXr///5+/z9/f39/Pv58v/YNgADAAADAHD/9/r9/v36+fr7/f39/f39+vr/+//gaQgAAAQBBqT///j8/f79///++/n/50kBAwMAN/3///7++P+fAAYEAwIDuP/1/P39/f38+vb5/6cHB+L++vz+/fz7+Pf/jAAPxf//+Pr7+/v8/f38/Pf/4D8AlP//+vj6+/v8/Pz8/Pj/9GgAAgEBAAotgOz/+fv8/Pz8/Pz7+//2dhMCAwEBAAAAAgQAhf/94xQAAQAAAAAAAgEGKYD1//v9/f3+//////38/fv8/71CCQMAXv/3+/39/v79+vn+ewAFA6v/+f39/f76/e5GAAgGFXfk//z6/f79/fv49/+fDQAFAQABABni+v//9PD4////+fz9/f39/f35/v+SGQACBQEAAgMUYuL/+vz9/f///P7/mhEABQIDAEv//f/+/fv/YAAFBAIDADn29fv+/f39/Pr4/5UDBAGg//b8/P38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AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAQEBAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAMBI+379v+DAAQEAwEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAQAN2v3/oQAEAQEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAQEAAAAAAAAAAQAX4/3+UQAEAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAGAJz/8/+WAAMBAgIBAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAMATf7+3hkCAgAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAEBAbz/6BsAAgEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAADAEH49/+PAQIBAAEBAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAADAJv+/U8ABgIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAwCS/7wDAQEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACAhDV//96AAICAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAECARjm/5MABQIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAUAaf+VAAMAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACBACk/+NZAAIBAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABBQBp/8wOAwMAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAFAEf/bQAEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACAwCL/5wcAAUBAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAgIFzu8uAAQBAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAwAt+k0AAwAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAwZ4w0IAAAMBAQEBAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAQAU/9aAAYCAQEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAIAGN8xAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAQAXTgAABAMBAQEBAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAECA9SUAAcDAwEBAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACAAy5IQABAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAwAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACAGHDBQICAQIBAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAQAGjhEAAQEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAEDAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABARSvIgADAQECAQEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA2AJAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAgBgRQAFAQECAQEBAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAEMAQEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAFwAEAQEBAQEBAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==";

fn b64_decode(s: &str) -> Vec<u8> {
    let val = |c: u8| -> u32 {
        match c {
            b'A'..=b'Z' => (c - b'A') as u32,
            b'a'..=b'z' => (c - b'a') as u32 + 26,
            b'0'..=b'9' => (c - b'0') as u32 + 52,
            b'+' => 62,
            b'/' => 63,
            _ => 0,
        }
    };
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len() / 4 * 3);
    for ch in b.chunks(4) {
        if ch.len() < 4 {
            break;
        }
        let n = (val(ch[0]) << 18) | (val(ch[1]) << 12) | (val(ch[2]) << 6) | val(ch[3]);
        out.push((n >> 16) as u8);
        if ch[2] != b'=' {
            out.push((n >> 8) as u8);
        }
        if ch[3] != b'=' {
            out.push(n as u8);
        }
    }
    out
}

/// the wordmark scaled to `th` px tall and centred in a w x h texture
unsafe fn marshall_tex(dev: &ID3D11Device, w: i32, h: i32, th: i32, black: bool) -> Option<ID3D11ShaderResourceView> {
    let src = b64_decode(MARSHALL_B64);
    if src.len() < MARSHALL_W * MARSHALL_H || w <= 0 || h <= 0 || th <= 0 {
        return None;
    }
    let dw = (th as f32 * MARSHALL_W as f32 / MARSHALL_H as f32).round() as i32;
    let (x0, y0) = ((w - dw) / 2, (h - th) / 2);
    let (fx, fy) = (MARSHALL_W as f32 / dw as f32, MARSHALL_H as f32 / th as f32);
    let mut px = vec![0u8; (w * h * 4) as usize];
    for y in 0..th {
        for x in 0..dw {
            let (sx0, sy0) = (x as f32 * fx, y as f32 * fy);
            let (sx1, sy1) = ((sx0 + fx).ceil().min(MARSHALL_W as f32) as usize, (sy0 + fy).ceil().min(MARSHALL_H as f32) as usize);
            let (mut acc, mut n) = (0u32, 0u32);
            for yy in sy0 as usize..sy1 {
                for xx in sx0 as usize..sx1 {
                    acc += src[yy * MARSHALL_W + xx] as u32;
                    n += 1;
                }
            }
            let a = if n > 0 { (acc / n) as u8 } else { 0 };
            let (dx, dy) = (x0 + x, y0 + y);
            if dx < 0 || dy < 0 || dx >= w || dy >= h {
                continue;
            }
            let i = ((dy * w + dx) * 4) as usize;
            let c = if black { 0 } else { a };
            px[i] = c;
            px[i + 1] = c;
            px[i + 2] = c;
            px[i + 3] = a;
        }
    }
    srv_from_pixels(dev, w as u32, h as u32, &px)
}

// ---------------------------------------------------------------- now playing (Windows media session)
#[derive(Clone, Default)]
struct Media {
    title: String,
    artist: String,
    playing: bool,
    has: bool,
}

#[derive(Clone, Copy)]
enum MediaCmd {
    Toggle,
    Next,
    Prev,
}

/// keeps cover.img matching the current song, for the music widget's disc
fn save_cover<S: CoverSource>(session: &S, title: &str) {
    static DONE: std::sync::Mutex<(String, bool)> = std::sync::Mutex::new((String::new(), false));
    let mut done = DONE.lock().unwrap();
    let file = data_dir().join("cover.img");
    if done.0 != title {
        *done = (title.to_string(), false);
        let _ = std::fs::remove_file(&file);
    }
    // some apps publish the picture a moment after the title, so keep trying until it lands
    if !done.1 {
        if let Some(bytes) = session.cover() {
            done.1 = std::fs::write(&file, bytes).is_ok();
        }
    }
}

trait CoverSource {
    fn cover(&self) -> Option<Vec<u8>>;
}

impl CoverSource for windows::Media::Control::GlobalSystemMediaTransportControlsSession {
    fn cover(&self) -> Option<Vec<u8>> {
        use windows::Storage::Streams::DataReader;
        let stream = self.TryGetMediaPropertiesAsync().ok()?.get().ok()?.Thumbnail().ok()?.OpenReadAsync().ok()?.get().ok()?;
        let size = stream.Size().ok()?.min(8_000_000) as u32;
        let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0).ok()?).ok()?;
        reader.LoadAsync(size).ok()?.get().ok()?;
        let mut bytes = vec![0u8; size as usize];
        reader.ReadBytes(&mut bytes).ok()?;
        (!bytes.is_empty()).then_some(bytes)
    }
}

fn media_read(mgr: &SessionMgr) -> Media {
    let mut m = Media::default();
    if let Ok(s) = mgr.GetCurrentSession() {
        if let Ok(op) = s.TryGetMediaPropertiesAsync() {
            if let Ok(p) = op.get() {
                m.title = p.Title().map(|h| h.to_string()).unwrap_or_default();
                m.artist = p.Artist().map(|h| h.to_string()).unwrap_or_default();
            }
        }
        if let Ok(pi) = s.GetPlaybackInfo() {
            if let Ok(st) = pi.PlaybackStatus() {
                m.playing = st == PlayStatus::Playing;
            }
        }
        m.has = !m.title.is_empty();
        save_cover(&s, &m.title);
    }
    m
}

fn media_thread(state: Arc<Mutex<Media>>, rx: Receiver<MediaCmd>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let mgr = match SessionMgr::RequestAsync().and_then(|op| op.get()) {
        Ok(m) => m,
        Err(_) => return,
    };
    loop {
        match rx.recv_timeout(Duration::from_millis(800)) {
            Ok(cmd) => {
                if let Ok(s) = mgr.GetCurrentSession() {
                    let _ = match cmd {
                        MediaCmd::Toggle => s.TryTogglePlayPauseAsync().and_then(|o| o.get()),
                        MediaCmd::Next => s.TrySkipNextAsync().and_then(|o| o.get()),
                        MediaCmd::Prev => s.TrySkipPreviousAsync().and_then(|o| o.get()),
                    };
                }
                std::thread::sleep(Duration::from_millis(250));
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        let m = media_read(&mgr);
        if let Ok(mut g) = state.lock() {
            *g = m;
        }
    }
}

fn press_win(vk: Option<u8>) {
    unsafe {
        let down = KEYBD_EVENT_FLAGS(0);
        keybd_event(0x5B, 0, down, 0);
        if let Some(k) = vk {
            keybd_event(k, 0, down, 0);
            keybd_event(k, 0, KEYEVENTF_KEYUP, 0);
        }
        keybd_event(0x5B, 0, KEYEVENTF_KEYUP, 0);
    }
}
// ---------------------------------------------------------------- graphics
struct Gfx {
    dev: ID3D11Device,
    ctx: ID3D11DeviceContext,
    sc: IDXGISwapChain1,
    rtv: Option<ID3D11RenderTargetView>,
    _dcomp: IDCompositionDevice,
    _target: IDCompositionTarget,
    _visual: IDCompositionVisual,
    vs: ID3D11VertexShader,
    ps_glass: ID3D11PixelShader,
    ps_icon: ID3D11PixelShader,
    ps_pill: ID3D11PixelShader,
    need_frame: bool,
    frozen: bool,
    cb: ID3D11Buffer,
    samp: ID3D11SamplerState,
    blend: ID3D11BlendState,
    backdrop: Option<ID3D11Texture2D>,
    backdrop_srv: Option<ID3D11ShaderResourceView>,
    has_bd: bool,
    out1: IDXGIOutput1,
    dup: Option<IDXGIOutputDuplication>,
    /// second window (the top island) that gets its backdrop cut from the same desktop frame: (texture, x, y, w, h)
    extra: Option<(ID3D11Texture2D, i32, i32, u32, u32)>,
    extra_ready: bool,
    w: u32,
    h: u32,
}

unsafe fn compile(entry: PCSTR, target: PCSTR) -> Result<ID3DBlob> {
    let mut code: Option<ID3DBlob> = None;
    let mut err: Option<ID3DBlob> = None;
    let r = D3DCompile(
        SHADER.as_ptr() as *const c_void,
        SHADER.len(),
        PCSTR::null(),
        None,
        None::<&ID3DInclude>,
        entry,
        target,
        0,
        0,
        &mut code,
        Some(&mut err),
    );
    if let Err(e) = r {
        if let Some(eb) = err {
            let b = std::slice::from_raw_parts(eb.GetBufferPointer() as *const u8, eb.GetBufferSize());
            msgbox(&format!("Shader error:\n{}", String::from_utf8_lossy(b)));
        }
        return Err(e);
    }
    Ok(code.unwrap())
}

unsafe fn blob_bytes(b: &ID3DBlob) -> &[u8] {
    std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize())
}

impl Gfx {
    unsafe fn new(hwnd: HWND, w: u32, h: u32, mon: RECT) -> Result<Gfx> {
        // find the adapter/output that owns the primary monitor (matters on iGPU+dGPU PCs)
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let mut found: Option<(IDXGIAdapter1, IDXGIOutput)> = None;
        let mut ai = 0u32;
        'outer: while let Ok(ad) = factory.EnumAdapters1(ai) {
            ai += 1;
            let mut oi = 0u32;
            while let Ok(out) = ad.EnumOutputs(oi) {
                oi += 1;
                if let Ok(d) = out.GetDesc() {
                    if d.DesktopCoordinates.left == mon.left && d.DesktopCoordinates.top == mon.top {
                        found = Some((ad.clone(), out));
                        break 'outer;
                    }
                }
            }
        }
        let (ad, out) = found.ok_or_else(|| windows::core::Error::from(E_FAIL))?;
        let adapter: IDXGIAdapter = ad.cast()?;

        let mut dev: Option<ID3D11Device> = None;
        let mut ctx: Option<ID3D11DeviceContext> = None;
        D3D11CreateDevice(
            &adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut dev),
            None,
            Some(&mut ctx),
        )?;
        let dev = dev.unwrap();
        let ctx = ctx.unwrap();

        let dxgi: IDXGIDevice = dev.cast()?;
        let fac2: IDXGIFactory2 = dxgi.GetAdapter()?.GetParent()?;
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: w,
            Height: h,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            Stereo: BOOL(0),
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
            Flags: 0,
        };
        let sc = fac2.CreateSwapChainForComposition(&dev, &desc, None::<&IDXGIOutput>)?;

        let dcomp: IDCompositionDevice = DCompositionCreateDevice(&dxgi)?;
        let target = dcomp.CreateTargetForHwnd(hwnd, true)?;
        let visual = dcomp.CreateVisual()?;
        visual.SetContent(&sc)?;
        target.SetRoot(&visual)?;
        dcomp.Commit()?;

        // shaders
        let vsb = compile(s!("vs_main"), s!("vs_5_0"))?;
        let pgb = compile(s!("ps_glass"), s!("ps_5_0"))?;
        let pib = compile(s!("ps_icon"), s!("ps_5_0"))?;
        let ppb = compile(s!("ps_pill"), s!("ps_5_0"))?;
        let mut vs: Option<ID3D11VertexShader> = None;
        dev.CreateVertexShader(blob_bytes(&vsb), None::<&ID3D11ClassLinkage>, Some(&mut vs))?;
        let mut ps_glass: Option<ID3D11PixelShader> = None;
        dev.CreatePixelShader(blob_bytes(&pgb), None::<&ID3D11ClassLinkage>, Some(&mut ps_glass))?;
        let mut ps_pill: Option<ID3D11PixelShader> = None;
        dev.CreatePixelShader(blob_bytes(&ppb), None::<&ID3D11ClassLinkage>, Some(&mut ps_pill))?;
        let mut ps_icon: Option<ID3D11PixelShader> = None;
        dev.CreatePixelShader(blob_bytes(&pib), None::<&ID3D11ClassLinkage>, Some(&mut ps_icon))?;

        let bdesc = D3D11_BUFFER_DESC {
            ByteWidth: size_of::<CB>() as u32,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            ..Default::default()
        };
        let mut cb: Option<ID3D11Buffer> = None;
        dev.CreateBuffer(&bdesc, None, Some(&mut cb))?;

        let sdesc = D3D11_SAMPLER_DESC {
            Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
            ComparisonFunc: D3D11_COMPARISON_NEVER,
            MaxLOD: f32::MAX,
            ..Default::default()
        };
        let mut samp: Option<ID3D11SamplerState> = None;
        dev.CreateSamplerState(&sdesc, Some(&mut samp))?;

        let mut bd = D3D11_BLEND_DESC::default();
        bd.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
            BlendEnable: BOOL(1),
            SrcBlend: D3D11_BLEND_ONE,
            DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
            BlendOp: D3D11_BLEND_OP_ADD,
            SrcBlendAlpha: D3D11_BLEND_ONE,
            DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
            BlendOpAlpha: D3D11_BLEND_OP_ADD,
            RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
        };
        let mut blend: Option<ID3D11BlendState> = None;
        dev.CreateBlendState(&bd, Some(&mut blend))?;

        let out1: IDXGIOutput1 = out.cast()?;
        let dup = out1.DuplicateOutput(&dev).ok();

        let mut g = Gfx {
            dev,
            ctx,
            sc,
            rtv: None,
            _dcomp: dcomp,
            _target: target,
            _visual: visual,
            vs: vs.unwrap(),
            ps_glass: ps_glass.unwrap(),
            ps_icon: ps_icon.unwrap(),
            ps_pill: ps_pill.unwrap(),
            need_frame: true,
            frozen: false,
            cb: cb.unwrap(),
            samp: samp.unwrap(),
            blend: blend.unwrap(),
            backdrop: None,
            backdrop_srv: None,
            has_bd: false,
            out1,
            dup,
            extra: None,
            extra_ready: false,
            w,
            h,
        };
        g.make_targets()?;
        Ok(g)
    }

    /// another window on the same device (shares shaders and the desktop capture)
    unsafe fn new_shared(&self, hwnd: HWND, w: u32, h: u32) -> Result<Gfx> {
        let dxgi: IDXGIDevice = self.dev.cast()?;
        let fac2: IDXGIFactory2 = dxgi.GetAdapter()?.GetParent()?;
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: w,
            Height: h,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            Stereo: BOOL(0),
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
            Flags: 0,
        };
        let sc = fac2.CreateSwapChainForComposition(&self.dev, &desc, None::<&IDXGIOutput>)?;
        let dcomp: IDCompositionDevice = DCompositionCreateDevice(&dxgi)?;
        let target = dcomp.CreateTargetForHwnd(hwnd, true)?;
        let visual = dcomp.CreateVisual()?;
        visual.SetContent(&sc)?;
        target.SetRoot(&visual)?;
        dcomp.Commit()?;
        let bdesc = D3D11_BUFFER_DESC {
            ByteWidth: size_of::<CB>() as u32,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            ..Default::default()
        };
        let mut cb: Option<ID3D11Buffer> = None;
        self.dev.CreateBuffer(&bdesc, None, Some(&mut cb))?;
        let mut g = Gfx {
            dev: self.dev.clone(),
            ctx: self.ctx.clone(),
            sc,
            rtv: None,
            _dcomp: dcomp,
            _target: target,
            _visual: visual,
            vs: self.vs.clone(),
            ps_glass: self.ps_glass.clone(),
            ps_icon: self.ps_icon.clone(),
            ps_pill: self.ps_pill.clone(),
            need_frame: true,
            frozen: true,
            cb: cb.unwrap(),
            samp: self.samp.clone(),
            blend: self.blend.clone(),
            backdrop: None,
            backdrop_srv: None,
            has_bd: false,
            out1: self.out1.clone(),
            dup: None,
            extra: None,
            extra_ready: false,
            w,
            h,
        };
        g.make_targets()?;
        Ok(g)
    }

    unsafe fn make_targets(&mut self) -> Result<()> {
        let bb: ID3D11Texture2D = self.sc.GetBuffer(0)?;
        let mut rtv: Option<ID3D11RenderTargetView> = None;
        self.dev.CreateRenderTargetView(&bb, None, Some(&mut rtv))?;
        self.rtv = rtv;

        let desc = D3D11_TEXTURE2D_DESC {
            Width: self.w,
            Height: self.h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        let mut tex: Option<ID3D11Texture2D> = None;
        self.dev.CreateTexture2D(&desc, None, Some(&mut tex))?;
        let tex = tex.unwrap();
        let mut srv: Option<ID3D11ShaderResourceView> = None;
        self.dev.CreateShaderResourceView(&tex, None, Some(&mut srv))?;
        self.backdrop = Some(tex);
        self.backdrop_srv = srv;
        self.has_bd = false;
        Ok(())
    }

    unsafe fn resize(&mut self, w: u32, h: u32) -> Result<()> {
        self.rtv = None;
        self.backdrop = None;
        self.backdrop_srv = None;
        self.ctx.OMSetRenderTargets(None, None::<&ID3D11DepthStencilView>);
        self.ctx.Flush();
        self.w = w;
        self.h = h;
        self.sc.ResizeBuffers(0, w, h, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0))?;
        self.make_targets()
    }

    fn ensure_dup(&mut self) {
        if self.dup.is_none() && !self.frozen {
            self.dup = unsafe { self.out1.DuplicateOutput(&self.dev).ok() };
            self.need_frame = true;
        }
    }

    /// Pull a fresh desktop frame and copy the part under the dock. Returns true if the backdrop changed.
    unsafe fn poll_backdrop(&mut self, ox: i32, oy: i32) -> bool {
        let Some(dup) = self.dup.clone() else { return false };
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut res: Option<IDXGIResource> = None;
        match dup.AcquireNextFrame(0, &mut info, &mut res) {
            Ok(()) => {
                let mut changed = false;
                if info.LastPresentTime != 0 || !self.has_bd || self.need_frame {
                    if let (Some(r), Some(bd)) = (res.as_ref(), self.backdrop.as_ref()) {
                        if let Ok(tex) = r.cast::<ID3D11Texture2D>() {
                            let b = D3D11_BOX {
                                left: ox.max(0) as u32,
                                top: oy.max(0) as u32,
                                front: 0,
                                right: ox.max(0) as u32 + self.w,
                                bottom: oy.max(0) as u32 + self.h,
                                back: 1,
                            };
                            self.ctx.CopySubresourceRegion(bd, 0, 0, 0, 0, &tex, 0, Some(&b));
                            if let Some((et, ex, ey, ew, eh)) = self.extra.as_ref() {
                                let b2 = D3D11_BOX {
                                    left: (*ex).max(0) as u32,
                                    top: (*ey).max(0) as u32,
                                    front: 0,
                                    right: (*ex).max(0) as u32 + *ew,
                                    bottom: (*ey).max(0) as u32 + *eh,
                                    back: 1,
                                };
                                self.ctx.CopySubresourceRegion(et, 0, 0, 0, 0, &tex, 0, Some(&b2));
                                self.extra_ready = true;
                            }
                            changed = true;
                        }
                    }
                }
                drop(res);
                let _ = dup.ReleaseFrame();
                if changed {
                    self.has_bd = true;
                    self.need_frame = false;
                }
                changed
            }
            Err(e) => {
                if e.code() != DXGI_ERROR_WAIT_TIMEOUT {
                    self.dup = None; // access lost (UAC, mode change...) -> retried by slow timer
                }
                false
            }
        }
    }

    unsafe fn set_cb(&self, cb: &CB) {
        self.ctx.UpdateSubresource(&self.cb, 0, None, cb as *const CB as *const c_void, 0, 0);
    }
}
// ---------------------------------------------------------------- optimizer: services + background apps this PC doesn't need
const OPT_TARGETS: [(&str, &str); 10] = [
    ("SystemUsageReportSvc_QUEENCREEK", "Intel usage report"),
    ("DSAService", "Intel DSA"),
    ("DSAUpdateService", "Intel DSA updater"),
    ("esrv_svc", "Intel energy server"),
    ("DiagTrack", "Windows telemetry"),
    ("MapsBroker", "Maps"),
    ("WerSvc", "Error reporting"),
    ("RetailDemo", "Retail demo"),
    ("Fax", "Fax"),
    ("SysMain", "SysMain"),
];
/// background apps that are safe to end (nothing unsaved in them)
const OPT_APPS: [&str; 6] = ["Widgets.exe", "WidgetService.exe", "PhoneExperienceHost.exe", "OneDrive.exe", "GameBar.exe", "Flow.Launcher.exe"];

fn svc_reg(name: &str) -> Option<(u32, bool)> {
    unsafe {
        let path = wide(&format!("SYSTEM\\CurrentControlSet\\Services\\{name}"));
        let mut k = HKEY::default();
        if RegOpenKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(path.as_ptr()), 0, KEY_READ, &mut k).is_err() {
            return None;
        }
        let rd = |v: PCWSTR| -> Option<u32> {
            let (mut d, mut n) = (0u32, 4u32);
            RegQueryValueExW(k, v, None, None, Some(&mut d as *mut u32 as *mut u8), Some(&mut n)).is_ok().then_some(d)
        };
        let r = rd(w!("Start")).map(|st| (st, rd(w!("DelayedAutostart")).unwrap_or(0) == 1));
        let _ = RegCloseKey(k);
        r
    }
}

fn sc(args: &[&str]) {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    let _ = hidden_cmd(&format!("{root}\\System32\\sc.exe"), args).output();
}

/// Runs elevated (--optimize apply|undo <data dir>). Writes how many services it changed.
fn optimize_run(apply: bool, dir: &Path) {
    let bk = dir.join("optimizer-backup.txt");
    let mut n = 0;
    if apply {
        let mut lines: Vec<String> = std::fs::read_to_string(&bk).unwrap_or_default().lines().map(|l| l.to_string()).collect();
        for (name, _) in OPT_TARGETS {
            let Some((st, delayed)) = svc_reg(name) else { continue };
            if st == 4 {
                continue;
            }
            if !lines.iter().any(|l| l.starts_with(&format!("{name}|"))) {
                lines.push(format!("{name}|{st}|{}", delayed as u8));
            }
            // save before changing, so undo works even if this is interrupted
            let _ = std::fs::write(&bk, lines.join("\r\n"));
            sc(&["config", name, "start=", "disabled"]);
            sc(&["stop", name]);
            n += 1;
        }
        let _ = std::fs::write(&bk, lines.join("\r\n"));
    } else {
        for l in std::fs::read_to_string(&bk).unwrap_or_default().lines() {
            let p: Vec<&str> = l.split('|').collect();
            if p.len() < 3 {
                continue;
            }
            let mode = match (p[1], p[2]) {
                ("2", "1") => "delayed-auto",
                ("2", _) => "auto",
                ("3", _) => "demand",
                _ => continue,
            };
            sc(&["config", p[0], "start=", mode]);
            if p[1] == "2" {
                sc(&["start", p[0]]);
            }
            n += 1;
        }
        let _ = std::fs::remove_file(&bk);
    }
    let _ = std::fs::write(dir.join("optimizer-result.txt"), n.to_string());
}

/// runs as the normal user: end the background apps and remember where they were
fn end_apps(dir: &Path) -> usize {
    let file = dir.join("optimizer-apps.txt");
    let mut saved: Vec<String> = std::fs::read_to_string(&file).unwrap_or_default().lines().map(|l| l.to_string()).collect();
    let out = hidden_cmd("tasklist.exe", &["/fo", "csv", "/nh", "/fi", "SESSIONNAME eq Console"]).output();
    let text = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    let mut ended: Vec<&str> = Vec::new();
    for l in text.lines() {
        let mut f = l.trim_matches('"').split("\",\"");
        let (Some(name), Some(pid)) = (f.next(), f.next()) else { continue };
        let Some(app) = OPT_APPS.iter().find(|a| a.eq_ignore_ascii_case(name)) else { continue };
        if let Some(p) = pid.parse().ok().and_then(pid_exe) {
            if !saved.contains(&p) {
                saved.push(p);
            }
        }
        if !ended.contains(app) {
            let _ = hidden_cmd("taskkill.exe", &["/f", "/im", app]).output();
            ended.push(app);
        }
    }
    let _ = std::fs::write(&file, saved.join("\r\n"));
    ended.len()
}

fn restart_apps(dir: &Path) -> usize {
    let file = dir.join("optimizer-apps.txt");
    let mut n = 0;
    for p in std::fs::read_to_string(&file).unwrap_or_default().lines() {
        if std::process::Command::new(p).spawn().is_ok() {
            n += 1;
        }
    }
    let _ = std::fs::remove_file(&file);
    n
}

fn optimizer_on() -> bool {
    data_dir().join("optimizer-backup.txt").exists()
}

/// what the optimizer has turned off right now
fn optimizer_list() -> String {
    let dir = data_dir();
    let bk = std::fs::read_to_string(dir.join("optimizer-backup.txt")).unwrap_or_default();
    let mut v: Vec<String> = bk
        .lines()
        .filter_map(|l| l.split('|').next())
        .filter_map(|n| OPT_TARGETS.iter().find(|t| t.0 == n).map(|t| t.1.to_string()))
        .collect();
    for p in std::fs::read_to_string(dir.join("optimizer-apps.txt")).unwrap_or_default().lines() {
        if let Some(n) = Path::new(p).file_stem() {
            v.push(n.to_string_lossy().into_owned());
        }
    }
    v.join(", ")
}

const CMDS: [(&str, &str); 5] = [
    ("/optimize", "Turn off extra services and apps to free RAM"),
    ("/optimize undo", "Put everything back on"),
    ("/ls opt", "List what was turned off"),
    ("/checkupd", "Check GitHub for a newer version"),
    ("/off", "Close Marshall Flow, bring the taskbar back"),
];

// ---------------------------------------------------------------- recently used apps
fn norm(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(|c| c.to_lowercase()).collect()
}

/// newest first
fn load_recent() -> Vec<String> {
    std::fs::read_to_string(data_dir().join("recent.txt")).unwrap_or_default().lines().map(|l| l.to_string()).collect()
}

fn note_recent(name: &str) {
    let n = norm(name);
    let mut v = load_recent();
    v.retain(|x| *x != n);
    v.insert(0, n);
    v.truncate(30);
    let _ = std::fs::write(data_dir().join("recent.txt"), v.join("\r\n"));
}

/// lower = used more recently
fn recent_rank(recent: &[String], name: &str) -> usize {
    let n = norm(name);
    recent.iter().position(|k| *k == n).unwrap_or(usize::MAX)
}

// ---------------------------------------------------------------- updates (GitHub releases)
#[derive(Clone)]
enum Popup {
    None,
    Checking,
    UpToDate(String),
    Available { tag: String, url: String },
    Downloading,
    Message(String, String),
    Optimize(String),
    OptList(String),
    Busy,
    Power,
    Apps,
    Wifi,
    Sound,
    Menu,
    Launcher,
    Tray,
}

enum UpResult {
    Latest { tag: String, url: Option<String> },
    Err(String),
    Downloaded,
    DlErr(String),
    Msg(String, String),
}

fn popup_labels(p: &Popup) -> Vec<&'static str> {
    match p {
        Popup::None | Popup::Busy | Popup::Downloading | Popup::Apps | Popup::Wifi | Popup::Sound | Popup::Menu | Popup::Launcher | Popup::Tray => vec![],
        Popup::Checking => vec!["Cancel"],
        Popup::Power => vec!["Restart", "Shut down", "Cancel"],
        Popup::Optimize(_) => vec!["Turn off", "Cancel"],
        Popup::OptList(_) => vec!["Undo all", "OK"],
        Popup::UpToDate(_) | Popup::Message(..) => vec!["OK"],
        Popup::Available { .. } => vec!["Restart and update", "Cancel"],
    }
}

fn popup_text(p: &Popup) -> (String, String) {
    let cur = env!("CARGO_PKG_VERSION");
    match p {
        Popup::None | Popup::Apps | Popup::Wifi | Popup::Sound | Popup::Menu | Popup::Launcher | Popup::Tray => (String::new(), String::new()),
        Popup::Checking => ("Checking for updates\u{2026}".into(), "Contacting GitHub.".into()),
        Popup::UpToDate(v) => ("Marshall Flow is up to date".into(), format!("You are on version {v}.")),
        Popup::Available { tag, .. } => ("Update available".into(), format!("{tag} is ready (you have v{cur}). Restart to install it.")),
        Popup::Downloading => ("Downloading update\u{2026}".into(), "Marshall Flow restarts by itself when it is done.".into()),
        Popup::Message(t, m) => (t.clone(), m.clone()),
        Popup::Optimize(m) => ("Turn off extras?".into(), m.clone()),
        Popup::OptList(m) => ("Turned off".into(), m.clone()),
        Popup::Power => ("Power".into(), "Save your work first.".into()),
        Popup::Busy => ("Working\u{2026}".into(), "This takes a few seconds.".into()),
    }
}

/// button rectangles in popup-local design pixels (x, y, w, h); index 0 is the main button
/// optimizer and message popups are taller so their lists fit
fn popup_h(p: &Popup) -> f32 {
    match p {
        Popup::Optimize(_) | Popup::OptList(_) | Popup::Message(..) => 224.0,
        _ => POPUP_H,
    }
}

fn popup_btn_design(labels: &[&str], h: f32) -> Vec<[f32; 4]> {
    let mut v = vec![[0.0f32; 4]; labels.len()];
    let mut right = POPUP_W - 18.0;
    for i in (0..labels.len()).rev() {
        let w = if labels.len() > 2 { 92.0 } else if labels[i].len() > 8 { 168.0 } else { 100.0 }; // three must fit
        v[i] = [right - w, h - 18.0 - 34.0, w, 34.0];
        right -= w + 10.0;
    }
    v
}

fn curl(args: &[&str]) -> std::io::Result<std::process::Output> {
    use std::os::windows::process::CommandExt;
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    std::process::Command::new(format!("{root}\\System32\\curl.exe")).args(args).creation_flags(0x0800_0000).output()
}

fn json_str(s: &str, key: &str, from: usize) -> Option<(String, usize)> {
    let pat = format!("\"{key}\"");
    let i = s.get(from..)?.find(&pat)? + from + pat.len();
    let rest = &s[i..];
    let colon = rest.find(':')?;
    let rest2 = rest[colon + 1..].trim_start();
    if !rest2.starts_with('"') {
        return None;
    }
    let off = s.len() - rest2.len();
    let (mut out, mut esc) = (String::new(), false);
    for (k, ch) in rest2[1..].char_indices() {
        if esc {
            out.push(ch);
            esc = false;
        } else if ch == '\\' {
            esc = true;
        } else if ch == '"' {
            return Some((out, off + 1 + k + 1));
        } else {
            out.push(ch);
        }
    }
    None
}

fn parse_ver(s: &str) -> Vec<u32> {
    s.trim_start_matches(|c| c == 'v' || c == 'V')
        .split(|c: char| !c.is_ascii_digit())
        .filter(|x| !x.is_empty())
        .map(|x| x.parse().unwrap_or(0))
        .collect()
}

fn newer(tag: &str, cur: &str) -> bool {
    let (mut a, mut b) = (parse_ver(tag), parse_ver(cur));
    let n = a.len().max(b.len());
    a.resize(n, 0);
    b.resize(n, 0);
    a > b
}

fn check_latest(repo: &str) -> UpResult {
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let out = curl(&["-sS", "-L", "-f", "--max-time", "20", "-H", "User-Agent: MarshallFlow", "-H", "Accept: application/vnd.github+json", &url]);
    match out {
        Err(_) => UpResult::Err("curl.exe was not found (needs Windows 10 or 11).".into()),
        Ok(o) if !o.status.success() => {
            if o.status.code() == Some(22) {
                UpResult::Err(format!("No release found on GitHub for {repo} yet."))
            } else {
                UpResult::Err("Could not reach GitHub. Check your internet.".into())
            }
        }
        Ok(o) => {
            let body = String::from_utf8_lossy(&o.stdout).to_string();
            let Some((tag, _)) = json_str(&body, "tag_name", 0) else {
                return UpResult::Err("GitHub's answer had no version in it.".into());
            };
            let mut pos = 0;
            let mut asset = None;
            while let Some((u, np)) = json_str(&body, "browser_download_url", pos) {
                let l = u.to_lowercase();
                if l.ends_with(".exe") && l.contains("marshallflow") {
                    asset = Some(u);
                    break;
                }
                pos = np;
            }
            UpResult::Latest { tag, url: asset }
        }
    }
}

fn download_to(url: &str, dest: &Path) -> UpResult {
    let _ = std::fs::remove_file(dest);
    let d = dest.to_string_lossy().to_string();
    match curl(&["-sS", "-L", "-f", "--max-time", "180", "-H", "User-Agent: MarshallFlow", "-o", &d, url]) {
        Ok(o) if o.status.success() => {
            let ok = std::fs::read(dest).map(|b| b.len() > 100_000 && b.starts_with(b"MZ")).unwrap_or(false);
            if ok {
                UpResult::Downloaded
            } else {
                let _ = std::fs::remove_file(dest);
                UpResult::DlErr("The downloaded file looked wrong.".into())
            }
        }
        _ => UpResult::DlErr("Download failed. Check your internet.".into()),
    }
}

/// typed text -> Windows search (open it, then type the text into it)
fn forward_to_windows_search(text: &str) {
    press_win(Some(b'S'));
    let t: Vec<u16> = text.encode_utf16().collect();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(450));
        let mut v: Vec<INPUT> = Vec::new();
        for c in t {
            for up in [false, true] {
                v.push(INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VIRTUAL_KEY(0),
                            wScan: c,
                            dwFlags: if up { KEYEVENTF_UNICODE | KEYEVENTF_KEYUP } else { KEYEVENTF_UNICODE },
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                });
            }
        }
        unsafe {
            SendInput(&v, size_of::<INPUT>() as i32);
        }
    });
}

unsafe fn text_w(text: &str, face: PCWSTR, height: i32, weight: i32) -> i32 {
    let hdc = CreateCompatibleDC(None);
    let f = CreateFontW(
        height, 0, 0, 0, weight, 0, 0, 0,
        DEFAULT_CHARSET.0 as u32, OUT_DEFAULT_PRECIS.0 as u32, CLIP_DEFAULT_PRECIS.0 as u32, ANTIALIASED_QUALITY.0 as u32, 0, face,
    );
    let old = SelectObject(hdc, HGDIOBJ(f.0));
    let t: Vec<u16> = text.encode_utf16().collect();
    let mut sz = SIZE::default();
    let _ = GetTextExtentPoint32W(hdc, &t, &mut sz);
    SelectObject(hdc, old);
    let _ = DeleteObject(HGDIOBJ(f.0));
    let _ = DeleteDC(hdc);
    sz.cx
}

// ---------------------------------------------------------------- app
struct Item {
    path: String,
    pinned: bool,
    hwnd: Option<HWND>,
    srv: Option<ID3D11ShaderResourceView>,
    scale: f32,
    dx: f32, // visual slide offset (px) while apps glide to a new place
}

#[derive(Clone, Copy, PartialEq)]
enum Zone {
    App(usize),
    MLogo,
    Search,
    PopupBtn(usize),
    Grip,
    Tile(usize),
    Prev,
    Play,
    Next,
    Clock,
    Qs,
    Bell,
    Desk,
    Tray,
}

#[derive(Default)]
struct Tex {
    m: Option<ID3D11ShaderResourceView>,
    search: Option<ID3D11ShaderResourceView>,
    media: Option<ID3D11ShaderResourceView>,
    clock: Option<ID3D11ShaderResourceView>,
    qs: Option<ID3D11ShaderResourceView>,
    bell: Option<ID3D11ShaderResourceView>,
    popup: Option<ID3D11ShaderResourceView>,
    tray: Option<ID3D11ShaderResourceView>,
}

struct Lay {
    body: [f32; 4],
    apps: Vec<[f32; 4]>,
    bars: Vec<[f32; 4]>,
    seps: Vec<[f32; 4]>,
    search: [f32; 4],
    media: [f32; 4],
    prev: [f32; 4],
    play: [f32; 4],
    next: [f32; 4],
    clock: [f32; 4],
    qs: [f32; 4],
    bell: [f32; 4],
    desk: [f32; 4],
    tray: [f32; 4],
    popup: [f32; 4],
    pbtn: Vec<[f32; 4]>,
}

fn rr(r: [f32; 4]) -> [f32; 4] {
    [r[0].round(), r[1].round(), r[2].round(), r[3].round()]
}

fn inside(r: &[f32; 4], x: f32, y: f32) -> bool {
    x >= r[0] && x <= r[0] + r[2] && y >= r[1] && y <= r[1] + r[3]
}

struct App {
    hwnd: HWND,
    gfx: Gfx,
    items: Vec<Item>,
    pinned: Vec<String>,
    icon_cache: HashMap<String, Option<ID3D11ShaderResourceView>>,
    tex: Tex,
    mon: RECT,
    ui: f32, // dpi scale
    win_w: i32,
    win_h: i32,
    mx: f32,
    my: f32,
    tracking: bool,
    hover: Option<Zone>,
    light: bool,
    autohide: bool,
    slide: f32, // 0 = shown, 1 = hidden below the screen edge
    hidden: bool,
    hide_at: Instant,
    menu_open: bool,
    hide_taskbar: bool,
    autostart: bool,
    run_order: Vec<String>,
    press: Option<Zone>,
    press_xy: (f32, f32),
    drag_item: Option<usize>,
    dragging: bool,
    drag_cx: f32,
    query: Vec<u16>,
    search_active: bool,
    caret_on: bool,
    caret_t: Instant,
    caret_x: f32,
    prev_fg: HWND,
    popup: Popup,
    upd_gen: u32,
    upd_tx: Sender<(u32, UpResult)>,
    upd_rx: Receiver<(u32, UpResult)>,
    repo: String,
    tb_msg: u32,
    region_mode: u8, // 0 = bottom strip (hidden), 1 = body only, 2 = whole window
    paused: bool,
    interval: u32,
    dirty: bool,
    last: Instant,
    media: Arc<Mutex<Media>>,
    media_tx: Sender<MediaCmd>,
    media_key: String,
    clock_key: String,
    qs_key: String,
    apps: Vec<(String, String)>,
    shot: bool,
    base_ui: f32,
    want_w: f32, // chosen dock length (design px), 0 = fit the content
    dock_w: f32, // current dock length (design px)
    first: usize, // first app shown when they don't all fit
    qs_n: usize,
    sliding: bool,
    vol: (f32, bool), // volume, muted
    nets: Vec<Net>,
    wifi_rx: Option<Receiver<Vec<Net>>>,
    seen: Option<HashSet<isize>>,
    locked: bool,
    puck: bool, // locked: the window is just the small floating button
    puck_pos: (i32, i32),
    puck_grab: Option<(i32, i32, (i32, i32))>,
    puck_moved: bool,
    menu_x: f32,
    lmode: bool, // the window is currently the Alt+Space panel
    hits: Vec<Hit>,
    hit_icons: Vec<Option<ID3D11ShaderResourceView>>,
    sel: usize,
    top: usize,
    procs: Option<Vec<String>>,
    menu_target: Option<String>,
    menu_kind: u8, // 0 = dock settings, 1 = menu for an app on the dock, 2 = menu for a tray icon
    resizing: bool,
    scroll: usize,
    tiles: Vec<Option<ID3D11ShaderResourceView>>,
    tray_apps: Vec<(String, String)>, // background programs: (name, exe path)
    tray_icons: Vec<Option<ID3D11ShaderResourceView>>,
    tray_rx: Option<Receiver<Vec<(String, String)>>>,
    isl: Option<Island>, // the notch at the top of the screen
}

/// Minimize or restore with Windows' own animation switched off; asking per window is ignored for other apps.
unsafe fn show_instantly(h: HWND, cmd: SHOW_WINDOW_CMD) {
    let size = size_of::<ANIMATIONINFO>() as u32;
    let mut old = ANIMATIONINFO { cbSize: size, iMinAnimate: 0 };
    let none = SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0);
    let _ = SystemParametersInfoW(SPI_GETANIMATION, size, Some(&mut old as *mut _ as *mut c_void), none);
    let mut off = ANIMATIONINFO { cbSize: size, iMinAnimate: 0 };
    let _ = SystemParametersInfoW(SPI_SETANIMATION, size, Some(&mut off as *mut _ as *mut c_void), none);
    let _ = ShowWindow(h, cmd);
    let _ = DwmFlush();
    let _ = SystemParametersInfoW(SPI_SETANIMATION, size, Some(&mut old as *mut _ as *mut c_void), none);
}

/// a live picture of the window shrinks to the mouse (the dock icon) when putting it away, and grows back from it
unsafe fn zoom(target: HWND, away: bool) {
    let cmd = if away { SW_MINIMIZE } else { SW_RESTORE };
    let mut icon = POINT::default();
    let _ = GetCursorPos(&mut icon);
    let mut full = RECT::default();
    if away {
        let _ = GetWindowRect(target, &mut full);
    } else {
        let mut wp = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        let _ = GetWindowPlacement(target, &mut wp);
        full = wp.rcNormalPosition;
        if wp.flags.0 & 2 != 0 {
            // it was maximized
            full = RECT { left: 0, top: 0, right: GetSystemMetrics(SM_CXSCREEN), bottom: GetSystemMetrics(SM_CYSCREEN) };
        }
    }
    let ghost = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE, w!("STATIC"), w!(""), WS_POPUP, icon.x, icon.y, 1, 1, None, None, None, None);
    let Ok(g) = ghost else { return show_instantly(target, cmd) };
    let Ok(thumb) = DwmRegisterThumbnail(g, target) else {
        let _ = DestroyWindow(g);
        let _ = ShowWindow(target, cmd);
        return;
    };
    // e: 0 = at the icon, 1 = full size
    let draw = |e: f32| {
        let mix = |a: i32, b: i32| a + ((b - a) as f32 * e) as i32;
        let (l, t) = (mix(icon.x, full.left), mix(icon.y, full.top));
        let (wd, ht) = ((mix(icon.x, full.right) - l).max(1), (mix(icon.y, full.bottom) - t).max(1));
        let _ = SetWindowPos(g, HWND_TOPMOST, l, t, wd, ht, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        let props = DWM_THUMBNAIL_PROPERTIES { dwFlags: 0x0000_000D, rcDestination: RECT { left: 0, top: 0, right: wd, bottom: ht }, opacity: (90.0 + 165.0 * e) as u8, fVisible: BOOL(1), ..Default::default() };
        let _ = DwmUpdateThumbnailProperties(thumb, &props);
        let _ = DwmFlush();
    };
    if away {
        // cover the window first, then take it away underneath
        draw(1.0);
        let _ = DwmFlush();
        show_instantly(target, cmd);
    }
    let start = Instant::now();
    loop {
        let t = (start.elapsed().as_secs_f32() / 0.2).min(1.0);
        let e = 1.0 - (1.0 - t).powi(3);
        draw(if away { 1.0 - e } else { e });
        if t >= 1.0 {
            break;
        }
    }
    if !away {
        show_instantly(target, cmd);
        // keep the picture up until the real window has painted
        for _ in 0..12 {
            let _ = DwmFlush();
        }
    }
    let _ = DwmUnregisterThumbnail(thumb);
    let _ = DestroyWindow(g);
}

unsafe fn bring(h: HWND) {
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    let me = GetCurrentThreadId();
    let other = GetWindowThreadProcessId(GetForegroundWindow(), None);
    let joined = other != 0 && other != me && AttachThreadInput(me, other, true).as_bool();
    let _ = BringWindowToTop(h);
    let _ = SetForegroundWindow(h);
    if joined {
        let _ = AttachThreadInput(me, other, false);
    }
}

unsafe fn launch_or_focus(it: &Item) {
    if it.hwnd.is_some() {
        let wins = picker::windows_of(&it.path);
        if wins.len() > 1 {
            picker::show(wins);
            return;
        }
    }
    let fg = GetForegroundWindow();
    if it.hwnd.is_some() && !fg.0.is_null() && !IsIconic(fg).as_bool() {
        if let Some((p, _)) = exe_of(fg) {
            if p.eq_ignore_ascii_case(&it.path) {
                zoom(fg, true);
                return;
            }
        }
    }
    if let Some(h) = it.hwnd {
        if IsWindow(h).as_bool() {
            if IsIconic(h).as_bool() {
                zoom(h, false);
            }
            bring(h);
            return;
        }
    }
    let wp = wide(&it.path);
    ShellExecuteW(None, w!("open"), PCWSTR(wp.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
}

impl App {
    fn screen_w(&self) -> f32 {
        (self.mon.right - self.mon.left) as f32
    }

    /// (scale, dock length): apps spread over the length, and scroll when they can't fit
    fn fit(&self) -> (f32, f32) {
        let min = body_w_design(0, false) + 3.0 * (ICON + GAP);
        let ui = self.base_ui * (self.screen_w() / self.base_ui / (min + 2.0 * MARGIN_X)).min(1.0);
        let max = (self.screen_w() / ui - 2.0 * MARGIN_X).max(min);
        let w = if self.want_w > 0.0 { self.want_w } else { body_w_design(self.items.len(), false) };
        (ui, w.clamp(min, max))
    }

    /// (first app shown, how many, slot width in design px)
    fn strip(&self) -> (usize, usize, f32) {
        let n = self.items.len();
        let area = self.dock_w - body_w_design(0, false);
        let cap = (((area + GAP) / (ICON + GAP) + 0.01).floor() as usize).max(1);
        if n <= cap {
            (0, n, area / n.max(1) as f32)
        } else {
            (self.first.min(n - cap), cap, area / cap as f32)
        }
    }

    fn app_wheel(&mut self, up: bool) {
        let (first, shown, _) = self.strip();
        if self.items.len() > shown {
            self.first = if up { first.saturating_sub(1) } else { (first + 1).min(self.items.len() - shown) };
            self.hover = self.zone_at(self.mx, self.my);
            self.dirty = true;
        }
    }

    unsafe fn resize_to(&mut self, mx: f32) {
        let half = (mx - self.win_w as f32 / 2.0).abs();
        let min = body_w_design(0, false) + 3.0 * (ICON + GAP);
        let max = (self.screen_w() / self.ui - 2.0 * MARGIN_X).max(min);
        self.want_w = (2.0 * half / self.ui).clamp(min, max);
        self.apply_size();
    }

    unsafe fn flyout(&mut self, p: Popup) {
        if matches!(self.popup, Popup::Downloading) {
            return;
        }
        self.upd_gen += 1;
        if std::mem::discriminant(&self.popup) == std::mem::discriminant(&p) {
            self.set_popup(Popup::None);
            return;
        }
        self.end_search(false);
        GetAsyncKeyState(1); // forget the click that opened it
        match p {
            Popup::Sound => self.vol = volume(),
            Popup::Wifi => self.wifi_scan(None),
            Popup::Tray => self.tray_scan_start(),
            _ => {}
        }
        self.set_popup(p);
    }

    fn wifi_scan(&mut self, join: Option<String>) {
        let (tx, rx) = channel();
        self.wifi_rx = Some(rx);
        std::thread::spawn(move || {
            if let Some(name) = join {
                if !netsh(&["wlan", "connect", &format!("name={name}")]).0 {
                    // never used before: let Windows ask for the password
                    unsafe { open_path("ms-availablenetworks:") };
                }
                std::thread::sleep(Duration::from_millis(2500));
            }
            let _ = tx.send(wifi_list());
        });
    }

    unsafe fn set_volume(&mut self, v: f32) {
        let v = v.clamp(0.0, 1.0);
        if let Some(e) = endpoint() {
            let _ = e.SetMasterVolumeLevelScalar(v, std::ptr::null());
            let _ = e.SetMute(false, std::ptr::null());
        }
        self.vol = (v, false);
        self.build_popup();
        self.dirty = true;
        self.wake();
    }

    unsafe fn slide_to(&mut self, x: f32) {
        if let Some(r) = self.layout().pbtn.get(1).copied() {
            self.set_volume((x - r[0] - 8.0 * self.ui) / (r[2] - 16.0 * self.ui));
        }
    }

    fn btn_rects(&self) -> Vec<[f32; 4]> {
        let h = self.popup_size().1;
        let wide_btn = [18.0, h - 46.0, POPUP_W - 36.0, 32.0];
        match self.popup {
            Popup::Menu => (0..self.menu_items().len()).map(|i| [8.0, 8.0 + i as f32 * 32.0, MENU_W - 16.0, 30.0]).collect(),
            Popup::Sound => vec![[14.0, 50.0, 42.0, 38.0], [68.0, 54.0, 244.0, 30.0], wide_btn],
            Popup::Wifi => (0..self.nets.len()).map(|i| [12.0, 46.0 + i as f32 * 38.0, POPUP_W - 24.0, 34.0]).chain([wide_btn]).collect(),
            Popup::Tray => (0..self.tray_apps.len()).map(|i| [12.0 + (i % TRAY_COLS) as f32 * TRAY_CW, 12.0 + (i / TRAY_COLS) as f32 * TRAY_CH, TRAY_CW, TRAY_CH]).collect(),
            _ => popup_btn_design(&popup_labels(&self.popup), popup_h(&self.popup)),
        }
    }

    unsafe fn end_resize(&mut self) {
        self.resizing = false;
        let _ = std::fs::write(data_dir().join("width.txt"), format!("{}", self.want_w.round()));
        self.apply_size();
    }

    fn popup_size(&self) -> (f32, f32) {
        match self.popup {
            Popup::Apps => (PANEL_W, PANEL_H),
            Popup::Sound => (POPUP_W, 148.0),
            Popup::Menu => (MENU_W, 16.0 + self.menu_items().len() as f32 * 32.0),
            Popup::Wifi => (POPUP_W, 102.0 + self.nets.len().max(1) as f32 * 38.0),
            Popup::Tray => (TRAY_PW, if self.tray_apps.is_empty() { 64.0 } else { 24.0 + self.tray_apps.len().div_ceil(TRAY_COLS) as f32 * TRAY_CH }),
            _ => (POPUP_W, popup_h(&self.popup)),
        }
    }

    fn matches(&self) -> Vec<usize> {
        let q = String::from_utf16_lossy(&self.query).trim().to_lowercase();
        let recent = load_recent();
        let mut v: Vec<usize> = (0..self.apps.len()).filter(|&i| self.apps[i].0.to_lowercase().contains(&q) && (!q.is_empty() || !is_junk(&self.apps[i].0))).collect();
        v.sort_by_cached_key(|&i| {
            let n = self.apps[i].0.to_lowercase();
            (!n.starts_with(&q) && !q.is_empty(), recent_rank(&recent, &n), n)
        });
        v
    }

    /// app indices currently on screen
    fn visible(&self) -> Vec<usize> {
        self.matches().into_iter().skip(self.scroll).take(TILES).collect()
    }

    fn tile_rect(&self, pop: [f32; 4], i: usize) -> [f32; 4] {
        let u = self.ui;
        rr([pop[0] + (16.0 + (i % COLS) as f32 * 88.0) * u, pop[1] + (44.0 + (i / COLS) as f32 * 92.0) * u, 88.0 * u, 90.0 * u])
    }

    unsafe fn scroll_by(&mut self, down: bool) {
        let n = self.matches().len();
        if down && self.scroll + TILES < n {
            self.scroll += COLS;
        } else if !down {
            self.scroll = self.scroll.saturating_sub(COLS);
        }
        self.build_popup();
        self.dirty = true;
        self.wake();
    }

    fn body_top(&self) -> f32 {
        self.win_h as f32 - (MARGIN_BOTTOM + BODY_H) * self.ui
    }

    fn body_x(&self) -> (f32, f32) {
        let bw = self.dock_w * self.ui;
        ((self.win_w as f32 - bw) / 2.0, bw)
    }

    /// open apps (running) live on the right, the rest of the pinned apps on the left
    fn left_count(&self) -> usize {
        self.items.iter().filter(|i| i.hwnd.is_none()).count()
    }

    fn has_div(&self) -> bool {
        false // closed and open apps share one row
    }

    /// left edge of every icon slot (no animation offsets)
    fn app_lefts(&self) -> Vec<f32> {
        let u = self.ui;
        let (bx, _) = self.body_x();
        let (first, _, pitch) = self.strip();
        (0..self.items.len()).map(|i| bx + (APPS_X + (i as f32 - first as f32) * pitch + (pitch - ICON) / 2.0) * u).collect()
    }

    fn app_centers(&self) -> Vec<f32> {
        let u = self.ui;
        self.app_lefts().into_iter().map(|x| x + ICON * u / 2.0).collect()
    }

    fn layout(&self) -> Lay {
        let u = self.ui;
        let (bx, bw) = self.body_x();
        let by = self.body_top() + self.slide * (BODY_H + MARGIN_BOTTOM + 6.0) * u;
        let body = [bx, by, bw, BODY_H * u];

        let base = by + 48.0 * u;
        let lefts = self.app_lefts();
        let area = self.dock_w - body_w_design(0, false); // width the app icons share
        let (first, shown, _) = self.strip();
        let mut apps = Vec::new();
        let mut bars = Vec::new();
        let mut seps = Vec::new();
        let line = (u.round()).max(1.0);
        for (i, it) in self.items.iter().enumerate() {
            let dragged = self.dragging && self.drag_item == Some(i);
            if !dragged && (i < first || i >= first + shown) {
                apps.push([-9999.0, 0.0, 0.0, 0.0]); // scrolled out of view
                continue;
            }
            let cx = if dragged { self.drag_cx } else { lefts[i] + it.dx + ICON * u / 2.0 };
            let wd = ICON * u * it.scale;
            // hovered icons rise as well as grow
            let lift = if dragged { 8.0 * u } else { (it.scale - 1.0).max(0.0) * 22.0 * u };
            apps.push(rr([cx - wd / 2.0, base - wd - lift, wd, wd]));
            if it.hwnd.is_some() {
                bars.push(rr([cx - 9.0 * u, by + 54.0 * u, 18.0 * u, 3.0 * u]));
            }
        }
        if self.has_div() {
            let lc = self.left_count();
            seps.push(rr([lefts[lc - 1] + ICON * u + 8.0 * u, by + 15.0 * u, line, 34.0 * u]));
        }
        // search / M logo at the very start, then a separator, then the apps
        let search = rr([bx + PAD * u, by + 10.0 * u, SEARCH_W * u, 44.0 * u]);
        seps.push(rr([bx + (PAD + SEARCH_W) * u + 8.0 * u, by + 15.0 * u, line, 34.0 * u]));
        // after the apps: separator, background-apps button, time, show-desktop strip
        let mut x = bx + (APPS_X + area) * u;
        seps.push(rr([x + 8.0 * u, by + 15.0 * u, line, 34.0 * u]));
        x += SEP_W * u;
        let tray = rr([x, by + 10.0 * u, TRAY_W * u, 44.0 * u]);
        x += TRAY_W * u;
        let clock = rr([x, by + 4.0 * u, CLOCK_W * u, 56.0 * u]);
        x += CLOCK_W * u;
        let desk = rr([x + 4.0 * u, by + 10.0 * u, 16.0 * u, 44.0 * u]);
        // music, wifi, sound, bluetooth and notifications now live in the top island
        let (media, prev, play, next, qs, bell) = (OFF, OFF, OFF, OFF, OFF, OFF);
        let (pw, ph) = (self.popup_size().0 * u, self.popup_size().1 * u);
        let popup_y = self.win_h as f32 - (MARGIN_BOTTOM + BODY_H + POPUP_GAP) * u - ph;
        let anchor = match self.popup {
            Popup::Wifi => qs[0] + qs[2] * 0.5 / self.qs_n as f32,
            Popup::Sound => qs[0] + qs[2] * 1.5 / self.qs_n as f32,
            Popup::Menu => self.menu_x,
            Popup::Tray => tray[0] + tray[2] / 2.0,
            _ => self.win_w as f32 / 2.0,
        };
        // clamp() panics when min > max (happens when the window is the tiny locked button), so keep min <= max
        let px_max = (self.win_w as f32 - pw - MARGIN_X * u / 2.0).max(0.0);
        let px_min = (MARGIN_X * u / 2.0).min(px_max);
        let px = (anchor - pw / 2.0).clamp(px_min, px_max);
        let popup = rr([px, popup_y, pw, ph]);
        let pbtn: Vec<[f32; 4]> = self.btn_rects()
            .iter()
            .map(|r| rr([popup[0] + r[0] * u, popup[1] + r[1] * u, r[2] * u, r[3] * u]))
            .collect();
        Lay { body, apps, bars, seps, search, media, prev, play, next, clock, qs, bell, desk, tray, popup, pbtn }
    }

    fn zone_at(&self, x: f32, y: f32) -> Option<Zone> {
        let l = self.layout();
        if !matches!(self.popup, Popup::None) {
            if let Some(i) = l.pbtn.iter().position(|r| inside(r, x, y)) {
                return Some(Zone::PopupBtn(i));
            }
            if matches!(self.popup, Popup::Apps) {
                if let Some(i) = (0..self.visible().len()).find(|&i| inside(&self.tile_rect(l.popup, i), x, y)) {
                    return Some(Zone::Tile(i));
                }
            }
            if inside(&l.popup, x, y) {
                return None;
            }
        }
        let edge = 12.0 * self.ui;
        if inside(&l.body, x, y) && (x < l.body[0] + edge || x > l.body[0] + l.body[2] - edge) {
            return Some(Zone::Grip);
        }
        if inside(&[l.search[0], l.search[1], 42.0 * self.ui, l.search[3]], x, y) {
            return Some(Zone::MLogo);
        }
        if let Some(i) = l.apps.iter().position(|r| inside(r, x, y)) {
            return Some(Zone::App(i));
        }
        if inside(&l.prev, x, y) {
            return Some(Zone::Prev);
        }
        if inside(&l.play, x, y) {
            return Some(Zone::Play);
        }
        if inside(&l.next, x, y) {
            return Some(Zone::Next);
        }
        if inside(&l.search, x, y) {
            return Some(Zone::Search);
        }
        if inside(&l.clock, x, y) {
            return Some(Zone::Clock);
        }
        if inside(&l.tray, x, y) {
            return Some(Zone::Tray);
        }
        if inside(&l.qs, x, y) {
            return Some(Zone::Qs);
        }
        if inside(&l.bell, x, y) {
            return Some(Zone::Bell);
        }
        if inside(&l.desk, x, y) {
            return Some(Zone::Desk);
        }
        None
    }

    fn hover_active(&self) -> bool {
        self.mx > -500.0 && self.my >= self.body_top() - 50.0 * self.ui
    }

    fn update_scales(&mut self, dt: f32) -> bool {
        let (dragging, drag_item) = (self.dragging, self.drag_item);
        let hover = self.hover_active() && !self.hidden && !dragging;
        let centers = self.app_centers();
        let (mx, sigma) = (self.mx, SIGMA * self.ui);
        let k = 1.0 - (-dt * 18.0).exp();
        let kd = 1.0 - (-dt * 16.0).exp();
        let mut anim = dragging;
        for (i, it) in self.items.iter_mut().enumerate() {
            let t = if dragging {
                if drag_item == Some(i) { 1.15 } else { 1.0 }
            } else if hover {
                let d = (mx - centers[i]) / sigma;
                1.0 + (MAX_SCALE - 1.0) * (-d * d).exp()
            } else {
                1.0
            };
            let d = t - it.scale;
            if d.abs() > 0.002 {
                it.scale += d * k;
                anim = true;
            } else {
                it.scale = t;
            }
            if it.dx != 0.0 {
                it.dx -= it.dx * kd;
                if it.dx.abs() < 0.5 {
                    it.dx = 0.0;
                }
                anim = true;
            }
        }
        anim
    }

    unsafe fn update_region(&mut self, mode: u8) {
        if mode == self.region_mode {
            return;
        }
        let u = self.ui;
        let (bx, bw) = self.body_x();
        let wh = self.win_h;
        let rgn = match mode {
            0 => CreateRectRgn((bx - 3.0) as i32, wh - (4.0 * u).round() as i32, (bx + bw + 3.0).ceil() as i32, wh),
            1 => CreateRectRgn((bx - 3.0).floor() as i32, (self.body_top() - 3.0).floor() as i32, (bx + bw + 3.0).ceil() as i32, wh),
            3 => {
                let body = CreateRectRgn((bx - 3.0).floor() as i32, (self.body_top() - 3.0).floor() as i32, (bx + bw + 3.0).ceil() as i32, wh);
                let pr = self.layout().popup;
                let pop = CreateRectRgn(pr[0] as i32, pr[1] as i32, (pr[0] + pr[2]) as i32, (pr[1] + pr[3]) as i32);
                CombineRgn(body, body, pop, RGN_OR);
                let _ = DeleteObject(HGDIOBJ(pop.0));
                body
            }
            _ => CreateRectRgn(0, 0, self.win_w, wh),
        };
        SetWindowRgn(self.hwnd, rgn, false);
        self.region_mode = mode;
    }

    unsafe fn set_interval(&mut self, ms: u32) {
        if ms != self.interval {
            SetTimer(self.hwnd, TIMER_FRAME, ms, None);
            self.interval = ms;
        }
    }

    unsafe fn wake(&mut self) {
        self.set_interval(16);
    }

    unsafe fn tick(&mut self) {
        if self.paused {
            return;
        }
        self.poll_update();
        if let Some(found) = self.wifi_rx.as_ref().and_then(|r| r.try_recv().ok()) {
            self.nets = found;
            self.wifi_rx = None;
            if let Some(i) = self.isl.as_mut() {
                i.rebuild = true;
                i.dirty = true;
            }
            if matches!(self.popup, Popup::Wifi) {
                self.build_popup();
                self.apply_size();
            }
        }
        if let Some(found) = self.tray_rx.as_ref().and_then(|r| r.try_recv().ok()) {
            self.tray_apps = found;
            self.tray_rx = None;
            if matches!(self.popup, Popup::Tray) {
                self.build_popup();
                self.apply_size();
            }
        }
        // a click anywhere outside closes the wifi / sound panel
        let fly = matches!(self.popup, Popup::Wifi | Popup::Sound | Popup::Menu | Popup::Tray);
        if fly && GetAsyncKeyState(1) as u16 & 0x8001 != 0 && self.mx < -500.0 && !self.sliding {
            self.set_popup(Popup::None);
        }
        if self.search_active {
            let on = (self.caret_t.elapsed().as_millis() / 530) % 2 == 0;
            if on != self.caret_on {
                self.caret_on = on;
                self.dirty = true;
            }
        }
        let now = Instant::now();
        let dt = now.duration_since(self.last).as_secs_f32().min(0.1);
        self.last = now;

        if self.puck || self.lmode {
            let (ox, oy) = (self.win_x() - self.mon.left, self.win_y() - self.mon.top);
            let bd = self.gfx.poll_backdrop(ox, oy);
            if bd || self.dirty {
                self.dirty = false;
                self.render();
            }
            self.set_interval(if bd || self.puck_grab.is_some() { 16 } else if self.lmode { 33 } else { 100 });
            return;
        }

        // slide in / out
        let mouse_in = self.mx > -500.0;
        let want_hide = !self.resizing && self.autohide && !mouse_in && !self.menu_open && !self.dragging && !self.search_active && matches!(self.popup, Popup::None) && now >= self.hide_at;
        let target = if want_hide { 1.0 } else { 0.0 };
        let mut anim = self.update_scales(dt);
        let d = target - self.slide;
        if d.abs() > 0.002 {
            self.slide += d * (1.0 - (-dt * 14.0).exp());
            anim = true;
        } else if self.slide != target {
            self.slide = target;
            self.dirty = true;
        }
        let hidden = self.slide >= 0.999;
        // the top island borrows this capture while it is open
        let isl_live = self.gfx.extra.is_some() && self.isl.as_ref().map_or(false, |i| i.shown && (i.open > 0.0 || i.want));
        let isl_start = isl_live && self.isl.as_ref().map_or(false, |i| !i.cap);
        if let Some(i) = self.isl.as_mut() {
            i.cap = isl_live;
        }
        if isl_start {
            self.gfx.dup = None; // fresh capture -> first frame arrives straight away
            self.gfx.ensure_dup();
        }
        if hidden != self.hidden {
            self.hidden = hidden;
            self.dirty = true;
            if hidden {
                if !isl_live {
                    self.gfx.dup = None; // stop capturing the desktop while the dock is away
                }
            } else {
                self.gfx.ensure_dup();
            }
        }
        if isl_live {
            self.gfx.ensure_dup();
        } else if self.hidden && self.gfx.dup.is_some() {
            self.gfx.dup = None;
        }

        let mut bd = false;
        if !self.hidden || isl_live {
            let (ox, oy) = (self.win_x() - self.mon.left, self.win_y() - self.mon.top);
            bd = self.gfx.poll_backdrop(ox, oy);
        }
        if bd && isl_live {
            if let Some(i) = self.isl.as_mut() {
                i.dirty = true;
            }
        }
        if anim || bd || self.dirty {
            self.dirty = false;
            self.render();
        }

        let want_fast = anim || (self.hover_active() && !self.hidden) || (self.autohide && !self.hidden) || self.search_active;
        let popup_open = !matches!(self.popup, Popup::None);
        let mode = if self.hidden { 0 } else if want_fast { 2 } else if popup_open { 3 } else { 1 };
        self.update_region(mode);
        let ms = if want_fast { 16 } else if fly || isl_live { 30 } else if self.hidden { 250 } else { 100 };
        self.set_interval(ms);
    }

    fn win_x(&self) -> i32 {
        if self.lmode {
            return self.mon.left + ((self.mon.right - self.mon.left) - self.win_w) / 2;
        }
        if self.puck {
            return self.puck_pos.0;
        }
        self.mon.left + ((self.mon.right - self.mon.left) - self.win_w) / 2
    }
    fn win_y(&self) -> i32 {
        if self.lmode {
            return self.mon.top + (self.mon.bottom - self.mon.top) / 5;
        }
        if self.puck {
            return self.puck_pos.1;
        }
        self.mon.bottom - self.win_h
    }

    unsafe fn render(&mut self) {
        let l = self.layout();
        let u = self.ui;
        let g = &self.gfx;
        let Some(rtv) = g.rtv.clone() else { return };
        let ctx = &g.ctx;
        let (w, h) = (self.win_w as f32, self.win_h as f32);
        ctx.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None::<&ID3D11DepthStencilView>);
        ctx.ClearRenderTargetView(&rtv, &[0.0, 0.0, 0.0, 0.0]);
        let full = self.puck || self.lmode;
        let area = if full { [0.0, 0.0, w, h] } else { l.body };
        let radius = if self.lmode { 22.0 * u } else if self.puck { w / 2.0 } else { RADIUS * u };
        winblur::place(self.hwnd, area, radius, winblur::on() && !self.hidden);
        if self.hidden {
            let _ = g.sc.Present(1, DXGI_PRESENT(0));
            return;
        }
        ctx.RSSetViewports(Some(&[D3D11_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: w, Height: h, MinDepth: 0.0, MaxDepth: 1.0 }]));
        ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
        ctx.VSSetShader(&g.vs, None);
        ctx.PSSetSamplers(0, Some(&[Some(g.samp.clone())]));
        let bf = [0.0f32; 4];
        ctx.OMSetBlendState(&g.blend, Some(&bf), 0xffff_ffff);
        ctx.VSSetConstantBuffers(0, Some(&[Some(g.cb.clone())]));
        ctx.PSSetConstantBuffers(0, Some(&[Some(g.cb.clone())]));

        let mouse = if self.mx > -500.0 { self.mx } else { -1.0 };
        let mut cb = CB {
            rect: [0.0, 0.0, w, h],
            win: [w, h, 0.0, 0.0],
            body: if self.puck || self.lmode { [0.0, 0.0, w, h] } else { l.body },
            opts: [if self.lmode { 22.0 * u } else if self.puck { w / 2.0 } else { RADIUS * u }, if self.light { 1.0 } else { 0.0 }, if winblur::on() { 2.0 } else if g.has_bd { 1.0 } else { 0.0 }, mouse],
            tint: user_tint(),
            rimc: user_rim(),
        };
        // glass
        g.set_cb(&cb);
        ctx.PSSetShader(&g.ps_glass, None);
        ctx.PSSetShaderResources(0, Some(&[g.backdrop_srv.clone()]));
        ctx.Draw(4, 0);

        if self.lmode {
            ctx.PSSetShader(&g.ps_pill, None);
            let mut bar = |r: [f32; 4], radius: f32, fill: f32| {
                cb.rect = rr(r);
                cb.opts = [radius, fill, 0.0, 0.0];
                g.set_cb(&cb);
                ctx.Draw(4, 0);
            };
            bar([18.0 * u, LHEAD * u - 2.0, w - 36.0 * u, u.max(1.0)], 0.0, 0.22);
            if !self.hits.is_empty() {
                let y = LHEAD + 4.0 + (self.sel - self.top) as f32 * LROW;
                bar([8.0 * u, y * u, w - 16.0 * u, (LROW - 2.0) * u], 12.0 * u, 0.16);
            }
            for i in 0..self.hit_icons.len() {
                bar([(LW - 68.0) * u, (LHEAD + 4.0 + i as f32 * LROW + 18.0) * u, 50.0 * u, 22.0 * u], 6.0 * u, 0.1);
            }
            if self.caret_on {
                bar([22.0 * u + self.caret_x, 20.0 * u, u.max(1.0), 26.0 * u], 0.0, 0.95);
            }
            ctx.PSSetShader(&g.ps_icon, None);
            let mut quad = |s: &ID3D11ShaderResourceView, r: [f32; 4]| {
                cb.rect = rr(r);
                g.set_cb(&cb);
                ctx.PSSetShaderResources(0, Some(&[Some(s.clone())]));
                ctx.Draw(4, 0);
            };
            if let Some(t) = &self.tex.popup {
                quad(t, [0.0, 0.0, w, h]);
            }
            for (i, icon) in self.hit_icons.iter().enumerate() {
                if let Some(s) = icon {
                    quad(s, [22.0 * u, (LHEAD + 4.0 + i as f32 * LROW + 13.0) * u, 32.0 * u, 32.0 * u]);
                }
            }
            let _ = g.sc.Present(1, DXGI_PRESENT(0));
            return;
        }
        if self.puck {
            if let Some(m) = &self.tex.m {
                let ms = (26.0 * u).round();
                cb.rect = rr([(w - ms) / 2.0, (h - ms) / 2.0, ms, ms]);
                g.set_cb(&cb);
                ctx.PSSetShader(&g.ps_icon, None);
                ctx.PSSetShaderResources(0, Some(&[Some(m.clone())]));
                ctx.Draw(4, 0);
            }
            let _ = g.sc.Present(1, DXGI_PRESENT(0));
            return;
        }

        // pills, separators, hover highlights
        ctx.PSSetShader(&g.ps_pill, None);
        let pill = |cb: &mut CB, r: [f32; 4], radius: f32, fill: f32, ring: f32| {
            cb.rect = r;
            cb.opts = [radius, fill, ring, 0.0];
            g.set_cb(cb);
            ctx.Draw(4, 0);
        };
        let hv = self.hover;
        pill(&mut cb, l.search, 20.0 * u, if self.search_active { 0.28 } else if hv == Some(Zone::Search) || hv == Some(Zone::MLogo) { 0.24 } else { 0.14 }, 0.22);
        pill(&mut cb, l.qs, 20.0 * u, if hv == Some(Zone::Qs) { 0.24 } else { 0.14 }, 0.22);
        if hv == Some(Zone::Clock) {
            pill(&mut cb, l.clock, 14.0 * u, 0.10, 0.0);
        }
        if hv == Some(Zone::Bell) {
            pill(&mut cb, l.bell, 14.0 * u, 0.12, 0.0);
        }
        if hv == Some(Zone::Tray) || matches!(self.popup, Popup::Tray) {
            pill(&mut cb, l.tray, 12.0 * u, 0.14, 0.0);
        }
        for (z, r) in [(Zone::Prev, l.prev), (Zone::Play, l.play), (Zone::Next, l.next)] {
            if hv == Some(z) {
                pill(&mut cb, r, 12.0 * u, 0.18, 0.0);
            }
        }
        // show-desktop strip: faint edge line, filled on hover
        pill(&mut cb, l.desk, 4.0 * u, if hv == Some(Zone::Desk) { 0.22 } else { 0.05 }, 0.18);
        for gx in [l.body[0] + 5.0 * u, l.body[0] + l.body[2] - 8.0 * u] {
            let a = if hv == Some(Zone::Grip) || self.resizing { 0.8 } else { 0.22 };
            pill(&mut cb, rr([gx, l.body[1] + 22.0 * u, 3.0 * u, 20.0 * u]), 1.5 * u, a, 0.0);
        }
        for s in l.seps.iter() {
            pill(&mut cb, *s, 0.0, 0.22, 0.0);
        }

        // textures: M logo, texts, glyphs
        ctx.PSSetShader(&g.ps_icon, None);
        let quad = |cb: &mut CB, srv: &Option<ID3D11ShaderResourceView>, r: [f32; 4]| {
            if let Some(s) = srv {
                cb.rect = r;
                g.set_cb(cb);
                ctx.PSSetShaderResources(0, Some(&[Some(s.clone())]));
                ctx.Draw(4, 0);
            }
        };
        let ms = 26.0 * u;
        quad(&mut cb, &self.tex.m, rr([l.search[0] + 12.0 * u, l.search[1] + (l.search[3] - ms) / 2.0, ms, ms]));
        let tw = ((SEARCH_W - 46.0) * u).round();
        quad(&mut cb, &self.tex.search, rr([l.search[0] + 46.0 * u, l.search[1], tw, l.search[3]]));
        quad(&mut cb, &self.tex.media, l.media);
        quad(&mut cb, &self.tex.clock, l.clock);
        quad(&mut cb, &self.tex.qs, l.qs);
        quad(&mut cb, &self.tex.bell, l.bell);
        quad(&mut cb, &self.tex.tray, l.tray);
        let dragged = if self.dragging { self.drag_item } else { None };
        for (i, (it, r)) in self.items.iter().zip(l.apps.iter()).enumerate() {
            if dragged != Some(i) {
                quad(&mut cb, &it.srv, *r);
            }
        }
        if let Some(i) = dragged {
            if let (Some(it), Some(r)) = (self.items.get(i), l.apps.get(i)) {
                quad(&mut cb, &it.srv, *r); // the icon you hold floats on top
            }
        }

        // running-app bars
        ctx.PSSetShader(&g.ps_pill, None);
        for b in l.bars.iter() {
            pill(&mut cb, *b, 1.6 * u, 0.95, 0.0);
        }
        // scroll bar, only when the apps don't all fit
        let (first, shown, _) = self.strip();
        let n = self.items.len();
        if n > shown {
            let (x, w, y) = (l.body[0] + PAD * u, (self.dock_w - body_w_design(0, false)) * u, l.body[1] + 59.0 * u);
            pill(&mut cb, rr([x, y, w, 3.0 * u]), 1.5 * u, 0.14, 0.0);
            pill(&mut cb, rr([x + w * first as f32 / n as f32, y, w * shown as f32 / n as f32, 3.0 * u]), 1.5 * u, 0.7, 0.0);
        }
        if self.search_active && self.caret_on {
            let line = u.round().max(1.0);
            pill(&mut cb, rr([l.search[0] + 46.0 * u + self.caret_x, l.search[1] + 12.0 * u, line, 20.0 * u]), 0.0, 0.95, 0.0);
        }
        // update / message popup above the dock
        if !matches!(self.popup, Popup::None) {
            cb.rect = [0.0, 0.0, w, h];
            cb.body = l.popup;
            cb.opts = [22.0 * u, if self.light { 1.0 } else { 0.0 }, if g.has_bd { 1.0 } else { 0.0 }, mouse];
            g.set_cb(&cb);
            ctx.PSSetShader(&g.ps_glass, None);
            ctx.PSSetShaderResources(0, Some(&[g.backdrop_srv.clone()]));
            ctx.Draw(4, 0);
            ctx.PSSetShader(&g.ps_pill, None);
            for (i, r) in l.pbtn.iter().enumerate() {
                let hov = hv == Some(Zone::PopupBtn(i));
                let plain = if hov { 0.26 } else { 0.14 };
                match self.popup {
                    Popup::Sound if i == 1 => {
                        let (x, w, mid) = (r[0] + 8.0 * u, r[2] - 16.0 * u, r[1] + r[3] / 2.0);
                        pill(&mut cb, rr([x, mid - 3.0 * u, w, 6.0 * u]), 3.0 * u, 0.2, 0.0);
                        pill(&mut cb, rr([x, mid - 3.0 * u, w * self.vol.0, 6.0 * u]), 3.0 * u, 0.85, 0.0);
                        pill(&mut cb, rr([x + w * self.vol.0 - 8.0 * u, mid - 8.0 * u, 16.0 * u, 16.0 * u]), 8.0 * u, 1.0, 0.0);
                    }
                    Popup::Wifi if i < self.nets.len() => {
                        let a = if self.nets[i].2 { 0.24 } else if hov { 0.16 } else { 0.0 };
                        pill(&mut cb, *r, 14.0 * u, a, 0.0);
                    }
                    Popup::Menu => pill(&mut cb, *r, 10.0 * u, if hov { 0.2 } else { 0.0 }, 0.0),
                    Popup::Tray => pill(&mut cb, *r, 12.0 * u, if hov { 0.2 } else { 0.0 }, 0.0),
                    Popup::Wifi | Popup::Sound => pill(&mut cb, *r, 16.0 * u, plain, 0.22),
                    _ => pill(&mut cb, *r, 17.0 * u, if i == 0 { plain + 0.12 } else { plain }, 0.22),
                }
            }
            if let Some(Zone::Tile(i)) = hv {
                pill(&mut cb, self.tile_rect(l.popup, i), 14.0 * u, 0.16, 0.0);
            }
            ctx.PSSetShader(&g.ps_icon, None);
            quad(&mut cb, &self.tex.popup, l.popup);
            if matches!(self.popup, Popup::Tray) {
                for (i, srv) in self.tray_icons.iter().enumerate() {
                    if let Some(r) = l.pbtn.get(i) {
                        quad(&mut cb, srv, rr([r[0] + (r[2] - 28.0 * u) / 2.0, r[1] + (r[3] - 28.0 * u) / 2.0, 28.0 * u, 28.0 * u]));
                    }
                }
            }
            if matches!(self.popup, Popup::Apps) {
                for (i, srv) in self.tiles.iter().enumerate() {
                    let r = self.tile_rect(l.popup, i);
                    quad(&mut cb, srv, rr([r[0] + 28.0 * u, r[1] + 12.0 * u, 32.0 * u, 32.0 * u]));
                }
            }
        }
        let _ = g.sc.Present(1, DXGI_PRESENT(0));
    }

    unsafe fn icon_for(&mut self, path: &str) -> Option<ID3D11ShaderResourceView> {
        if let Some(v) = self.icon_cache.get(path) {
            return v.clone();
        }
        let v = make_icon_srv(&self.gfx.dev, path);
        self.icon_cache.insert(path.to_string(), v.clone());
        v
    }

    // ------------------------------------------------ textures
    unsafe fn build_static(&mut self) {
        let u = self.ui;
        let s = |v: f32| (v * u).round() as i32;
        let dev = self.gfx.dev.clone();
        let msz = s(26.0).max(8) as usize;
        let mut mpx = raster_m(msz);
        if text_black() {
            for p in mpx.chunks_mut(4) {
                p[0] = 0;
                p[1] = 0;
                p[2] = 0;
            }
        }
        self.tex.m = srv_from_pixels(&dev, msz as u32, msz as u32, &mpx);
        self.build_search();
        let f = |hdc: HDC| {
            dt(hdc, "\u{1F514}", w!("Segoe UI Symbol"), s(21.0), 400, 255,
               RECT { left: 0, top: 0, right: s(BELL_W), bottom: s(44.0) },
               DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
        };
        self.tex.bell = text_tex(&dev, s(BELL_W), s(44.0), &f);
        let ft = |hdc: HDC| {
            dt(hdc, "\u{E70E}", w!("Segoe Fluent Icons"), s(14.0), 400, 255,
               RECT { left: 0, top: 0, right: s(TRAY_W), bottom: s(44.0) },
               DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
        };
        self.tex.tray = text_tex(&dev, s(TRAY_W), s(44.0), &ft);
        self.build_qs();
        self.build_clock();
        self.build_media();
    }

    unsafe fn build_search(&mut self) {
        let u = self.ui;
        let s = |v: f32| (v * u).round() as i32;
        let (tw, th) = (s(SEARCH_W - 46.0), s(44.0));
        let q = String::from_utf16_lossy(&self.query);
        let (text, gray) = if !q.is_empty() {
            (q.clone(), 255u8)
        } else if self.search_active {
            ("Type /checkupd or search\u{2026}".to_string(), 150u8)
        } else {
            ("Search apps, files, web\u{2026}".to_string(), 210u8)
        };
        let wpx = if q.is_empty() { 0 } else { text_w(&q, w!("Segoe UI"), s(15.0), 400) };
        let avail = tw - s(4.0);
        let overflow = wpx > avail;
        self.caret_x = if q.is_empty() { 0.0 } else if overflow { avail as f32 } else { wpx as f32 + 1.0 };
        let align = if overflow { DT_RIGHT } else { DT_LEFT };
        let right = if overflow { avail } else { tw };
        let f = |hdc: HDC| {
            dt(hdc, &text, w!("Segoe UI"), s(15.0), 400, gray, RECT { left: 0, top: 0, right, bottom: th },
               align | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX);
        };
        self.tex.search = text_tex(&self.gfx.dev, tw, th, &f);
    }

    unsafe fn begin_search(&mut self) {
        if self.search_active {
            return;
        }
        self.prev_fg = GetForegroundWindow();
        self.search_active = true;
        self.query.clear();
        self.caret_on = true;
        self.caret_t = Instant::now();
        let ex = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, ex & !(WS_EX_NOACTIVATE.0 as isize));
        let _ = SetForegroundWindow(self.hwnd);
        if GetForegroundWindow() != self.hwnd {
            // Windows sometimes refuses; a tap on Alt lets us through
            keybd_event(0x12, 0, KEYBD_EVENT_FLAGS(0), 0);
            keybd_event(0x12, 0, KEYEVENTF_KEYUP, 0);
            let _ = SetForegroundWindow(self.hwnd);
        }
        let _ = SetFocus(self.hwnd);
        if !matches!(self.popup, Popup::Downloading) {
            self.upd_gen += 1;
            self.apps = scan_apps();
            self.scroll = 0;
            self.set_popup(Popup::Apps);
        }
        self.build_search();
        self.dirty = true;
        self.wake();
    }

    unsafe fn end_search(&mut self, restore_focus: bool) {
        if !self.search_active {
            return;
        }
        self.search_active = false;
        self.query.clear();
        if matches!(self.popup, Popup::Apps | Popup::Launcher) {
            self.set_popup(Popup::None);
        }
        let ex = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, ex | WS_EX_NOACTIVATE.0 as isize);
        if restore_focus && !self.prev_fg.0.is_null() && IsWindow(self.prev_fg).as_bool() {
            let _ = SetForegroundWindow(self.prev_fg);
        }
        self.build_search();
        self.dirty = true;
        self.wake();
    }

    unsafe fn submit_search(&mut self) {
        if self.lmode {
            self.launcher_run(self.sel);
            return;
        }
        let text = String::from_utf16_lossy(&self.query).trim().to_string();
        if text.is_empty() {
            self.end_search(true);
        } else if text.starts_with('/') {
            let t = text.to_lowercase();
            let full = CMDS.iter().find(|c| c.0.starts_with(&t)).map(|c| c.0.to_string()).unwrap_or(t);
            self.end_search(true);
            self.run_command(&full);
        } else if let Some(&k) = self.matches().first() {
            let path = self.apps[k].1.clone();
            self.end_search(false);
            open_path(&path);
        } else {
            self.end_search(false);
            forward_to_windows_search(&text);
        }
    }

    unsafe fn run_command(&mut self, cmd: &str) {
        match cmd.to_lowercase().split_whitespace().next().unwrap_or("") {
            "/checkupd" => self.start_check(),
            "/off" => {
                set_taskbar(true);
                restore_work_area();
                let _ = PostMessageW(self.hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            "/ls" => {
                let list = optimizer_list();
                if list.is_empty() {
                    self.set_popup(Popup::Message("Nothing turned off".into(), "Use /optimize first.".into()));
                } else {
                    self.set_popup(Popup::OptList(list));
                }
            }
            "/optimize" => {
                if cmd.to_lowercase().contains("undo") {
                    self.start_optimize(false);
                } else {
                    self.ask_optimize();
                }
            }
            _ => self.set_popup(Popup::Message("Unknown command".into(), "Type / to see all commands.".into())),
        }
    }

    // ------------------------------------------------ optimizer
    unsafe fn ask_optimize(&mut self) {
        let mut on: Vec<&str> = OPT_TARGETS.iter().filter(|(n, _)| svc_reg(n).map(|x| x.0 != 4).unwrap_or(false)).map(|(_, l)| *l).collect();
        on.push("background apps (widgets, Phone Link, OneDrive, Game Bar, Flow)");
        self.set_popup(Popup::Optimize(format!("{}. Undo anytime.", on.join(", "))));
    }

    /// the top panel redraws its switches
    fn island_stale(&mut self) {
        if let Some(i) = self.isl.as_mut() {
            i.rebuild = true;
        }
    }

    unsafe fn start_optimize(&mut self, apply: bool) {
        let Ok(exe) = std::env::current_exe() else { return };
        let dir = data_dir();
        let _ = std::fs::remove_file(dir.join("optimizer-result.txt"));
        let file = wide(&exe.to_string_lossy());
        let params = wide(&format!("--optimize {} \"{}\"", if apply { "apply" } else { "undo" }, dir.display()));
        let mut sei = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS,
            lpVerb: w!("runas"),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(params.as_ptr()),
            nShow: SW_HIDE.0,
            ..Default::default()
        };
        if ShellExecuteExW(&mut sei).is_err() {
            self.set_popup(Popup::Message("Cancelled".into(), "Windows needs your OK (admin) to change services.".into()));
            return;
        }
        self.upd_gen += 1;
        let (g, tx, h) = (self.upd_gen, self.upd_tx.clone(), sei.hProcess.0 as isize);
        self.set_popup(Popup::Busy);
        std::thread::spawn(move || {
            let h = HANDLE(h as *mut c_void);
            WaitForSingleObject(h, 90_000);
            let _ = CloseHandle(h);
            let done = std::fs::read_to_string(dir.join("optimizer-result.txt"));
            let r = match done {
                Err(_) => UpResult::Msg("Not finished".into(), "Try again, or use /optimize undo.".into()),
                Ok(n) if apply => UpResult::Msg("Done".into(), format!("Turned off {n} services and {} apps. /ls opt shows them.", end_apps(&dir))),
                Ok(n) => UpResult::Msg("Restored".into(), format!("Put back {n} services and reopened {} apps.", restart_apps(&dir))),
            };
            let _ = tx.send((g, r));
        });
    }

    // ------------------------------------------------ popup + updates
    unsafe fn build_popup(&mut self) {
        if matches!(self.popup, Popup::None) {
            self.tex.popup = None;
            return;
        }
        let u = self.ui;
        let s = |v: f32| (v * u).round() as i32;
        let q = String::from_utf16_lossy(&self.query).trim().to_lowercase();
        if matches!(self.popup, Popup::Apps) && q.starts_with('/') {
            let list: Vec<(&str, &str)> = CMDS.iter().filter(|c| c.0.starts_with(&q)).copied().collect();
            self.tiles = Vec::new();
            let head = if list.is_empty() { "No such command" } else { "Commands (Enter runs the first one)" };
            let f = |hdc: HDC| {
                dt(hdc, head, w!("Segoe UI"), s(15.0), 600, 255, RECT { left: s(24.0), top: s(12.0), right: s(PANEL_W - 24.0), bottom: s(38.0) },
                   DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                for (i, c) in list.iter().enumerate() {
                    let y = 44.0 + i as f32 * 34.0;
                    dt(hdc, c.0, w!("Segoe UI"), s(15.0), 600, 255, RECT { left: s(24.0), top: s(y), right: s(160.0), bottom: s(y + 30.0) },
                       DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                    dt(hdc, c.1, w!("Segoe UI"), s(13.0), 400, 135, RECT { left: s(166.0), top: s(y), right: s(PANEL_W - 20.0), bottom: s(y + 30.0) },
                       DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX);
                }
            };
            self.tex.popup = text_tex(&self.gfx.dev, s(PANEL_W), s(PANEL_H), &f);
            return;
        }
        if matches!(self.popup, Popup::Apps) {
            let vis = self.visible();
            let mut tiles = Vec::new();
            let mut names = Vec::new();
            for &k in &vis {
                let (name, path) = self.apps[k].clone();
                tiles.push(self.icon_for(&path));
                names.push(name);
            }
            self.tiles = tiles;
            let head = if names.is_empty() { "No apps found. Enter searches Windows." } else if self.query.is_empty() { "All apps" } else { "Results (Enter opens the first)" };
            let f = |hdc: HDC| {
                dt(hdc, head, w!("Segoe UI"), s(15.0), 600, 255, RECT { left: s(24.0), top: s(12.0), right: s(PANEL_W - 24.0), bottom: s(38.0) },
                   DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                for (i, n) in names.iter().enumerate() {
                    let (x, y) = (16.0 + (i % COLS) as f32 * 88.0, 44.0 + (i / COLS) as f32 * 92.0);
                    dt(hdc, n, w!("Segoe UI"), s(12.0), 400, 235, RECT { left: s(x + 3.0), top: s(y + 54.0), right: s(x + 85.0), bottom: s(y + 88.0) },
                       DT_CENTER | DT_TOP | DT_WORDBREAK | DT_END_ELLIPSIS | DT_NOPREFIX);
                }
            };
            self.tex.popup = text_tex(&self.gfx.dev, s(PANEL_W), s(PANEL_H), &f);
            return;
        }
        if matches!(self.popup, Popup::Sound | Popup::Wifi) {
            let sound = matches!(self.popup, Popup::Sound);
            let (h, vol, nets, busy) = (self.popup_size().1, self.vol, self.nets.clone(), self.wifi_rx.is_some());
            let f = |hdc: HDC| {
                let text = |t: &str, face: PCWSTR, size: f32, r: [f32; 4], align: DRAW_TEXT_FORMAT| {
                    dt(hdc, t, face, s(size), 400, 255, RECT { left: s(r[0]), top: s(r[1]), right: s(r[0] + r[2]), bottom: s(r[1] + r[3]) },
                       align | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX);
                };
                let ui_font = w!("Segoe UI");
                text(if sound { "Volume" } else { "Wi-Fi" }, ui_font, 18.0, [20.0, 12.0, 200.0, 30.0], DT_LEFT);
                if sound {
                    let pct = if vol.1 { "Muted".to_string() } else { format!("{}%", (vol.0 * 100.0).round()) };
                    text(&pct, ui_font, 14.0, [210.0, 12.0, 100.0, 30.0], DT_RIGHT);
                    text(if vol.1 { "\u{E74F}" } else { "\u{E767}" }, w!("Segoe Fluent Icons"), 20.0, [14.0, 50.0, 42.0, 38.0], DT_CENTER);
                } else if nets.is_empty() {
                    let t = if busy { "Searching\u{2026}" } else { "No networks. Check Wi-Fi and Location access." };
                    text(t, ui_font, 13.0, [20.0, 46.0, 290.0, 34.0], DT_LEFT);
                }
                if !sound {
                    for (i, (name, signal, on)) in nets.iter().enumerate() {
                        let y = 46.0 + i as f32 * 38.0;
                        text(name, ui_font, 14.0, [24.0, y, 190.0, 34.0], DT_LEFT);
                        let right = if *on { "Connected".to_string() } else { format!("{signal}%") };
                        text(&right, ui_font, 12.0, [216.0, y, 90.0, 34.0], DT_RIGHT);
                    }
                }
                text(if sound { "Sound settings" } else { "Wi-Fi settings" }, ui_font, 14.0, [18.0, h - 46.0, POPUP_W - 36.0, 32.0], DT_CENTER);
            };
            self.tex.popup = text_tex(&self.gfx.dev, s(POPUP_W), s(h), &f);
            return;
        }
        if matches!(self.popup, Popup::Tray) {
            let apps = self.tray_apps.clone();
            let busy = self.tray_rx.is_some();
            let mut icons = Vec::new();
            for (_, path) in &apps {
                icons.push(self.icon_for(path));
            }
            self.tray_icons = icons;
            let h = self.popup_size().1;
            // icons only, like the Windows tray flyout; the text texture is just the empty message
            let f = |hdc: HDC| {
                if apps.is_empty() {
                    let t = if busy { "Looking\u{2026}" } else { "No tray icons found" };
                    dt(hdc, t, w!("Segoe UI"), s(13.0), 400, 200,
                       RECT { left: s(16.0), top: s(8.0), right: s(TRAY_PW - 16.0), bottom: s(56.0) },
                       DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                }
            };
            self.tex.popup = text_tex(&self.gfx.dev, s(TRAY_PW), s(h), &f);
            return;
        }
        if matches!(self.popup, Popup::Launcher) {
            self.launcher_textures();
            return;
        }
        if matches!(self.popup, Popup::Menu) {
            let (items, h) = (self.menu_items(), self.popup_size().1);
            let f = |hdc: HDC| {
                for (i, (label, _, on)) in items.iter().enumerate() {
                    let y = 8.0 + i as f32 * 32.0;
                    if *on {
                        dt(hdc, "\u{E73E}", w!("Segoe Fluent Icons"), s(13.0), 400, 255, RECT { left: s(14.0), top: s(y), right: s(38.0), bottom: s(y + 30.0) },
                           DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                    }
                    dt(hdc, label, w!("Segoe UI"), s(14.0), 400, 255, RECT { left: s(46.0), top: s(y), right: s(MENU_W - 14.0), bottom: s(y + 30.0) },
                       DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                }
            };
            self.tex.popup = text_tex(&self.gfx.dev, s(MENU_W), s(h), &f);
            return;
        }
        let (title, msg) = popup_text(&self.popup);
        let labels = popup_labels(&self.popup);
        let rects = popup_btn_design(&labels, popup_h(&self.popup));
        let f = |hdc: HDC| {
            dt(hdc, &title, w!("Segoe UI"), s(18.0), 600, 255, RECT { left: s(20.0), top: s(16.0), right: s(POPUP_W - 20.0), bottom: s(42.0) },
               DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX);
            dt(hdc, &msg, w!("Segoe UI"), s(13.0), 400, 200, RECT { left: s(20.0), top: s(46.0), right: s(POPUP_W - 20.0), bottom: s(popup_h(&self.popup) - 60.0) },
               DT_LEFT | DT_TOP | DT_WORDBREAK | DT_NOPREFIX);
            for (i, l) in labels.iter().enumerate() {
                let r = rects[i];
                dt(hdc, l, w!("Segoe UI"), s(14.0), 600, 255, RECT { left: s(r[0]), top: s(r[1]), right: s(r[0] + r[2]), bottom: s(r[1] + r[3]) },
                   DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
            }
        };
        self.tex.popup = text_tex(&self.gfx.dev, s(POPUP_W), s(popup_h(&self.popup)), &f);
    }

    unsafe fn set_popup(&mut self, p: Popup) {
        self.popup = p;
        self.build_popup();
        self.apply_size();
        self.dirty = true;
        self.wake();
    }

    unsafe fn start_check(&mut self) {
        self.upd_gen += 1;
        let (g, tx, repo) = (self.upd_gen, self.upd_tx.clone(), self.repo.clone());
        self.set_popup(Popup::Checking);
        std::thread::spawn(move || {
            let _ = tx.send((g, check_latest(&repo)));
        });
    }

    unsafe fn start_download(&mut self, url: String) {
        let exe = std::env::current_exe().ok();
        let installed = exe
            .as_ref()
            .and_then(|e| e.file_name())
            .map(|n| n.to_string_lossy().eq_ignore_ascii_case("MarshallFlow.exe"))
            .unwrap_or(false);
        if !installed {
            self.set_popup(Popup::Message("Can't update this copy".into(), "Updates only work in the installed app. Run install.bat first.".into()));
            return;
        }
        let dest = exe.unwrap().with_file_name("MarshallFlow.new.exe");
        self.upd_gen += 1;
        let (g, tx) = (self.upd_gen, self.upd_tx.clone());
        self.set_popup(Popup::Downloading);
        std::thread::spawn(move || {
            let _ = tx.send((g, download_to(&url, &dest)));
        });
    }

    unsafe fn apply_update(&mut self) {
        let Ok(exe) = std::env::current_exe() else { return };
        let new = exe.with_file_name("MarshallFlow.new.exe");
        let old = exe.with_file_name("MarshallFlow.old.exe");
        let _ = std::fs::remove_file(&old);
        if std::fs::rename(&exe, &old).is_err() {
            self.set_popup(Popup::Message("Update failed".into(), "Could not replace the app file.".into()));
            return;
        }
        if std::fs::rename(&new, &exe).is_err() {
            let _ = std::fs::rename(&old, &exe);
            self.set_popup(Popup::Message("Update failed".into(), "Could not put the new version in place.".into()));
            return;
        }
        let _ = std::process::Command::new(&exe).arg("--updated").spawn();
        let _ = DestroyWindow(self.hwnd);
    }

    unsafe fn poll_update(&mut self) {
        while let Ok((g, r)) = self.upd_rx.try_recv() {
            if g != self.upd_gen {
                continue;
            }
            match r {
                UpResult::Latest { tag, url } => {
                    let cur = env!("CARGO_PKG_VERSION");
                    if newer(&tag, cur) {
                        match url {
                            Some(u) => self.set_popup(Popup::Available { tag, url: u }),
                            None => self.set_popup(Popup::Message("Update found".into(), format!("{tag} is out, but MarshallFlow.exe is not attached to it yet."))),
                        }
                    } else {
                        self.set_popup(Popup::UpToDate(cur.to_string()));
                    }
                }
                UpResult::Msg(t, m) => {
                    self.island_stale();
                    self.set_popup(Popup::Message(t, m));
                }
                UpResult::Err(m) => self.set_popup(Popup::Message("Couldn't check for updates".into(), m)),
                UpResult::Downloaded => self.apply_update(),
                UpResult::DlErr(m) => self.set_popup(Popup::Message("Update failed".into(), m)),
            }
        }
    }

    unsafe fn popup_click(&mut self, i: usize) {
        match self.popup.clone() {
            Popup::Sound | Popup::Wifi if i == usize::MAX => self.set_popup(Popup::None),
            Popup::Menu => {
                let item = self.menu_items().get(i).copied();
                let target = self.menu_target.as_ref().and_then(|t| self.items.iter().position(|it| &it.path == t));
                let path = self.menu_target.clone();
                self.set_popup(Popup::None);
                if let Some((_, cmd, _)) = item {
                    match (cmd, path) {
                        // app / tray-icon commands work on the exe path
                        (1 | 2 | 20 | 21 | 22, Some(p)) => self.app_cmd(cmd, &p),
                        _ => self.on_command(cmd, target),
                    }
                }
            }
            Popup::Sound => match i {
                0 => {
                    if let Some(e) = endpoint() {
                        let _ = e.SetMute(!self.vol.1, std::ptr::null());
                    }
                    self.vol = volume();
                    self.build_popup();
                    self.dirty = true;
                }
                2 => {
                    self.set_popup(Popup::None);
                    open_path("ms-settings:sound");
                }
                _ => {}
            },
            Popup::Wifi => {
                if let Some(n) = self.nets.get(i) {
                    if !n.2 {
                        let name = n.0.clone();
                        self.wifi_scan(Some(name));
                    }
                } else {
                    self.set_popup(Popup::None);
                    open_path("ms-settings:network-wifi");
                }
            }
            Popup::Tray => {
                let app = self.tray_apps.get(i).cloned();
                self.set_popup(Popup::None);
                if let Some((_, path)) = app {
                    open_path(&path);
                }
            }
            Popup::Available { url, .. } if i == 0 => self.start_download(url),
            Popup::Power => {
                if i < 2 {
                    let _ = hidden_cmd("shutdown.exe", &[if i == 0 { "/r" } else { "/s" }, "/t", "0"]).spawn();
                }
                self.set_popup(Popup::None);
            }
            Popup::Optimize(_) if i == 0 => self.start_optimize(true),
            Popup::OptList(_) if i == 0 => self.start_optimize(false),
            Popup::Optimize(_) | Popup::OptList(_) | Popup::Available { .. } | Popup::Checking | Popup::UpToDate(_) | Popup::Message(..) => {
                self.upd_gen += 1; // ignore any answer still on its way
                self.set_popup(Popup::None);
            }
            _ => {}
        }
    }

    unsafe fn build_qs(&mut self) {
        let u = self.ui;
        let s = |v: f32| (v * u).round() as i32;
        let mut glyphs: Vec<String> = vec!["\u{E701}".into(), "\u{E767}".into(), "\u{E702}".into()];
        if let Some(b) = battery_glyph() {
            glyphs.push(b);
        }
        self.qs_key = format!("{:?}", battery());
        let n = glyphs.len() as i32;
        self.qs_n = glyphs.len();
        let (w, h) = (s(QS_W), s(44.0));
        let f = |hdc: HDC| {
            for (i, g) in glyphs.iter().enumerate() {
                let i = i as i32;
                dt(hdc, g, w!("Segoe Fluent Icons"), s(20.0), 400, 255,
                   RECT { left: w * i / n, top: 0, right: w * (i + 1) / n, bottom: h },
                   DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
            }
        };
        self.tex.qs = text_tex(&self.gfx.dev, w, h, &f);
    }

    unsafe fn build_clock(&mut self) {
        let u = self.ui;
        let s = |v: f32| (v * u).round() as i32;
        let (t, d) = clock_strings();
        self.clock_key = format!("{t}{d}");
        let f = |hdc: HDC| {
            dt(hdc, &t, w!("Segoe UI"), s(24.0), 600, 255,
               RECT { left: 0, top: s(6.0), right: s(CLOCK_W), bottom: s(34.0) },
               DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
            dt(hdc, &d, w!("Segoe UI"), s(13.0), 400, 190,
               RECT { left: 0, top: s(33.0), right: s(CLOCK_W), bottom: s(50.0) },
               DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
        };
        self.tex.clock = text_tex(&self.gfx.dev, s(CLOCK_W), s(56.0), &f);
    }

    unsafe fn build_media(&mut self) {
        let u = self.ui;
        let s = |v: f32| (v * u).round() as i32;
        let m = self.media.lock().map(|g| g.clone()).unwrap_or_default();
        self.media_key = format!("{}|{}|{}", m.title, m.artist, m.playing);
        let (title, artist) = if m.has { (m.title.clone(), m.artist.clone()) } else { ("Nothing playing".to_string(), String::new()) };
        let tg: u8 = if m.has { 255 } else { 150 };
        let bg: u8 = if m.has { 235 } else { 110 };
        let play = if m.playing { "\u{E769}" } else { "\u{E768}" };
        let f = |hdc: HDC| {
            let fl = DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX;
            dt(hdc, &title, w!("Segoe UI"), s(14.0), 600, tg, RECT { left: s(6.0), top: s(1.0), right: s(MEDIA_W - 6.0), bottom: s(19.0) }, fl);
            dt(hdc, &artist, w!("Segoe UI"), s(12.0), 400, 175, RECT { left: s(6.0), top: s(18.0), right: s(MEDIA_W - 6.0), bottom: s(34.0) }, fl);
            let bl = DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX;
            for (cx, g) in [(66.0, "\u{E892}"), (100.0, play), (134.0, "\u{E893}")] {
                dt(hdc, g, w!("Segoe Fluent Icons"), s(18.0), 400, bg,
                   RECT { left: s(cx - 14.0), top: s(33.0), right: s(cx + 14.0), bottom: s(57.0) }, bl);
            }
        };
        self.tex.media = text_tex(&self.gfx.dev, s(MEDIA_W), s(56.0), &f);
    }

    unsafe fn refresh_items(&mut self, force: bool) {
        if self.dragging {
            return;
        }
        let running = enum_running();
        let mut left: Vec<(String, bool, Option<HWND>)> = Vec::new();
        let mut right: Vec<(String, bool, Option<HWND>)> = Vec::new();
        for p in self.pinned.clone() {
            if !p.starts_with("shell:") && !Path::new(&p).exists() {
                continue;
            }
            let key = p.to_lowercase();
            match running.iter().find(|(rp, _)| rp.to_lowercase() == key) {
                Some(r) => right.push((p, true, Some(r.1))),
                None => left.push((p, true, None)),
            }
        }
        for (rp, h) in &running {
            let key = rp.to_lowercase();
            if !right.iter().any(|(p, _, _)| p.to_lowercase() == key) {
                right.push((rp.clone(), false, Some(*h)));
            }
        }
        // one order for every icon: a newly opened app goes to the right end, then stays where you drag it
        let was = |k: &str, open: bool| self.items.iter().any(|i| i.path.to_lowercase() == k && i.hwnd.is_some() == open);
        let mut order = self.run_order.clone();
        order.retain(|k| left.iter().chain(right.iter()).any(|x| x.0.to_lowercase() == *k));
        let closed: Vec<String> = left.iter().map(|x| x.0.to_lowercase()).collect();
        for (i, key) in closed.iter().enumerate() {
            // just closed (or new): back to its place among the pinned apps
            if was(key, true) || !order.contains(key) {
                order.retain(|k| k != key);
                let after = closed[..i].iter().rev().find_map(|p| order.iter().position(|k| k == p)).map(|p| p + 1);
                let before = closed[i + 1..].iter().find_map(|p| order.iter().position(|k| k == p));
                order.insert(after.or(before).unwrap_or(0), key.clone());
            }
        }
        for (p, _, _) in &right {
            let key = p.to_lowercase();
            if was(&key, false) || !order.contains(&key) {
                order.retain(|k| *k != key);
                order.push(key);
            }
        }
        let mut list = left;
        list.extend(right);
        list.sort_by_key(|(p, _, _)| order.iter().position(|k| *k == p.to_lowercase()).unwrap_or(usize::MAX));
        self.run_order = order;
        list.truncate(MAX_ITEMS);

        let same = list.len() == self.items.len()
            && list.iter().zip(self.items.iter()).all(|(a, b)| a.0 == b.path && a.1 == b.pinned && a.2.is_some() == b.hwnd.is_some());
        if same && !force {
            for (a, b) in list.iter().zip(self.items.iter_mut()) {
                b.hwnd = a.2;
            }
            return;
        }
        // remember where everything is so icons glide to their new place
        let wx = self.win_x() as f32;
        let lefts = self.app_lefts();
        let oldpos: HashMap<String, f32> = self.items.iter().zip(lefts.iter()).map(|(it, l)| (it.path.clone(), wx + l + it.dx)).collect();
        let old: HashMap<String, f32> = self.items.iter().map(|i| (i.path.clone(), i.scale)).collect();
        let mut items = Vec::new();
        for (p, pin, h) in list {
            let srv = self.icon_for(&p);
            let scale = old.get(&p).copied().unwrap_or(1.0);
            items.push(Item { path: p, pinned: pin, hwnd: h, srv, scale, dx: 0.0 });
        }
        self.items = items;
        self.apply_size();
        let wx = self.win_x() as f32;
        let nl = self.app_lefts();
        for (i, it) in self.items.iter_mut().enumerate() {
            if let Some(ox) = oldpos.get(&it.path) {
                let d = ox - (wx + nl[i]);
                if d.abs() > 1.0 {
                    it.dx = d;
                }
            }
        }
        self.dirty = true;
        if !self.hidden {
            self.wake();
        }
    }

    // ------------------------------------------------ drag to reorder
    unsafe fn drag_move(&mut self, mx: f32) {
        let Some(di) = self.drag_item else { return };
        let (u, n) = (self.ui, self.items.len());
        if di >= n {
            return;
        }
        let (g0, g1) = (0, n);
        let lefts = self.app_lefts();
        let half = ICON * u / 2.0;
        let (first, shown, pitch) = self.strip();
        let (g0, g1) = (g0.max(first), g1.min(first + shown));
        if g0 >= g1 {
            return;
        }
        self.drag_cx = mx.clamp(lefts[g0] + half, lefts[g1 - 1] + half);
        let mut best = di;
        let mut bd = f32::MAX;
        for k in g0..g1 {
            let d = (self.drag_cx - (lefts[k] + half)).abs();
            if d < bd {
                bd = d;
                best = k;
            }
        }
        if best != di {
            let pitch = pitch * u;
            let it = self.items.remove(di);
            self.items.insert(best, it);
            if best > di {
                for k in di..best {
                    self.items[k].dx += pitch;
                }
            } else {
                for k in best + 1..=di {
                    self.items[k].dx -= pitch;
                }
            }
            self.drag_item = Some(best);
        }
        self.dirty = true;
        self.wake();
    }

    unsafe fn drop_drag(&mut self) {
        let Some(di) = self.drag_item.take() else {
            self.dragging = false;
            return;
        };
        self.dragging = false;
        let (u, n) = (self.ui, self.items.len());
        if di < n {
            let lefts = self.app_lefts();
            self.items[di].dx = self.drag_cx - (lefts[di] + ICON * u / 2.0); // settle into the slot
            self.run_order = self.items.iter().map(|i| i.path.to_lowercase()).collect();
            if self.items[di].pinned {
                // remember the new place: next to the nearest pinned neighbour
                let path = self.items[di].path.to_lowercase();
                let next = self.items[di + 1..].iter().find(|i| i.pinned).map(|i| (i.path.to_lowercase(), 0));
                let anchor = next.or_else(|| self.items[..di].iter().rev().find(|i| i.pinned).map(|i| (i.path.to_lowercase(), 1)));
                let moved = self.pinned.iter().position(|p| p.to_lowercase() == path).map(|k| self.pinned.remove(k));
                if let (Some(m), Some((a, off))) = (moved, anchor) {
                    let pos = self.pinned.iter().position(|p| p.to_lowercase() == a).map(|k| k + off).unwrap_or(self.pinned.len());
                    self.pinned.insert(pos, m);
                    save_pinned(&self.pinned);
                }
            }
        }
        self.dirty = true;
        self.wake();
    }

    fn save_all(&self) {
        save_cfg(self.light, self.autohide, self.hide_taskbar);
    }

    fn wanted_area(&self) -> RECT {
        let mut wa = self.mon;
        if !self.autohide && !self.locked {
            wa.bottom -= ((BODY_H + MARGIN_BOTTOM) * self.ui).round() as i32; // dock stays visible: keep its space free
        }
        wa
    }

    /// maximize windows that have just opened (never ones you already had or resized)
    unsafe fn maximize_new(&mut self) {
        let mut wins: Vec<HWND> = Vec::new();
        let _ = EnumWindows(Some(enum_cb), LPARAM(&mut wins as *mut Vec<HWND> as isize));
        if let Some(seen) = &self.seen {
            if data_dir().join("maximize.txt").exists() {
                for &h in &wins {
                    let style = GetWindowLongPtrW(h, GWL_STYLE) as u32;
                    let resizable = style & WS_MAXIMIZEBOX.0 != 0 && style & WS_THICKFRAME.0 != 0;
                    if !seen.contains(&(h.0 as isize)) && h != self.hwnd && resizable && !IsIconic(h).as_bool() && !IsZoomed(h).as_bool() {
                        let _ = ShowWindow(h, SW_MAXIMIZE);
                    }
                }
            }
        }
        self.seen = Some(wins.iter().map(|h| h.0 as isize).collect());
    }

    unsafe fn apply_taskbar(&mut self) {
        if self.hide_taskbar {
            set_taskbar(false);
            set_work_area(self.wanted_area());
        } else {
            set_taskbar(true);
            restore_work_area();
        }
    }

    fn clamp_puck(&self, p: (i32, i32), d: i32) -> (i32, i32) {
        (p.0.clamp(self.mon.left, self.mon.right - d), p.1.clamp(self.mon.top, self.mon.bottom - d))
    }

    unsafe fn puck_drag(&mut self) {
        let Some((sx, sy, from)) = self.puck_grab else { return };
        let mut c = POINT::default();
        let _ = GetCursorPos(&mut c);
        let (dx, dy) = (c.x - sx, c.y - sy);
        if !self.puck_moved && dx.abs() + dy.abs() < (6.0 * self.ui) as i32 {
            return;
        }
        self.puck_moved = true;
        self.puck_pos = self.clamp_puck((from.0 + dx, from.1 + dy), self.win_w);
        let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, self.puck_pos.0, self.puck_pos.1, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE);
        self.gfx.need_frame = true;
        self.dirty = true;
        self.wake();
    }

    fn menu_items(&self) -> Vec<(&'static str, u32, bool)> {
        let mut v = Vec::new();
        // right-click on an app or a tray icon: that app's own menu. Dock settings only for empty spots.
        if self.menu_kind != 0 {
            if let Some(t) = &self.menu_target {
                let pinned = self.pinned.iter().any(|p| p.eq_ignore_ascii_case(t));
                let has_window = self.items.iter().any(|it| it.path.eq_ignore_ascii_case(t) && it.hwnd.is_some());
                v.push(("Open", 20, false));
                v.push(if pinned { ("Unpin from dock", 1, false) } else { ("Pin to dock", 2, false) });
                if has_window {
                    v.push(("Close window", 21, false));
                }
                v.push(("End task", 22, false));
                return v;
            }
        }
        v.extend([
            ("Lock dock", 11, self.locked),
            ("Stay (dock never hides)", 5, !self.autohide),
            ("Hide Windows taskbar", 6, self.hide_taskbar),
            ("Start with Windows", 7, self.autostart),
            ("Open apps maximized", 10, data_dir().join("maximize.txt").exists()),
            ("Show in screenshots/recording", 9, self.shot),
            ("Check for updates", 8, false),
            ("Optimize PC (free RAM)", 12, optimizer_on()),
            ("See-through blur", 40, winblur::on()),
            (if self.light { "Dark glass" } else { "Light glass" }, 3, false),
            ("Quit Marshall Flow", 4, false),
        ]);
        v
    }

    unsafe fn apply_size(&mut self) {
        let (ui, dock_w) = self.fit();
        self.dock_w = dock_w;
        if (ui - self.ui).abs() > 0.001 {
            self.ui = ui;
            self.build_static();
            self.build_popup();
        }
        let puck = self.locked && !self.search_active && !self.resizing && matches!(self.popup, Popup::None);
        if puck != self.puck {
            self.puck = puck;
            self.island_show(!puck); // locked: the top island goes away too, unlocked: it comes back
            self.tracking = false; // re-arm "mouse left the dock" detection, or auto-hide never fires again
            self.hover = None;
            self.mx = -1000.0;
            self.my = -1000.0;
            self.slide = if puck { 0.0 } else { 1.0 }; // the dock slides back up
            self.hidden = !puck;
            for it in self.items.iter_mut() {
                it.dx = 0.0;
                it.scale = 1.0;
            }
            if puck {
                self.gfx.ensure_dup();
            }
            self.wake();
        }
        if matches!(self.popup, Popup::Launcher) {
            self.lmode = true;
            self.hidden = false;
            self.gfx.ensure_dup();
            let (w, h) = ((LW * self.ui).round() as i32, (LH * self.ui).round() as i32);
            self.win_w = w;
            self.win_h = h;
            let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, self.win_x(), self.win_y(), w, h, SWP_NOACTIVATE);
            let _ = self.gfx.resize(w as u32, h as u32);
            self.gfx.dup = None;
            self.gfx.ensure_dup();
            let r = (44.0 * self.ui) as i32;
            SetWindowRgn(self.hwnd, CreateRoundRectRgn(0, 0, w + 1, h + 1, r, r), false);
            self.region_mode = 99;
            self.dirty = true;
            self.wake();
            return;
        }
        if self.lmode {
            self.lmode = false;
            self.tracking = false;
            self.win_w = 0; // force the dock back to its own size and place
            self.mx = -1000.0;
            self.my = -1000.0;
            self.hover = None;
            for it in self.items.iter_mut() {
                it.dx = 0.0;
            }
            if !puck {
                self.slide = 1.0;
                self.hidden = true;
            }
        }
        if puck {
            let d = (PUCK * self.ui).round() as i32;
            self.puck_pos = self.clamp_puck(self.puck_pos, d);
            if self.win_w != d || self.win_h != d {
                self.win_w = d;
                self.win_h = d;
                let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, self.puck_pos.0, self.puck_pos.1, d, d, SWP_NOACTIVATE);
                let _ = self.gfx.resize(d as u32, d as u32);
                self.gfx.dup = None;
                self.gfx.ensure_dup();
                SetWindowRgn(self.hwnd, CreateEllipticRgn(0, 0, d + 1, d + 1), false);
            }
            self.region_mode = 99;
            self.dirty = true;
            return;
        }
        let extra = if matches!(self.popup, Popup::None) { 0.0 } else { self.popup_size().1 + POPUP_GAP };
        let h = ((WIN_H + extra) * if self.resizing { self.base_ui } else { self.ui }).round() as i32;
        let w = if self.resizing { self.screen_w() as i32 } else { ((self.dock_w + 2.0 * MARGIN_X) * self.ui).round() as i32 };
        if w != self.win_w || h != self.win_h {
            self.win_w = w;
            self.win_h = h;
            let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, self.win_x(), self.win_y(), w, h, SWP_NOACTIVATE);
            let _ = self.gfx.resize(w as u32, h as u32);
            // a fresh capture sends a full frame, so the glass stays see-through after resizing
            if self.gfx.dup.is_some() {
                self.gfx.dup = None;
                self.gfx.ensure_dup();
            }
        }
        self.region_mode = 99; // force a region rebuild for the new width
        self.update_region(if self.hidden { 0 } else { 2 });
        self.dirty = true;
        if !self.hidden {
            self.wake();
        }
    }

    unsafe fn foreground_fullscreen(&self) -> bool {
        let fg = GetForegroundWindow();
        if fg.0.is_null() || fg == self.hwnd {
            return false;
        }
        if matches!(class_name(fg).as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd") {
            return false;
        }
        if IsZoomed(fg).as_bool() {
            return false;
        }
        let mut r = RECT::default();
        if GetWindowRect(fg, &mut r).is_err() {
            return false;
        }
        r.left <= self.mon.left && r.top <= self.mon.top && r.right >= self.mon.right && r.bottom >= self.mon.bottom
    }

    unsafe fn slow_tick(&mut self) {
        if let Ok(m) = self.media.lock() {
            widgets::sync(self.light, &m.title, &m.artist, m.playing);
        }
        let fs = self.foreground_fullscreen();
        if fs && !self.paused {
            self.paused = true;
            PAUSED.store(true, Relaxed);
            self.gfx.dup = None;
            let _ = ShowWindow(self.hwnd, SW_HIDE);
            self.island_pause(true);
            return;
        }
        if !fs && self.paused {
            self.paused = false;
            PAUSED.store(false, Relaxed);
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            self.island_pause(false);
            if !self.hidden {
                self.gfx.ensure_dup();
            }
            self.dirty = true;
            self.last = Instant::now();
        }
        if self.paused {
            return;
        }
        if !self.hidden {
            self.gfx.ensure_dup();
        }
        if self.search_active && GetForegroundWindow() != self.hwnd {
            self.end_search(false); // lost keyboard focus somehow
        }
        let _ = SetWindowPos(self.hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        if let Some(i) = self.isl.as_ref() {
            if i.shown {
                let _ = SetWindowPos(i.hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
        }
        self.island_slow();
        self.refresh_items(false);
        if matches!(self.popup, Popup::Sound) && !self.sliding && volume() != self.vol {
            self.vol = volume(); // changed from the keyboard or another app
            self.build_popup();
            self.dirty = true;
            self.wake();
        }
        self.maximize_new();
        let mut area = RECT::default();
        let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut area as *mut RECT as *mut c_void), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        // Explorer sometimes puts the empty strip back, so check it too
        if self.hide_taskbar && (taskbar_visible() || area != self.wanted_area()) {
            self.apply_taskbar();
        }

        let mut changed = false;
        let (t, d) = clock_strings();
        if format!("{t}{d}") != self.clock_key {
            self.build_clock();
            changed = true;
        }
        if format!("{:?}", battery()) != self.qs_key {
            self.build_qs();
            changed = true;
        }
        let m = self.media.lock().map(|g| g.clone()).unwrap_or_default();
        if format!("{}|{}|{}", m.title, m.artist, m.playing) != self.media_key {
            self.build_media();
            changed = true;
        }
        if changed {
            self.dirty = true;
            if !self.hidden {
                self.wake();
            }
            if self.hidden {
                self.render(); // hidden render is a cheap blank frame; textures are ready for the next show
            }
        }
    }

    unsafe fn media_click(&mut self, cmd: MediaCmd) {
        let _ = self.media_tx.send(cmd);
        if let MediaCmd::Toggle = cmd {
            if let Ok(mut g) = self.media.lock() {
                g.playing = !g.playing; // show the change instantly, the real state follows within a second
            }
            self.build_media();
            self.dirty = true;
            self.wake();
        }
    }

    unsafe fn on_click(&mut self, z: Zone) {
        if z == Zone::MLogo {
            if self.search_active { self.end_search(true) } else { self.begin_search() }
            return;
        }
        if let Zone::Tile(i) = z {
            if let Some(&k) = self.visible().get(i) {
                let path = self.apps[k].1.clone();
                self.end_search(false);
                open_path(&path);
            }
            return;
        }
        if matches!(self.popup, Popup::Wifi | Popup::Sound | Popup::Menu | Popup::Tray) && !matches!(z, Zone::PopupBtn(_) | Zone::Qs | Zone::Tray) {
            self.set_popup(Popup::None);
        }
        if self.search_active && z != Zone::Search {
            self.end_search(false);
        }
        match z {
            Zone::MLogo | Zone::Tile(_) | Zone::Grip => {} // handled above
            Zone::PopupBtn(i) => self.popup_click(i),
            Zone::App(i) => {
                if let Some(it) = self.items.get(i) {
                    launch_or_focus(it);
                }
            }
            Zone::Search => self.begin_search(),
            Zone::Tray => self.flyout(Popup::Tray),
            Zone::Clock | Zone::Bell => press_win(Some(b'N')), // notification center + calendar
            Zone::Qs => {
                let qs = self.layout().qs;
                match ((self.mx - qs[0]) / qs[2] * self.qs_n as f32) as usize {
                    0 => self.flyout(Popup::Wifi),
                    1 => self.flyout(Popup::Sound),
                    _ => press_win(Some(b'A')), // bluetooth / battery: Windows quick settings
                }
            }
            Zone::Desk => press_win(Some(b'D')),               // show desktop
            Zone::Prev => self.media_click(MediaCmd::Prev),
            Zone::Play => self.media_click(MediaCmd::Toggle),
            Zone::Next => self.media_click(MediaCmd::Next),
        }
    }

    unsafe fn on_command(&mut self, cmd: u32, target: Option<usize>) {
        match cmd {
            1 | 2 => {
                if let Some(i) = target {
                    let path = self.items[i].path.clone();
                    if cmd == 1 {
                        self.pinned.retain(|p| p.to_lowercase() != path.to_lowercase());
                    } else if !self.pinned.iter().any(|p| p.to_lowercase() == path.to_lowercase()) {
                        self.pinned.push(path);
                    }
                    save_pinned(&self.pinned);
                    self.refresh_items(true);
                }
            }
            3 => {
                self.light = !self.light;
                self.save_all();
                self.dirty = true;
                self.wake();
            }
            4 => {
                let _ = PostMessageW(self.hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            5 => {
                self.autohide = !self.autohide;
                self.save_all();
                if self.hide_taskbar {
                    self.apply_taskbar();
                }
                self.hide_at = Instant::now() + Duration::from_millis(800);
                self.dirty = true;
                self.wake();
            }
            6 => {
                self.hide_taskbar = !self.hide_taskbar;
                self.save_all();
                self.apply_taskbar();
            }
            8 => self.start_check(),
            40 => {
                winblur::toggle();
                self.island_stale();
                // live glass hides the dock from captures, so blur mode turns it off
                if winblur::on() && !self.shot {
                    let _ = std::fs::remove_file(data_dir().join("liveglass.txt"));
                    self.set_popup(Popup::Message("See-through blur".into(), "Quit and reopen Marshall Flow so it shows in screenshots.".into()));
                }
            }
            12 => {
                if optimizer_on() {
                    self.start_optimize(false);
                } else {
                    self.ask_optimize();
                }
            }
            11 => {
                self.locked = !self.locked;
                let flag = data_dir().join("lock.txt");
                if self.locked {
                    let _ = std::fs::write(&flag, "");
                } else {
                    let _ = std::fs::remove_file(&flag);
                }
                self.hide_at = Instant::now() + Duration::from_millis(1500);
                if self.hide_taskbar {
                    self.apply_taskbar();
                }
                self.apply_size();
            }
            10 => {
                let off = data_dir().join("maximize.txt");
                if std::fs::remove_file(&off).is_err() {
                    let _ = std::fs::write(&off, "");
                }
            }
            9 => {
                self.shot = !self.shot;
                let flag = data_dir().join("liveglass.txt");
                if self.shot {
                    let _ = std::fs::remove_file(flag);
                } else {
                    let _ = std::fs::write(flag, "1");
                }
                self.set_popup(Popup::Message("Saved".into(), "Quit and reopen Marshall Flow to apply.".into()));
            }
            7 => {
                self.autostart = !self.autostart;
                set_autostart(self.autostart);
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------- Windows key opens the M search
static DOCK: AtomicIsize = AtomicIsize::new(0);
static PAUSED: AtomicBool = AtomicBool::new(false);
static WIN_DOWN: AtomicBool = AtomicBool::new(false);
static COMBO: AtomicBool = AtomicBool::new(false);
static SPACE_HELD: AtomicBool = AtomicBool::new(false);
static WIN_KEY: AtomicU32 = AtomicU32::new(0x5B);

unsafe extern "system" fn key_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code >= 0 {
        let k = &*(lp.0 as *const KBDLLHOOKSTRUCT);
        if k.flags.0 & 0x10 == 0 {
            // real key presses only, not ones sent by programs
            let up = matches!(wp.0 as u32, WM_KEYUP | WM_SYSKEYUP);
            if k.vkCode == 0x20 {
                if up {
                    if SPACE_HELD.swap(false, Relaxed) {
                        return LRESULT(1);
                    }
                } else if k.flags.0 & 0x20 != 0 && !PAUSED.load(Relaxed) && GetAsyncKeyState(0x11) >= 0 {
                    // Alt+Space: ours, so Windows and Flow Launcher never see the Space
                    if !SPACE_HELD.swap(true, Relaxed) {
                        keybd_event(0xE8, 0, KEYBD_EVENT_FLAGS(0), 0);
                        keybd_event(0xE8, 0, KEYEVENTF_KEYUP, 0);
                        let _ = PostMessageW(HWND(DOCK.load(Relaxed) as *mut c_void), WM_ALTSPACE, WPARAM(0), LPARAM(0));
                    }
                    return LRESULT(1);
                }
            }
            let ext = if k.flags.0 & 0x01 != 0 { KEYEVENTF_EXTENDEDKEY } else { KEYBD_EVENT_FLAGS(0) };
            if k.vkCode == 0x5B || k.vkCode == 0x5C {
                // hold the Windows key back, so Windows never sees a lone tap of it
                if !up && !PAUSED.load(Relaxed) {
                    if !WIN_DOWN.swap(true, Relaxed) {
                        WIN_KEY.store(k.vkCode, Relaxed);
                        COMBO.store(false, Relaxed);
                    }
                    return LRESULT(1);
                }
                if up && WIN_DOWN.swap(false, Relaxed) && !COMBO.load(Relaxed) {
                    // a blank key lets the dock take keyboard focus
                    keybd_event(0xE8, 0, KEYBD_EVENT_FLAGS(0), 0);
                    keybd_event(0xE8, 0, KEYEVENTF_KEYUP, 0);
                    let _ = PostMessageW(HWND(DOCK.load(Relaxed) as *mut c_void), WM_WINKEY, WPARAM(0), LPARAM(0));
                    return LRESULT(1);
                }
            } else if !up && WIN_DOWN.load(Relaxed) && !COMBO.swap(true, Relaxed) {
                // Win+something: now hand Windows the key we held back, then this one, in order
                if k.vkCode == 'L' as u32 {
                    // Windows ignores a simulated Win+L, so lock directly
                    WIN_DOWN.store(false, Relaxed);
                    let _ = std::process::Command::new("rundll32.exe").arg("user32.dll,LockWorkStation").spawn();
                } else {
                    keybd_event(WIN_KEY.load(Relaxed) as u8, 0, KEYEVENTF_EXTENDEDKEY, 0);
                    keybd_event(k.vkCode as u8, k.scanCode as u8, ext, 0);
                }
                return LRESULT(1);
            }
        }
    }
    CallNextHookEx(None, code, wp, lp)
}

fn hook_win_key(hwnd: HWND) {
    DOCK.store(hwnd.0 as isize, Relaxed);
    // its own thread, so a busy dock never makes the keyboard lag
    std::thread::spawn(|| unsafe {
        let Ok(module) = GetModuleHandleW(None) else { return };
        if SetWindowsHookExW(WH_KEYBOARD_LL, Some(key_hook), HINSTANCE::from(module), 0).is_ok() {
            let mut m = MSG::default();
            while GetMessageW(&mut m, None, 0, 0).as_bool() {}
        }
    });
}

// ---------------------------------------------------------------- Alt+Space launcher
#[derive(Clone)]
enum Act {
    Open(String),
    Copy(String),
    Fill(&'static str),
    Kill(String),
    Sys(&'static str, &'static [&'static str]),
    Cmd(&'static str),
}

#[derive(Clone)]
struct Hit {
    title: String,
    sub: String,
    glyph: &'static str, // used when there is no app icon
    path: Option<String>,
    act: Act,
}

fn hit(title: impl Into<String>, sub: impl Into<String>, glyph: &'static str, act: Act) -> Hit {
    Hit { title: title.into(), sub: sub.into(), glyph, path: None, act }
}

const SETTINGS: [(&str, &str); 14] = [
    ("Settings", ""), ("Display", "display"), ("Sound", "sound"), ("Wi-Fi", "network-wifi"), ("Bluetooth", "bluetooth"),
    ("Installed apps", "appsfeatures"), ("Startup apps", "startupapps"), ("Windows Update", "windowsupdate"), ("Storage", "storagesense"),
    ("Power and sleep", "powersleep"), ("Mouse", "mousetouchpad"), ("Background", "personalization-background"),
    ("Taskbar", "taskbar"), ("Notifications", "notifications"),
];

fn hidden_cmd(exe: &str, args: &[&str]) -> std::process::Command {
    use std::os::windows::process::CommandExt;
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    let mut c = std::process::Command::new(format!("{root}\\System32\\{exe}"));
    c.args(args).creation_flags(0x0800_0000);
    c
}

fn pid_exe(pid: u32) -> Option<String> {
    unsafe {
        let ph = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 520];
        let mut len = buf.len() as u32;
        let r = QueryFullProcessImageNameW(ph, PROCESS_NAME_FORMAT(0), PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(ph);
        r.ok()?;
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    }
}

/// folder ids Windows uses in front of tray-icon paths, turned back into real folders
fn known_folder(guid: &str) -> Option<String> {
    let env = |k: &str| std::env::var(k).ok();
    match guid.to_uppercase().as_str() {
        "{6D809377-6AF0-444B-8957-A3773F02200E}" => env("ProgramW6432").or_else(|| env("ProgramFiles")),
        "{7C5A40EF-A0FB-4BFC-874A-C0F2E0B9FA8E}" => env("ProgramFiles(x86)"),
        "{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}" => env("SystemRoot").map(|r| format!("{r}\\System32")),
        "{D65231B0-B2F1-4857-A4CE-A8E7C6EA7D27}" => env("SystemRoot").map(|r| format!("{r}\\SysWOW64")),
        "{F38BF404-1D43-42F2-9305-67DE0B28FC23}" => env("SystemRoot"),
        "{F1B32785-6FBA-4FCF-9D55-7B8E7F157091}" => env("LOCALAPPDATA"),
        "{3EB685DB-65F9-4CF6-A03A-E3EF65729F3D}" => env("APPDATA"),
        "{62AB5D82-FDC1-4DC3-A9DD-070D1D495D97}" => env("ProgramData"),
        "{5E6C858F-0E22-4760-9AFE-EA3317B67173}" => env("USERPROFILE"),
        _ => None,
    }
}

/// file names (lowercase) of every program Windows has a tray icon registered for.
/// Windows 11 keeps this list in HKCU\Control Panel\NotifyIconSettings (it's what Settings > Taskbar shows).
fn tray_registered() -> HashSet<String> {
    let out = hidden_cmd("reg.exe", &["query", "HKCU\\Control Panel\\NotifyIconSettings", "/s", "/v", "ExecutablePath"]).output();
    let text = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    let mut set = HashSet::new();
    for l in text.lines() {
        let Some((_, val)) = l.split_once("REG_SZ") else { continue };
        let mut p = val.trim().to_string();
        if p.starts_with('{') {
            if let Some(end) = p.find('}') {
                if let Some(base) = known_folder(&p[..=end]) {
                    p = format!("{base}{}", &p[end + 1..]);
                }
            }
        }
        if let Some(n) = Path::new(&p).file_name() {
            set.insert(n.to_string_lossy().to_lowercase());
        }
    }
    set
}

/// the tray icons: programs running right now that have a tray icon registered: (name, exe path).
/// Falls back to "running programs with no window" on Windows versions that don't keep the list.
fn tray_scan() -> Vec<(String, String)> {
    let out = hidden_cmd("tasklist.exe", &["/fo", "csv", "/nh", "/fi", "SESSIONNAME eq Console"]).output();
    let text = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    let registered = tray_registered();
    let windowed: HashSet<String> = unsafe { enum_running() }.into_iter().map(|(p, _)| p.to_lowercase()).collect();
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into()).to_lowercase();
    let skip = ["marshallflow", "helper", "crashpad", "updater", "broker", "webview", "renderer", "runtimebroker", "conhost", "cmd.exe"];
    let mut seen: HashSet<String> = HashSet::new();
    let mut v: Vec<(String, String)> = Vec::new();
    for l in text.lines() {
        let mut parts = l.split('"');
        let pid = parts.nth(3).and_then(|p| p.parse::<u32>().ok());
        let Some(path) = pid.and_then(pid_exe) else { continue };
        let low = path.to_lowercase();
        let file = Path::new(&low).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let keep = if registered.is_empty() {
            !(low.starts_with(&root) || windowed.contains(&low) || skip.iter().any(|k| low.contains(k)))
        } else {
            registered.contains(&file) && file != "explorer.exe" && !low.contains("marshallflow")
        };
        if !keep || !seen.insert(file) {
            continue;
        }
        let name = Path::new(&path).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        v.push((name, path));
    }
    v.sort_by_key(|a| a.0.to_lowercase());
    v.truncate(30);
    v
}

/// names of the programs running in your session
fn process_names() -> Vec<String> {
    let out = hidden_cmd("tasklist.exe", &["/fo", "csv", "/nh", "/fi", "SESSIONNAME eq Console"]).output();
    let text = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    let keep_alive = ["explorer.exe", "dwm.exe", "csrss.exe", "winlogon.exe", "marshallflow.exe", "tasklist.exe"];
    let mut v: Vec<String> = text
        .lines()
        .filter_map(|l| l.split('"').nth(1))
        .filter(|n| !keep_alive.iter().any(|k| n.eq_ignore_ascii_case(k)))
        .map(String::from)
        .collect();
    v.sort_by_key(|n| n.to_lowercase());
    v.dedup();
    v
}

/// + - * / % ^ and brackets
fn calc(text: &str) -> Option<f64> {
    fn eat(s: &mut &[u8], c: u8) -> bool {
        if s.first() == Some(&c) {
            *s = &s[1..];
            true
        } else {
            false
        }
    }
    fn sum(s: &mut &[u8], depth: u8) -> Option<f64> {
        let mut v = product(s, depth)?;
        loop {
            if eat(s, b'+') { v += product(s, depth)?; } else if eat(s, b'-') { v -= product(s, depth)?; } else { return Some(v); }
        }
    }
    fn product(s: &mut &[u8], depth: u8) -> Option<f64> {
        let mut v = power(s, depth)?;
        loop {
            if eat(s, b'*') { v *= power(s, depth)?; } else if eat(s, b'/') { v /= power(s, depth)?; } else if eat(s, b'%') { v %= power(s, depth)?; } else { return Some(v); }
        }
    }
    fn power(s: &mut &[u8], depth: u8) -> Option<f64> {
        if depth > 40 {
            return None;
        }
        if eat(s, b'-') {
            return Some(-power(s, depth + 1)?);
        }
        let v = if eat(s, b'(') {
            let v = sum(s, depth + 1)?;
            if !eat(s, b')') {
                return None;
            }
            v
        } else {
            let n = s.iter().take_while(|c| c.is_ascii_digit() || **c == b'.').count();
            let v = std::str::from_utf8(&s[..n]).ok()?.parse().ok()?;
            *s = &s[n..];
            v
        };
        if eat(s, b'^') { Some(v.powf(power(s, depth + 1)?)) } else { Some(v) }
    }
    let t: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if t.len() > 100 || !t.chars().skip(1).any(|c| "+-*/%^".contains(c)) {
        return None;
    }
    let mut s = t.as_bytes();
    let v = sum(&mut s, 0)?;
    (s.is_empty() && v.is_finite()).then_some(v)
}

fn web_url(q: &str) -> String {
    let mut url = String::from("https://www.google.com/search?q=");
    for b in q.bytes() {
        if b.is_ascii_alphanumeric() {
            url.push(b as char);
        } else {
            url.push_str(&format!("%{b:02X}"));
        }
    }
    url
}

impl App {
    /// commands from an app's / tray icon's right-click menu, by exe path
    unsafe fn app_cmd(&mut self, cmd: u32, path: &str) {
        let key = path.to_lowercase();
        match cmd {
            1 => {
                self.pinned.retain(|p| p.to_lowercase() != key);
                save_pinned(&self.pinned);
                self.refresh_items(true);
            }
            2 => {
                if !self.pinned.iter().any(|p| p.to_lowercase() == key) {
                    self.pinned.push(path.to_string());
                }
                save_pinned(&self.pinned);
                self.refresh_items(true);
            }
            20 => match self.items.iter().find(|it| it.path.to_lowercase() == key) {
                Some(it) => launch_or_focus(it),
                None => open_path(path),
            },
            21 => {
                let h = self.items.iter().find(|it| it.path.to_lowercase() == key).and_then(|it| it.hwnd);
                if let Some(h) = h {
                    let _ = PostMessageW(h, WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
            22 => {
                // like Task Manager's "End task": stop every process of that program
                if let Some(name) = Path::new(path).file_name() {
                    let n = name.to_string_lossy().to_string();
                    let _ = hidden_cmd("taskkill.exe", &["/f", "/im", &n]).spawn();
                }
            }
            _ => {}
        }
    }

    fn tray_scan_start(&mut self) {
        let (tx, rx) = channel();
        self.tray_rx = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(tray_scan());
        });
    }

    unsafe fn toggle_launcher(&mut self) {
        if self.lmode {
            self.end_search(true);
            return;
        }
        if matches!(self.popup, Popup::Downloading) {
            return;
        }
        self.end_search(false);
        self.prev_fg = GetForegroundWindow();
        self.search_active = true;
        self.query.clear();
        self.caret_on = true;
        self.caret_t = Instant::now();
        let ex = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, ex & !(WS_EX_NOACTIVATE.0 as isize));
        self.upd_gen += 1;
        self.apps = scan_apps();
        self.procs = None;
        self.popup = Popup::Launcher;
        self.launcher_refresh();
        self.apply_size();
        let _ = SetForegroundWindow(self.hwnd);
        if GetForegroundWindow() != self.hwnd {
            keybd_event(0x12, 0, KEYBD_EVENT_FLAGS(0), 0);
            keybd_event(0x12, 0, KEYEVENTF_KEYUP, 0);
            let _ = SetForegroundWindow(self.hwnd);
        }
        let _ = SetFocus(self.hwnd);
    }

    fn launcher_results(&mut self) -> Vec<Hit> {
        let raw = String::from_utf16_lossy(&self.query);
        let q = raw.trim().to_lowercase();
        let mut v = Vec::new();
        if q.starts_with('/') {
            for (c, d) in CMDS.iter().filter(|c| c.0.starts_with(&q)) {
                v.push(hit(*c, *d, "\u{E756}", Act::Cmd(c)));
            }
            return v;
        }
        let recent = load_recent();
        if raw.is_empty() {
            let mut used: Vec<&(String, String)> = self.apps.iter().filter(|a| recent_rank(&recent, &a.0) != usize::MAX).collect();
            used.sort_by_key(|a| recent_rank(&recent, &a.0));
            for (name, path) in used.into_iter().take(5) {
                v.push(Hit { title: name.clone(), sub: "App".into(), glyph: "\u{E71D}", path: Some(path.clone()), act: Act::Open(path.clone()) });
            }
            v.push(hit("/", "All commands", "\u{E756}", Act::Fill("/")));
            v.push(hit("kill", "Close a running program", "\u{E7BA}", Act::Fill("kill ")));
            v.push(hit("s", "Windows settings", "\u{E713}", Act::Fill("s ")));
            v.push(hit("?", "Search the web", "\u{E774}", Act::Fill("? ")));
            v.push(hit("25*4", "Type maths to get the answer", "\u{E8EF}", Act::Fill("")));
            v.push(hit("lock", "Lock, restart or shut down", "\u{E72E}", Act::Fill("lock")));
            return v;
        }
        if let Some(rest) = raw.to_lowercase().strip_prefix("kill ") {
            let procs = self.procs.get_or_insert_with(process_names);
            return procs
                .iter()
                .filter(|n| n.to_lowercase().contains(rest.trim()))
                .map(|n| hit(n.clone(), "Force close (unsaved work is lost)", "\u{E7BA}", Act::Kill(n.clone())))
                .collect();
        }
        if let Some(rest) = q.strip_prefix('?') {
            let rest = rest.trim();
            v.push(hit(format!("Search the web for {rest}"), "Opens in your browser", "\u{E774}", Act::Open(web_url(rest))));
            return v;
        }
        let settings_only = raw.to_lowercase().starts_with("s ");
        let sq = if settings_only { q.get(1..).unwrap_or("").trim().to_string() } else { q.clone() };
        if !settings_only {
            if let Some(n) = calc(&q) {
                let text = format!("{}", (n * 1e10).round() / 1e10);
                v.push(hit(text.clone(), "Enter copies the answer", "\u{E8EF}", Act::Copy(text)));
            }
            let mut apps: Vec<&(String, String)> = self.apps.iter().filter(|a| a.0.to_lowercase().contains(&q)).collect();
            // starts with > a word starts with > contains; then recently used; then normal apps before tools
            apps.sort_by_cached_key(|a| {
                let n = a.0.to_lowercase();
                let tier = if n.starts_with(&q) { 0 } else if n.split(|c: char| !c.is_alphanumeric()).any(|w| w.starts_with(&q)) { 1 } else { 2 };
                let p = a.1.to_lowercase();
                let tool = ["uninstall", "readme", "help", "documentation", "datacenter", "website", "manual"].iter().any(|w| n.contains(w)) || p.contains("administrative tools");
                (tool, tier, recent_rank(&recent, &a.0), n)
            });
            for (name, path) in apps {
                v.push(Hit { title: name.clone(), sub: "App".into(), glyph: "\u{E71D}", path: Some(path.clone()), act: Act::Open(path.clone()) });
            }
        }
        for (name, page) in SETTINGS {
            if name.to_lowercase().contains(&sq) {
                v.push(hit(name, "Windows settings", "\u{E713}", Act::Open(format!("ms-settings:{page}"))));
            }
        }
        if q.len() >= 3 {
            let power: [(&str, &'static str, Act); 3] = [
                ("Lock", "\u{E72E}", Act::Sys("rundll32.exe", &["user32.dll,LockWorkStation"])),
                ("Restart", "\u{E777}", Act::Sys("shutdown.exe", &["/r", "/t", "0"])),
                ("Shut down", "\u{E7E8}", Act::Sys("shutdown.exe", &["/s", "/t", "0"])),
            ];
            for (name, glyph, act) in power {
                if name.to_lowercase().starts_with(&q) {
                    v.push(hit(name, "This PC", glyph, act));
                }
            }
        }
        if !settings_only {
            v.push(hit(format!("Search the web for {}", raw.trim()), "Opens in your browser", "\u{E774}", Act::Open(web_url(raw.trim()))));
        }
        v
    }

    unsafe fn launcher_refresh(&mut self) {
        self.hits = self.launcher_results();
        self.sel = 0;
        self.top = 0;
        self.launcher_textures();
    }

    unsafe fn launcher_move(&mut self, down: bool) {
        if self.hits.is_empty() {
            return;
        }
        self.sel = if down { (self.sel + 1).min(self.hits.len() - 1) } else { self.sel.saturating_sub(1) };
        let top = self.top.clamp((self.sel + 1).saturating_sub(LROWS), self.sel);
        if top != self.top {
            self.top = top;
            self.launcher_textures();
        }
        self.dirty = true;
        self.wake();
    }

    unsafe fn launcher_textures(&mut self) {
        let u = self.ui;
        let s = |v: f32| (v * u).round() as i32;
        let rows: Vec<Hit> = self.hits.iter().skip(self.top).take(LROWS).cloned().collect();
        self.hit_icons = rows.iter().map(|h| h.path.as_ref().and_then(|p| self.icon_for(p))).collect();
        let icons: Vec<bool> = self.hit_icons.iter().map(|i| i.is_some()).collect();
        let q = String::from_utf16_lossy(&self.query);
        let width = if q.is_empty() { 0 } else { text_w(&q, w!("Segoe UI"), s(19.0), 400) };
        self.caret_x = (width as f32).min((LW - 180.0) * u);
        let time = clock_strings().0;
        let f = |hdc: HDC| {
            let text = |t: &str, face: PCWSTR, size: f32, gray: u8, r: [f32; 4], align: DRAW_TEXT_FORMAT| {
                dt(hdc, t, face, s(size), 400, gray, RECT { left: s(r[0]), top: s(r[1]), right: s(r[0] + r[2]), bottom: s(r[1] + r[3]) },
                   align | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX);
            };
            let (font, glyphs) = (w!("Segoe UI"), w!("Segoe Fluent Icons"));
            let (shown, gray) = if q.is_empty() { ("Type here to search", 150) } else { (q.as_str(), 255) };
            let align = if width as f32 > self.caret_x { DT_RIGHT } else { DT_LEFT };
            text(shown, font, 19.0, gray, [24.0, 12.0, LW - 180.0, 42.0], align);
            text(&time, font, 16.0, 200, [LW - 150.0, 12.0, 80.0, 42.0], DT_RIGHT);
            text("\u{E721}", glyphs, 22.0, 200, [LW - 62.0, 12.0, 40.0, 42.0], DT_CENTER);
            for (i, h) in rows.iter().enumerate() {
                let y = LHEAD + 4.0 + i as f32 * LROW;
                if !icons[i] {
                    text(h.glyph, glyphs, 24.0, 255, [18.0, y + 8.0, 40.0, 42.0], DT_CENTER);
                }
                text(&h.title, font, 16.0, 255, [70.0, y + 6.0, LW - 150.0, 24.0], DT_LEFT);
                text(&h.sub, font, 12.0, 180, [70.0, y + 30.0, LW - 150.0, 20.0], DT_LEFT);
                text(&format!("Alt+{}", i + 1), font, 11.0, 170, [LW - 68.0, y + 18.0, 50.0, 22.0], DT_CENTER);
            }
        };
        self.tex.popup = text_tex(&self.gfx.dev, s(LW), s(LH), &f);
        self.dirty = true;
        self.wake();
    }

    unsafe fn launcher_run(&mut self, i: usize) {
        let Some(h) = self.hits.get(i).cloned() else { return };
        if let Act::Fill(t) = h.act {
            self.query = t.encode_utf16().collect();
            self.launcher_refresh();
            return;
        }
        if h.sub == "App" {
            note_recent(&h.title);
        }
        self.end_search(matches!(h.act, Act::Copy(_) | Act::Kill(_)));
        match h.act {
            Act::Cmd(c) => self.run_command(c),
            Act::Open(path) => open_path(&path),
            Act::Copy(text) => {
                use std::io::Write;
                if let Ok(mut child) = hidden_cmd("clip.exe", &[]).stdin(std::process::Stdio::piped()).spawn() {
                    if let Some(mut pipe) = child.stdin.take() {
                        let _ = pipe.write_all(text.as_bytes());
                    }
                }
            }
            Act::Kill(name) => {
                let _ = hidden_cmd("taskkill.exe", &["/f", "/im", &name]).spawn();
            }
            Act::Sys(exe, args) => {
                let _ = hidden_cmd(exe, args).spawn();
            }
            Act::Fill(_) => {}
        }
    }
}

// ---------------------------------------------------------------- volume + wifi
type Net = (String, u8, bool); // name, signal %, connected

unsafe fn endpoint() -> Option<IAudioEndpointVolume> {
    let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
    e.GetDefaultAudioEndpoint(eRender, eMultimedia).ok()?.Activate(CLSCTX_ALL, None).ok()
}

unsafe fn volume() -> (f32, bool) {
    match endpoint() {
        Some(e) => (e.GetMasterVolumeLevelScalar().unwrap_or(0.0), e.GetMute().map(|m| m.as_bool()).unwrap_or(false)),
        None => (0.0, false),
    }
}

fn netsh(args: &[&str]) -> (bool, String) {
    use std::os::windows::process::CommandExt;
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    match std::process::Command::new(format!("{root}\\System32\\netsh.exe")).args(args).creation_flags(0x0800_0000).output() {
        Ok(o) => (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned()),
        Err(_) => (false, String::new()),
    }
}

fn wifi_list() -> Vec<Net> {
    let value = |l: &str| l.split_once(':').map(|v| v.1.trim().to_string()).unwrap_or_default();
    let current = netsh(&["wlan", "show", "interfaces"]).1.lines().map(str::trim).find(|l| l.starts_with("SSID")).map(value);
    let mut v: Vec<Net> = Vec::new();
    for l in netsh(&["wlan", "show", "networks", "mode=bssid"]).1.lines().map(str::trim) {
        if l.starts_with("SSID ") {
            let name = value(l);
            let on = current.as_deref() == Some(name.as_str());
            v.push((name, 0, on));
        } else if let Some(pct) = l.strip_suffix('%') {
            if let Some(n) = v.last_mut().filter(|n| n.1 == 0) {
                n.1 = value(pct).parse().unwrap_or(0);
            }
        }
    }
    v.retain(|n| !n.0.is_empty());
    v.sort_by_key(|n| (!n.2, 100 - n.1.min(100)));
    v.truncate(6);
    v
}

// ---------------------------------------------------------------- top island (the notch that slides down)
#[derive(Clone, Copy)]
enum IAct {
    Tab(usize),
    Mute,
    Slider,
    Wifi(usize),
    Open(&'static str),
    WinKey(u8),
    Media(MediaCmd),
    Cmd(u32),
    Tint(usize),
    Glass(bool),
    Keys(&'static [u8]),
    Card,
    Clip(usize),
    ClipClear,
    Widget(usize),
    AddWidget,
    Power,
    QTile(usize),
    TextCol(bool),
    OutlineOn(bool),
    OutlineCol(usize),
}

/// quick settings tiles: (icon, name, what it is, button text, button action)
const ISL_QUICK: [(&str, &str, &str, &str, IAct); 6] = [
    ("\u{E701}", "Wi-Fi", "", "Wi-Fi settings", IAct::Open("ms-settings:network-wifi")),
    ("\u{E702}", "Bluetooth", "Pair and manage Bluetooth devices in the Windows settings.", "Open Bluetooth settings", IAct::Open("ms-settings:bluetooth")),
    ("\u{E709}", "Flight mode", "Turns off all wireless radios (Wi-Fi, Bluetooth). The tile lights up while it is on.", "Open flight mode settings", IAct::Open("ms-settings:network-airplanemode")),
    ("\u{E776}", "Accessibility", "Magnifier, narrator, contrast themes and more.", "Open accessibility settings", IAct::Open("ms-settings:easeofaccess")),
    ("\u{E7F0}", "Live captions", "Shows captions for any audio playing on your PC. This button turns them on or off right away.", "Toggle live captions", IAct::Keys(&[0x5B, 0x11, 0x4C])),
    ("\u{E706}", "Night light", "Warmer screen colours in the evening, easier on the eyes.", "Open night light settings", IAct::Open("ms-settings:nightlight")),
];

/// flight mode on? (Windows keeps the state in the registry)
fn flight_on() -> bool {
    let out = hidden_cmd("reg.exe", &["query", "HKLM\\SYSTEM\\CurrentControlSet\\Control\\RadioManagement", "/v", "SystemRadioState"]).output();
    match out {
        Ok(o) => String::from_utf8_lossy(&o.stdout).lines().any(|l| l.contains("SystemRadioState") && l.trim_end().ends_with("0x1")),
        Err(_) => false,
    }
}

/// quick tools on the Home tab: (icon, label, action)
const ISL_TOOLS: [(&str, &str, IAct); 8] = [
    ("\u{E722}", "Screenshot", IAct::Keys(&[0x5B, 0x10, 0x53])),
    ("\u{E740}", "Full screen", IAct::Keys(&[0x5B, 0x2C])),
    ("\u{E714}", "Record", IAct::Keys(&[0x5B, 0x12, 0x52])),
    ("\u{E76E}", "Emoji", IAct::Keys(&[0x5B, 0xBE])),
    ("\u{E9D9}", "Task Manager", IAct::Open("taskmgr.exe")),
    ("\u{E70F}", "Notepad", IAct::Open("notepad.exe")),
    ("\u{E713}", "Settings", IAct::Open("ms-settings:")),
    ("\u{E7E8}", "Power", IAct::Power),
];

/// widgets you can put on the Home strip. To add your own: add a name here, then draw it in island_build (search "WIDGET DRAWING")
const WIDGET_NAMES: [&str; 2] = ["Clock", "Battery"];

fn load_widgets() -> Vec<usize> {
    let mut v: Vec<usize> = Vec::new();
    if let Ok(t) = std::fs::read_to_string(data_dir().join("widgets.txt")) {
        for p in t.split(',') {
            if let Ok(n) = p.trim().parse::<usize>() {
                if n < WIDGET_NAMES.len() && !v.contains(&n) {
                    v.push(n);
                }
            }
        }
    }
    v
}

fn save_widgets(w: &[usize]) {
    let t: Vec<String> = w.iter().map(|n| n.to_string()).collect();
    let _ = std::fs::write(data_dir().join("widgets.txt"), t.join(","));
}

fn send_keys(keys: &[u8]) {
    unsafe {
        for k in keys {
            keybd_event(*k, 0, KEYBD_EVENT_FLAGS(0), 0);
        }
        for k in keys.iter().rev() {
            keybd_event(*k, 0, KEYEVENTF_KEYUP, 0);
        }
    }
}

// clipboard history (plain Win32, declared by hand so no extra crate features are needed)
#[link(name = "user32")]
extern "system" {
    fn OpenClipboard(h: *mut c_void) -> i32;
    fn CloseClipboard() -> i32;
    fn EmptyClipboard() -> i32;
    fn GetClipboardData(fmt: u32) -> isize;
    fn SetClipboardData(fmt: u32, h: isize) -> isize;
    fn GetClipboardSequenceNumber() -> u32;
    fn RegisterClipboardFormatW(name: PCWSTR) -> u32;
    fn IsClipboardFormatAvailable(fmt: u32) -> i32;
}
#[link(name = "kernel32")]
extern "system" {
    fn GlobalAlloc(flags: u32, bytes: usize) -> isize;
    fn GlobalLock(h: isize) -> *mut c_void;
    fn GlobalUnlock(h: isize) -> i32;
}

/// Err = clipboard busy (try again later), Ok(None) = no text / private / too long
unsafe fn clip_read() -> std::result::Result<Option<String>, ()> {
    if OpenClipboard(std::ptr::null_mut()) == 0 {
        return Err(());
    }
    let mut out = None;
    let private = IsClipboardFormatAvailable(RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"))) != 0;
    if !private {
        let h = GetClipboardData(13); // CF_UNICODETEXT
        if h != 0 {
            let p = GlobalLock(h) as *const u16;
            if !p.is_null() {
                let mut n = 0usize;
                while n < 1_000_000 && *p.add(n) != 0 {
                    n += 1;
                }
                if n < 2000 {
                    out = Some(String::from_utf16_lossy(std::slice::from_raw_parts(p, n)));
                }
                GlobalUnlock(h);
            }
        }
    }
    CloseClipboard();
    Ok(out)
}

unsafe fn clip_write(owner: HWND, text: &str) {
    let wtxt: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let h = GlobalAlloc(0x0002, wtxt.len() * 2); // GMEM_MOVEABLE
    if h == 0 {
        return;
    }
    let p = GlobalLock(h) as *mut u16;
    if p.is_null() {
        return;
    }
    std::ptr::copy_nonoverlapping(wtxt.as_ptr(), p, wtxt.len());
    GlobalUnlock(h);
    if OpenClipboard(owner.0) != 0 {
        EmptyClipboard();
        SetClipboardData(13, h);
        CloseClipboard();
    }
}

/// commands shown as toggles in Settings (same numbers as the right-click menu)
const ISL_TOGGLES: [u32; 8] = [5, 6, 7, 10, 11, 8, 12, 40];

struct Island {
    hwnd: HWND,
    gfx: Gfx,
    ui: f32,
    wx: i32, // window left edge on screen
    pw: i32, // window size in px (fixed, big enough for the open panel)
    ph: i32,
    open: f32, // 0 = small pill, 1 = open panel
    want: bool,
    scanned: bool,
    tab: usize,
    close_at: Instant,
    last: Instant,
    hover: Option<usize>,
    press: Option<usize>,
    slider: bool,
    dirty: bool,
    rebuild: bool,
    interval: u32,
    rgn: (i32, i32),
    shown: bool,
    cap: bool,
    clips: Vec<String>,
    clip_seq: u32,
    widgets: Vec<usize>,
    qsel: usize,
    flight: bool,
    tex_lit: Option<ID3D11ShaderResourceView>,
    swatches2: Vec<Option<ID3D11ShaderResourceView>>,
    key: String,
    tex_pill: Option<ID3D11ShaderResourceView>,
    tex_body: Option<ID3D11ShaderResourceView>,
    swatches: Vec<Option<ID3D11ShaderResourceView>>,
}

/// anti-aliased premultiplied BGRA circle for the colour swatches
fn circle_px(rgb: u32, d: usize) -> Vec<u8> {
    let (r, g, b) = (((rgb >> 16) & 255) as f32, ((rgb >> 8) & 255) as f32, (rgb & 255) as f32);
    let mut px = vec![0u8; d * d * 4];
    let c = d as f32 / 2.0;
    for y in 0..d {
        for x in 0..d {
            let (dx, dy) = (x as f32 + 0.5 - c, y as f32 + 0.5 - c);
            let dist = (dx * dx + dy * dy).sqrt();
            let a = (c - dist).clamp(0.0, 1.0);
            let i = (y * d + x) * 4;
            // very dark swatches get a light edge so you can still see them on dark glass
            let edge = r + g + b < 40.0 && dist > c - 2.2;
            let (r, g, b) = if edge { (120.0, 120.0, 120.0) } else { (r, g, b) };
            px[i] = (b * a) as u8;
            px[i + 1] = (g * a) as u8;
            px[i + 2] = (r * a) as u8;
            px[i + 3] = (a * 255.0) as u8;
        }
    }
    px
}

unsafe fn make_island(hinst: HINSTANCE, mon: RECT, ui: f32, shown: bool, parent: &Gfx) -> Result<Island> {
    let class = w!("MarshallFlowIsland");
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(island_proc),
        hInstance: hinst,
        hCursor: LoadCursorW(None, IDC_ARROW)?,
        lpszClassName: class,
        ..Default::default()
    };
    if RegisterClassExW(&wc) == 0 {
        return Err(windows::core::Error::from_win32());
    }
    let s = |v: f32| (v * ui).round() as i32;
    let (pw, ph) = (s(IW), s(IH));
    let wx = mon.left + ((mon.right - mon.left) - pw) / 2;
    let hwnd = CreateWindowExW(
        WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
        class,
        w!("Marshall Flow Island"),
        WS_POPUP,
        wx,
        mon.top,
        pw,
        ph,
        None,
        None,
        hinst,
        None,
    )?;
    // same glass as the dock: shares its device, and gets its backdrop from the dock's desktop capture
    let gfx = parent.new_shared(hwnd, pw as u32, ph as u32)?;
    let d = s(30.0).max(8) as usize;
    let dev = gfx.dev.clone();
    let swatches: Vec<Option<ID3D11ShaderResourceView>> =
        TINTS.iter().map(|t| srv_from_pixels(&dev, d as u32, d as u32, &circle_px(t.1, d))).collect();
    let swatches2: Vec<Option<ID3D11ShaderResourceView>> =
        OUTLINES.iter().map(|c| srv_from_pixels(&dev, d as u32, d as u32, &circle_px(*c, d))).collect();
    let (rw, rh) = (s(PILL_W), s(PILL_H));
    let rx = (pw - rw) / 2;
    SetWindowRgn(hwnd, CreateRectRgn(rx - 1, 0, rx + rw + 1, rh + 1), false);
    if shown {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    SetTimer(hwnd, 1, 50, None);
    Ok(Island {
        hwnd,
        gfx,
        ui,
        wx,
        pw,
        ph,
        open: 0.0,
        want: false,
        scanned: false,
        tab: 0,
        close_at: Instant::now(),
        last: Instant::now(),
        hover: None,
        press: None,
        slider: false,
        dirty: true,
        rebuild: true,
        interval: 50,
        rgn: (rw, rh),
        shown,
        cap: false,
        clips: Vec::new(),
        clip_seq: 0,
        widgets: load_widgets(),
        qsel: 0,
        flight: false,
        tex_lit: None,
        swatches2,
        key: String::new(),
        tex_pill: None,
        tex_body: None,
        swatches,
    })
}

unsafe extern "system" fn island_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let p = APP.load(Relaxed) as *mut App;
    if p.is_null() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    match msg {
        WM_TIMER => {
            (*p).island_tick();
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            (*p).island_mouse(lo(lp), hi(lp), 0);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            (*p).island_mouse(lo(lp), hi(lp), 1);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            (*p).island_mouse(lo(lp), hi(lp), 2);
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            (*p).island_mouse(0.0, 0.0, 3);
            LRESULT(0)
        }
        WM_PAINT => {
            let _ = ValidateRect(hwnd, None);
            if let Some(i) = (*p).isl.as_mut() {
                i.dirty = true;
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_MOUSEACTIVATE => LRESULT(3), // MA_NOACTIVATE
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

impl App {
    /// clickable things in the open panel, in design px inside the panel (same list is used for drawing and clicking).
    /// Later entries sit on top of earlier ones.
    fn island_hits(&self) -> Vec<(IAct, [f32; 4])> {
        let (tab, nw, nc) = match self.isl.as_ref() {
            Some(i) => (i.tab, i.widgets.len(), i.clips.len().min(7)),
            None => (0, 0, 0),
        };
        let qsel = self.isl.as_ref().map_or(0, |i| i.qsel);
        let mut v: Vec<(IAct, [f32; 4])> = Vec::new();
        for i in 0..5 {
            v.push((IAct::Tab(i), [14.0 + i as f32 * 52.0, 10.0, 46.0, 34.0]));
        }
        match tab {
            0 => {
                // music card + volume on the left, tools on the right, widgets underneath
                v.push((IAct::Card, [14.0, 56.0, 330.0, 140.0]));
                v.push((IAct::Card, [26.0, 68.0, 64.0, 64.0]));
                v.push((IAct::Media(MediaCmd::Prev), [100.0, 146.0, 44.0, 40.0]));
                v.push((IAct::Media(MediaCmd::Toggle), [150.0, 146.0, 52.0, 40.0]));
                v.push((IAct::Media(MediaCmd::Next), [208.0, 146.0, 44.0, 40.0]));
                v.push((IAct::Mute, [14.0, 204.0, 44.0, 36.0]));
                v.push((IAct::Slider, [64.0, 204.0, 230.0, 36.0]));
                for (i, t) in ISL_TOOLS.iter().enumerate() {
                    v.push((t.2, [358.0 + (i % 2) as f32 * 128.0, 56.0 + (i / 2) as f32 * 46.0, 120.0, 38.0]));
                }
                for k in 0..=widgets::tiles().len() {
                    v.push((IAct::Widget(k), [14.0 + k as f32 * 128.0, 252.0, 120.0, 74.0]));
                }
            }
            1 => {
                for i in 0..nc {
                    v.push((IAct::Clip(i), [14.0, 56.0 + i as f32 * 34.0, IW - 28.0, 30.0]));
                }
                v.push((IAct::ClipClear, [14.0, 300.0, 120.0, 28.0]));
            }
            2 => {
                // details of the picked tile on the left, the 2 x 3 tiles on the right
                v.push((IAct::Card, [14.0, 56.0, 300.0, 272.0]));
                for k in 0..6 {
                    v.push((IAct::QTile(k), [326.0 + (k % 2) as f32 * 140.0, 56.0 + (k / 2) as f32 * 92.0, 134.0, 84.0]));
                }
                if qsel == 0 {
                    for i in 0..self.nets.len().min(5) {
                        v.push((IAct::Wifi(i), [22.0, 118.0 + i as f32 * 32.0, 284.0, 28.0]));
                    }
                }
                v.push((ISL_QUICK[qsel.min(5)].4, [22.0, 288.0, 284.0, 32.0]));
            }
            3 => {
                v.push((IAct::WinKey(b'N'), [24.0, 70.0, IW - 48.0, 48.0]));
                v.push((IAct::Open("ms-settings:notifications"), [24.0, 130.0, IW - 48.0, 48.0]));
            }
            _ => {
                v.push((IAct::Glass(false), [96.0, 54.0, 84.0, 32.0]));
                v.push((IAct::Glass(true), [188.0, 54.0, 84.0, 32.0]));
                v.push((IAct::TextCol(false), [352.0, 54.0, 84.0, 32.0]));
                v.push((IAct::TextCol(true), [444.0, 54.0, 84.0, 32.0]));
                for k in 0..TINTS.len() {
                    v.push((IAct::Tint(k), [96.0 + k as f32 * 40.0, 98.0, 30.0, 30.0]));
                }
                v.push((IAct::OutlineOn(false), [96.0, 138.0, 60.0, 32.0]));
                v.push((IAct::OutlineOn(true), [164.0, 138.0, 60.0, 32.0]));
                for k in 0..OUTLINES.len() {
                    v.push((IAct::OutlineCol(k), [240.0 + k as f32 * 34.0, 141.0, 26.0, 26.0]));
                }
                for (i, c) in ISL_TOGGLES.iter().enumerate() {
                    v.push((IAct::Cmd(*c), [14.0 + (i % 2) as f32 * 300.0, 188.0 + (i / 2) as f32 * 36.0, 290.0, 34.0]));
                }
            }
        }
        v
    }

    /// show or hide the whole island (hidden while the dock is locked)
    unsafe fn island_show(&mut self, show: bool) {
        if let Some(i) = self.isl.as_mut() {
            if i.shown == show {
                return;
            }
            i.shown = show;
            i.open = 0.0;
            i.want = false;
            i.slider = false;
            i.press = None;
            i.hover = None;
            i.last = Instant::now();
            i.rebuild = true;
            i.dirty = true;
            let _ = ShowWindow(i.hwnd, if show && !self.paused { SW_SHOWNOACTIVATE } else { SW_HIDE });
        }
    }

    /// hide the island while a full-screen app is in front
    unsafe fn island_pause(&mut self, pause: bool) {
        if let Some(i) = self.isl.as_mut() {
            if i.shown {
                let _ = ShowWindow(i.hwnd, if pause { SW_HIDE } else { SW_SHOWNOACTIVATE });
                i.dirty = true;
            }
        }
    }

    /// once a second: keep clock, battery, music and volume fresh
    unsafe fn island_slow(&mut self) {
        let (shown, open, dragging) = match self.isl.as_ref() {
            Some(i) => (i.shown, i.open > 0.5, i.slider),
            None => return,
        };
        if !shown {
            return;
        }
        if open && !dragging {
            self.vol = volume();
        }
        let m = self.media.lock().map(|g| g.clone()).unwrap_or_default();
        let key = format!(
            "{}|{:?}|{}|{}|{}|{}|{:?}|{}{}{}{}{}|{}",
            clock_strings().0, battery(), m.title, m.artist, m.playing, self.nets.len(), self.vol,
            self.light, self.autohide, self.hide_taskbar, self.autostart, self.locked as u8 + 2 * optimizer_on() as u8 + 4 * winblur::on() as u8, widgets::sig()
        );
        if let Some(i) = self.isl.as_mut() {
            if i.key != key {
                i.key = key;
                i.rebuild = true;
                i.dirty = true;
            }
        }
    }

    /// rebuild every piece of text (after the text colour or glass colour changed)
    unsafe fn rebuild_text(&mut self) {
        self.build_static();
        self.build_popup();
        if let Some(i) = self.isl.as_mut() {
            i.rebuild = true;
            i.dirty = true;
        }
        self.dirty = true;
        self.wake();
    }

    /// is this quick-settings tile "on" (lit up white)?
    fn island_lit(&self, k: usize) -> bool {
        match k {
            0 => self.nets.iter().any(|n| n.2),
            2 => self.isl.as_ref().map_or(false, |i| i.flight),
            _ => false,
        }
    }

    /// remember what you copy (kept in memory only, never saved to disk)
    unsafe fn island_clip(&mut self) {
        let seq = GetClipboardSequenceNumber();
        let Some(i) = self.isl.as_mut() else { return };
        if seq == i.clip_seq {
            return;
        }
        match clip_read() {
            Err(()) => {} // busy right now, try again next tick
            Ok(r) => {
                i.clip_seq = seq;
                if let Some(t) = r {
                    if !t.trim().is_empty() {
                        i.clips.retain(|c| *c != t);
                        i.clips.insert(0, t);
                        i.clips.truncate(7);
                        i.rebuild = true;
                        i.dirty = true;
                    }
                }
            }
        }
    }

    unsafe fn island_tick(&mut self) {
        if self.paused {
            return;
        }
        match self.isl.as_ref() {
            Some(i) if i.shown => {}
            _ => return,
        }
        self.island_clip();
        let mut c = POINT::default();
        let _ = GetCursorPos(&mut c);
        let now = Instant::now();
        let mon_top = self.mon.top as f32;
        let mut scan = false;
        let rebuild: bool;
        let dirty: bool;
        let ms: u32;
        {
            let isl = self.isl.as_mut().unwrap();
            let dt = now.duration_since(isl.last).as_secs_f32().min(0.1);
            isl.last = now;
            let u = isl.ui;
            let (w, h) = (lerp(PILL_W, IW, isl.open) * u, lerp(PILL_H, IH, isl.open) * u);
            let pad = 8.0 * u;
            let mid = (isl.wx + isl.pw / 2) as f32;
            let (cx, cy) = (c.x as f32, c.y as f32);
            // hover is decided by where the mouse really is, so it can never get "stuck" open
            let hot = cx >= mid - w / 2.0 - pad && cx <= mid + w / 2.0 + pad && cy >= mon_top - 2.0 && cy <= mon_top + h + pad;
            if hot || isl.slider {
                isl.want = true;
                isl.close_at = now + Duration::from_millis(350);
            } else if now >= isl.close_at {
                isl.want = false;
            }
            if isl.want && isl.open < 0.05 && !isl.scanned {
                isl.scanned = true;
                scan = true;
            }
            if !isl.want {
                isl.scanned = false;
            }
            let target = if isl.want { 1.0 } else { 0.0 };
            let d = target - isl.open;
            let mut anim = false;
            if d.abs() > 0.004 {
                isl.open += d * (1.0 - (-dt * 14.0).exp());
                anim = true;
            } else if isl.open != target {
                isl.open = target;
                anim = true;
            }
            if anim {
                isl.dirty = true;
                if isl.open == 0.0 {
                    isl.hover = None;
                    isl.press = None;
                }
            }
            // the clickable area is only as big as what you can see
            let (w2, h2) = ((lerp(PILL_W, IW, isl.open) * u).round() as i32, (lerp(PILL_H, IH, isl.open) * u).round() as i32);
            if (w2, h2) != isl.rgn {
                let rx = (isl.pw - w2) / 2;
                SetWindowRgn(isl.hwnd, CreateRectRgn(rx - 1, 0, rx + w2 + 1, h2 + 1), false);
                isl.rgn = (w2, h2);
            }
            rebuild = isl.rebuild;
            dirty = isl.dirty;
            ms = if anim || isl.open > 0.01 || isl.want { 16u32 } else { 80u32 };
        }
        if scan {
            self.wifi_scan(None);
            self.vol = volume();
            let fl = flight_on();
            if let Some(i) = self.isl.as_mut() {
                i.flight = fl;
                i.rebuild = true;
                i.dirty = true;
            }
        }
        if rebuild || scan {
            self.island_build();
        }
        if dirty || scan {
            self.island_render();
            if let Some(i) = self.isl.as_mut() {
                i.dirty = false;
            }
        }
        if let Some(i) = self.isl.as_mut() {
            if i.interval != ms {
                SetTimer(i.hwnd, 1, ms, None);
                i.interval = ms;
            }
        }
    }

    unsafe fn island_slide(&mut self, x: f32, hits: &[(IAct, [f32; 4])], u: f32) {
        if let Some((_, r)) = hits.iter().find(|h| matches!(h.0, IAct::Slider)) {
            let v = (x - (r[0] + 10.0) * u) / ((r[2] - 20.0) * u);
            self.set_volume(v);
            if let Some(i) = self.isl.as_mut() {
                i.rebuild = true;
                i.dirty = true;
            }
        }
    }

    /// kind: 0 = move, 1 = button down, 2 = button up, 3 = capture lost
    unsafe fn island_mouse(&mut self, x: f32, y: f32, kind: u8) {
        let (u, hwnd, open) = match self.isl.as_ref() {
            Some(i) => (i.ui, i.hwnd, i.open),
            None => return,
        };
        if kind == 3 {
            if let Some(i) = self.isl.as_mut() {
                i.slider = false;
                i.press = None;
            }
            return;
        }
        if open < 0.98 {
            return;
        }
        let hits = self.island_hits();
        let idx = hits.iter().rposition(|(_, r)| inside(&[r[0] * u, r[1] * u, r[2] * u, r[3] * u], x, y));
        match kind {
            0 => {
                if self.isl.as_ref().map_or(false, |i| i.slider) {
                    self.island_slide(x, &hits, u);
                }
                if let Some(i) = self.isl.as_mut() {
                    if i.hover != idx {
                        i.hover = idx;
                        i.dirty = true;
                    }
                }
            }
            1 => {
                if let Some(k) = idx {
                    if matches!(hits[k].0, IAct::Slider) {
                        if let Some(i) = self.isl.as_mut() {
                            i.slider = true;
                        }
                        SetCapture(hwnd);
                        self.island_slide(x, &hits, u);
                    } else if let IAct::Widget(n) = hits[k].0 {
                        widgets::tile(n);
                    } else if let Some(i) = self.isl.as_mut() {
                        i.press = Some(k);
                    }
                }
            }
            _ => {
                let was_slider = self.isl.as_mut().map_or(false, |i| std::mem::replace(&mut i.slider, false));
                let pressed = self.isl.as_mut().and_then(|i| i.press.take());
                let _ = ReleaseCapture();
                if was_slider {
                    return;
                }
                if let (Some(p), Some(k)) = (pressed, idx) {
                    if p == k {
                        self.island_act(hits[k].0);
                    }
                }
            }
        }
    }

    unsafe fn island_act(&mut self, a: IAct) {
        match a {
            IAct::Tab(t) => {
                if let Some(i) = self.isl.as_mut() {
                    i.tab = t;
                    i.hover = None;
                }
                if t == 0 || t == 2 {
                    self.wifi_scan(None);
                    self.vol = volume();
                }
            }
            IAct::Mute => {
                if let Some(e) = endpoint() {
                    let _ = e.SetMute(!self.vol.1, std::ptr::null());
                }
                self.vol = volume();
            }
            IAct::Slider => {}
            IAct::Wifi(i) => {
                if let Some(n) = self.nets.get(i) {
                    if !n.2 {
                        let name = n.0.clone();
                        self.wifi_scan(Some(name));
                    }
                }
            }
            IAct::Open(p) => open_path(p),
            IAct::WinKey(k) => press_win(Some(k)),
            IAct::Media(cmd) => self.media_click(cmd),
            IAct::Cmd(c) => self.on_command(c, None),
            IAct::Tint(k) => {
                TINT.store(if k == 0 { 0 } else { TINTS[k].1 | 0x0100_0000 }, Relaxed);
                self.save_all();
                self.rebuild_text(); // black glass forces white text
            }
            IAct::TextCol(black) => {
                TEXT_BLACK.store(black, Relaxed);
                self.save_all();
                self.rebuild_text();
            }
            IAct::OutlineOn(on) => {
                OUTLINE_ON.store(on, Relaxed);
                self.save_all();
                self.dirty = true;
                self.wake();
            }
            IAct::OutlineCol(k) => {
                OUTLINE_COL.store(OUTLINES[k], Relaxed);
                OUTLINE_ON.store(true, Relaxed);
                self.save_all();
                self.dirty = true;
                self.wake();
            }
            IAct::QTile(k) => {
                if let Some(i) = self.isl.as_mut() {
                    i.qsel = k;
                }
                if k == 0 {
                    self.wifi_scan(None);
                }
            }
            IAct::Glass(light) => {
                if light != self.light {
                    self.on_command(3, None);
                }
            }
            IAct::Keys(k) => send_keys(k),
            IAct::Card => {}
            IAct::Clip(n) => {
                let got = self.isl.as_ref().map(|x| (x.hwnd, x.clips.get(n).cloned()));
                if let Some((h, Some(t))) = got {
                    clip_write(h, &t);
                }
            }
            IAct::ClipClear => {
                if let Some(i) = self.isl.as_mut() {
                    i.clips.clear();
                }
            }
            IAct::Widget(_) => {} // dragged, not clicked
            IAct::AddWidget => {}
            IAct::Power => self.set_popup(Popup::Power),
        }
        if let Some(i) = self.isl.as_mut() {
            i.rebuild = true;
            i.dirty = true;
        }
    }

    /// text and glyph textures for the pill and the open panel
    unsafe fn island_build(&mut self) {
        let (u, dev, tab, clips, widgets, qsel) = match self.isl.as_ref() {
            Some(i) => (i.ui, i.gfx.dev.clone(), i.tab, i.clips.clone(), i.widgets.clone(), i.qsel),
            None => return,
        };
        let lit: [bool; 6] = std::array::from_fn(|k| self.island_lit(k));
        let (date, bglyph) = (clock_strings().1, battery_glyph().unwrap_or_default());
        let s = |v: f32| (v * u).round() as i32;
        let time = clock_strings().0;
        let bat = battery();
        let m = self.media.lock().map(|g| g.clone()).unwrap_or_default();
        let (vol, nets, busy) = (self.vol, self.nets.clone(), self.wifi_rx.is_some());
        let toggles: [(&str, bool); 8] = [
            ("Auto-hide dock", self.autohide),
            ("Hide Windows taskbar", self.hide_taskbar),
            ("Start with Windows", self.autostart),
            ("Open apps maximized", data_dir().join("maximize.txt").exists()),
            ("Lock dock", self.locked),
            ("Check for updates", false),
            ("Optimize PC (free RAM)", optimizer_on()),
            ("See-through blur", winblur::on()),
        ];

        // the small pill: the Marshall wordmark
        let tex_pill = marshall_tex(&dev, s(PILL_W), s(PILL_H), s(20.0), text_black());

        // the open panel
        let fb = |hdc: HDC| {
            let text = |t: &str, face: PCWSTR, size: f32, gray: u8, r: [f32; 4], align: DRAW_TEXT_FORMAT| {
                dt(hdc, t, face, s(size), 400, gray,
                   RECT { left: s(r[0]), top: s(r[1]), right: s(r[0] + r[2]), bottom: s(r[1] + r[3]) },
                   align | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX);
            };
            let (font, icons) = (w!("Segoe UI"), w!("Segoe Fluent Icons"));
            // tab bar
            for (i, g) in ["\u{E80F}", "\u{E8C8}", "\u{E701}", "\u{E7E7}", "\u{E713}"].iter().enumerate() {
                text(g, icons, 18.0, if i == tab { 255 } else { 175 }, [14.0 + i as f32 * 52.0, 10.0, 46.0, 34.0], DT_CENTER);
            }
            let right = match bat {
                Some((p, _)) => format!("{time}   {p}%"),
                None => time.clone(),
            };
            text(&right, font, 15.0, 215, [IW - 170.0, 10.0, 156.0, 34.0], DT_RIGHT);

            match tab {
                0 => {
                    // music card (any app Windows sees playing: Spotify, YouTube, ...)
                    text("\u{E8D6}", icons, 30.0, 220, [26.0, 68.0, 64.0, 64.0], DT_CENTER);
                    let (title, artist) = if m.has { (m.title.clone(), m.artist.clone()) } else { ("Nothing playing".to_string(), String::new()) };
                    dt(hdc, &title, font, s(17.0), 600, 255,
                       RECT { left: s(100.0), top: s(68.0), right: s(334.0), bottom: s(94.0) },
                       DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX);
                    text(&artist, font, 13.0, 180, [100.0, 96.0, 234.0, 22.0], DT_LEFT);
                    let state = if !m.has { "Play something on your PC" } else if m.playing { "Playing" } else { "Paused" };
                    text(state, font, 12.0, 150, [100.0, 118.0, 234.0, 22.0], DT_LEFT);
                    let play = if m.playing { "\u{E769}" } else { "\u{E768}" };
                    for (g, x, wd) in [("\u{E892}", 100.0, 44.0), (play, 150.0, 52.0), ("\u{E893}", 208.0, 44.0)] {
                        text(g, icons, 20.0, 255, [x, 146.0, wd, 40.0], DT_CENTER);
                    }
                    // volume
                    text(if vol.1 { "\u{E74F}" } else { "\u{E767}" }, icons, 18.0, 255, [14.0, 204.0, 44.0, 36.0], DT_CENTER);
                    text(&format!("{}%", (vol.0 * 100.0).round()), font, 13.0, 230, [296.0, 204.0, 48.0, 36.0], DT_RIGHT);
                    // tools
                    for (i, t) in ISL_TOOLS.iter().enumerate() {
                        let (x, y) = (358.0 + (i % 2) as f32 * 128.0, 56.0 + (i / 2) as f32 * 46.0);
                        text(t.0, icons, 16.0, 255, [x + 8.0, y, 28.0, 38.0], DT_CENTER);
                        text(t.1, font, 13.0, 255, [x + 38.0, y, 80.0, 38.0], DT_LEFT);
                    }
                    // desktop widgets: click a tile to remove it, + to add one
                    let names = widgets::tiles();
                    for (k, name) in names.iter().enumerate() {
                        let x = 14.0 + k as f32 * 128.0;
                        text(name, font, 17.0, 255, [x, 266.0, 120.0, 28.0], DT_CENTER);
                        text("\u{00D7}  Remove", font, 11.0, 170, [x, 298.0, 120.0, 20.0], DT_CENTER);
                    }
                    text("+", font, 34.0, 255, [14.0 + names.len() as f32 * 128.0, 262.0, 120.0, 46.0], DT_CENTER);
                }
                1 => {
                    if clips.is_empty() {
                        text("Copy some text and it will show up here", font, 14.0, 190, [24.0, 56.0, IW - 48.0, 34.0], DT_LEFT);
                    }
                    for (i, c) in clips.iter().take(7).enumerate() {
                        let one: String = c.chars().map(|ch| if ch == '\r' || ch == '\n' || ch == '\t' { ' ' } else { ch }).collect();
                        text(one.trim(), font, 14.0, 255, [26.0, 56.0 + i as f32 * 34.0, IW - 52.0, 30.0], DT_LEFT);
                    }
                    text("Clear all", font, 13.0, 255, [14.0, 300.0, 120.0, 28.0], DT_CENTER);
                    text("Click an item to copy it again. Kept in memory only.", font, 12.0, 150, [150.0, 300.0, IW - 164.0, 28.0], DT_RIGHT);
                }
                2 => {
                    let connected = nets.iter().find(|n| n.2).map(|n| n.0.clone());
                    for (k, q) in ISL_QUICK.iter().enumerate() {
                        if lit[k] {
                            continue; // lit tiles get dark text from the second texture
                        }
                        let (x, y) = (326.0 + (k % 2) as f32 * 140.0, 56.0 + (k / 2) as f32 * 92.0);
                        text(q.0, icons, 22.0, 255, [x, y + 10.0, 134.0, 32.0], DT_CENTER);
                        text(q.1, font, 13.0, 255, [x, y + 48.0, 134.0, 26.0], DT_CENTER);
                    }
                    let q = &ISL_QUICK[qsel.min(5)];
                    dt(hdc, q.1, font, s(18.0), 600, 255,
                       RECT { left: s(26.0), top: s(62.0), right: s(302.0), bottom: s(90.0) },
                       DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                    if qsel == 0 {
                        let st = connected.clone().map(|c| format!("Connected to {c}")).unwrap_or_else(|| "Not connected".to_string());
                        text(&st, font, 12.0, 180, [26.0, 90.0, 276.0, 22.0], DT_LEFT);
                        if nets.is_empty() {
                            text(if busy { "Searching\u{2026}" } else { "No networks found" }, font, 14.0, 200, [26.0, 118.0, 276.0, 28.0], DT_LEFT);
                        }
                        for (i, (name, signal, on)) in nets.iter().take(5).enumerate() {
                            let y = 118.0 + i as f32 * 32.0;
                            text(name, font, 14.0, 255, [30.0, y, 190.0, 28.0], DT_LEFT);
                            let r = if *on { "Connected".to_string() } else { format!("{signal}%") };
                            text(&r, font, 12.0, 190, [220.0, y, 82.0, 28.0], DT_RIGHT);
                        }
                    } else {
                        dt(hdc, q.2, font, s(13.0), 400, 190,
                           RECT { left: s(26.0), top: s(96.0), right: s(302.0), bottom: s(280.0) },
                           DT_LEFT | DT_TOP | DT_WORDBREAK | DT_NOPREFIX);
                    }
                    text(q.3, font, 13.0, 255, [22.0, 288.0, 284.0, 32.0], DT_CENTER);
                }
                3 => {
                    text("Open notification center", font, 15.0, 255, [24.0, 70.0, IW - 48.0, 48.0], DT_CENTER);
                    text("Notification settings", font, 15.0, 255, [24.0, 130.0, IW - 48.0, 48.0], DT_CENTER);
                    dt(hdc, "Windows doesn't let other apps read your notifications, so these buttons open the real ones.", font, s(13.0), 400, 170,
                       RECT { left: s(24.0), top: s(196.0), right: s(IW - 24.0), bottom: s(270.0) },
                       DT_LEFT | DT_TOP | DT_WORDBREAK | DT_NOPREFIX);
                }
                _ => {
                    text("Glass", font, 14.0, 200, [20.0, 54.0, 70.0, 32.0], DT_LEFT);
                    text("Dark", font, 14.0, 255, [96.0, 54.0, 84.0, 32.0], DT_CENTER);
                    text("Light", font, 14.0, 255, [188.0, 54.0, 84.0, 32.0], DT_CENTER);
                    text("Text", font, 14.0, 200, [300.0, 54.0, 50.0, 32.0], DT_LEFT);
                    text("White", font, 14.0, 255, [352.0, 54.0, 84.0, 32.0], DT_CENTER);
                    text("Black", font, 14.0, 255, [444.0, 54.0, 84.0, 32.0], DT_CENTER);
                    text("Colour", font, 14.0, 200, [20.0, 98.0, 70.0, 30.0], DT_LEFT);
                    text("Outline", font, 14.0, 200, [20.0, 138.0, 70.0, 32.0], DT_LEFT);
                    text("Off", font, 14.0, 255, [96.0, 138.0, 60.0, 32.0], DT_CENTER);
                    text("On", font, 14.0, 255, [164.0, 138.0, 60.0, 32.0], DT_CENTER);
                    for (i, (label, on)) in toggles.iter().enumerate() {
                        let (x, y) = (14.0 + (i % 2) as f32 * 300.0, 188.0 + (i / 2) as f32 * 36.0);
                        if *on {
                            text("\u{E73E}", icons, 13.0, 255, [x + 8.0, y, 24.0, 34.0], DT_CENTER);
                        }
                        text(label, font, 14.0, 255, [x + 38.0, y, 246.0, 34.0], DT_LEFT);
                    }
                }
            }
        };
        let tex_body = text_tex(&dev, s(IW), s(IH), &fb);
        // dark text for the tiles that are lit up white
        let fl = |hdc: HDC| {
            for (k, q) in ISL_QUICK.iter().enumerate() {
                if !lit[k] {
                    continue;
                }
                let (x, y) = (326.0 + (k % 2) as f32 * 140.0, 56.0 + (k / 2) as f32 * 92.0);
                dt(hdc, q.0, w!("Segoe Fluent Icons"), s(22.0), 400, 255,
                   RECT { left: s(x), top: s(y + 10.0), right: s(x + 134.0), bottom: s(y + 42.0) },
                   DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
                dt(hdc, q.1, w!("Segoe UI"), s(13.0), 400, 255,
                   RECT { left: s(x), top: s(y + 48.0), right: s(x + 134.0), bottom: s(y + 74.0) },
                   DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
            }
        };
        let tex_lit = if tab == 2 && lit.iter().any(|b| *b) { text_tex_c(&dev, s(IW), s(IH), &fl, true) } else { None };

        if let Some(i) = self.isl.as_mut() {
            i.tex_pill = tex_pill;
            i.tex_body = tex_body;
            i.tex_lit = tex_lit;
            i.rebuild = false;
        }
    }

    unsafe fn island_render(&self) {
        let Some(isl) = self.isl.as_ref() else { return };
        let g = &isl.gfx;
        let Some(rtv) = g.rtv.clone() else { return };
        let ctx = &g.ctx;
        let u = isl.ui;
        let (pw, ph) = (isl.pw as f32, isl.ph as f32);
        ctx.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None::<&ID3D11DepthStencilView>);
        ctx.ClearRenderTargetView(&rtv, &[0.0, 0.0, 0.0, 0.0]);
        ctx.RSSetViewports(Some(&[D3D11_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: pw, Height: ph, MinDepth: 0.0, MaxDepth: 1.0 }]));
        ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
        ctx.VSSetShader(&g.vs, None);
        ctx.PSSetSamplers(0, Some(&[Some(g.samp.clone())]));
        let bf = [0.0f32; 4];
        ctx.OMSetBlendState(&g.blend, Some(&bf), 0xffff_ffff);
        ctx.VSSetConstantBuffers(0, Some(&[Some(g.cb.clone())]));
        ctx.PSSetConstantBuffers(0, Some(&[Some(g.cb.clone())]));

        let e = isl.open;
        let (w, h) = (lerp(PILL_W, IW, e) * u, lerp(PILL_H, IH, e) * u);
        let x = ((pw - w) / 2.0).round();
        let rad = lerp(13.0, IR, e) * u;
        let tv = TINT.load(Relaxed);
        // the glass starts above the screen edge so only the bottom corners look rounded
        let mut cb = CB {
            rect: [0.0, 0.0, pw, ph],
            win: [pw, ph, 0.0, 0.0],
            body: [x, -rad, w, h + rad],
            opts: [rad, if self.light { 1.0 } else { 0.0 }, if self.gfx.extra_ready { 1.0 } else { 0.0 }, -1.0],
            tint: user_tint(),
            rimc: user_rim(),
        };
        g.set_cb(&cb);
        ctx.PSSetShader(&g.ps_glass, None);
        ctx.PSSetShaderResources(0, Some(&[g.backdrop_srv.clone()]));
        ctx.Draw(4, 0);

        if e < 0.02 {
            if let Some(t) = &isl.tex_pill {
                ctx.PSSetShader(&g.ps_icon, None);
                cb.rect = [x, 0.0, w, h];
                g.set_cb(&cb);
                ctx.PSSetShaderResources(0, Some(&[Some(t.clone())]));
                ctx.Draw(4, 0);
            }
        } else if e > 0.98 {
            ctx.PSSetShader(&g.ps_pill, None);
            let pill = |cb: &mut CB, r: [f32; 4], radius: f32, fill: f32, ring: f32| {
                cb.rect = r;
                cb.opts = [radius, fill, ring, 0.0];
                g.set_cb(cb);
                ctx.Draw(4, 0);
            };
            let hits = self.island_hits();
            for (i, (act, r)) in hits.iter().enumerate() {
                let hov = isl.hover == Some(i);
                let rect = rr([r[0] * u, r[1] * u, r[2] * u, r[3] * u]);
                let mut ring_a = 0.18f32;
                let (fill, radius) = match act {
                    IAct::QTile(k) => {
                        if isl.qsel == *k {
                            ring_a = 0.9;
                        }
                        (if self.island_lit(*k) { 0.85 } else if hov { 0.2 } else { 0.1 }, 14.0)
                    }
                    IAct::TextCol(b) => (if *b == TEXT_BLACK.load(Relaxed) { 0.24 } else if hov { 0.16 } else { 0.08 }, 12.0),
                    IAct::OutlineOn(b) => (if *b == OUTLINE_ON.load(Relaxed) { 0.24 } else if hov { 0.16 } else { 0.08 }, 12.0),
                    IAct::OutlineCol(k) => {
                        if OUTLINE_ON.load(Relaxed) && OUTLINE_COL.load(Relaxed) == OUTLINES[*k] {
                            pill(&mut cb, rr([rect[0] - 4.0 * u, rect[1] - 4.0 * u, rect[2] + 8.0 * u, rect[3] + 8.0 * u]), (rect[2] + 8.0 * u) / 2.0, 0.0, 1.0);
                        }
                        continue;
                    }
                    IAct::Tab(t) => (if *t == isl.tab { 0.22 } else if hov { 0.12 } else { 0.0 }, 12.0),
                    IAct::Slider => {
                        let (tx, tw, mid) = (rect[0] + 10.0 * u, rect[2] - 20.0 * u, rect[1] + rect[3] / 2.0);
                        let vv = self.vol.0.clamp(0.0, 1.0);
                        pill(&mut cb, rr([tx, mid - 3.0 * u, tw, 6.0 * u]), 3.0 * u, 0.2, 0.0);
                        pill(&mut cb, rr([tx, mid - 3.0 * u, tw * vv, 6.0 * u]), 3.0 * u, 0.85, 0.0);
                        pill(&mut cb, rr([tx + tw * vv - 8.0 * u, mid - 8.0 * u, 16.0 * u, 16.0 * u]), 8.0 * u, 1.0, 0.0);
                        continue;
                    }
                    IAct::Wifi(k) => (if self.nets.get(*k).map_or(false, |n| n.2) { 0.2 } else if hov { 0.12 } else { 0.0 }, 10.0),
                    IAct::Tint(k) => {
                        let on = if tv == 0 { *k == 0 } else { *k > 0 && (TINTS[*k].1 | 0x0100_0000) == tv };
                        if on {
                            pill(&mut cb, rr([rect[0] - 4.0 * u, rect[1] - 4.0 * u, rect[2] + 8.0 * u, rect[3] + 8.0 * u]), (rect[2] + 8.0 * u) / 2.0, 0.0, 1.0);
                        }
                        continue;
                    }
                    IAct::Glass(l) => (if *l == self.light { 0.24 } else if hov { 0.16 } else { 0.08 }, 12.0),
                    IAct::Mute => (if hov { 0.16 } else { 0.08 }, 12.0),
                    IAct::Card => (0.08, 16.0),
                    _ => (if hov { 0.2 } else { 0.1 }, 12.0),
                };
                pill(&mut cb, rect, radius * u, fill, ring_a);
            }
            // text and icons, then the colour swatches on top
            ctx.PSSetShader(&g.ps_icon, None);
            let quad = |cb: &mut CB, s: &ID3D11ShaderResourceView, r: [f32; 4]| {
                cb.rect = r;
                g.set_cb(cb);
                ctx.PSSetShaderResources(0, Some(&[Some(s.clone())]));
                ctx.Draw(4, 0);
            };
            if let Some(t) = &isl.tex_body {
                quad(&mut cb, t, [0.0, 0.0, pw, ph]);
            }
            if let Some(t) = &isl.tex_lit {
                quad(&mut cb, t, [0.0, 0.0, pw, ph]);
            }
            if isl.tab == 4 {
                for (act, r) in hits.iter() {
                    let rect = rr([r[0] * u, r[1] * u, r[2] * u, r[3] * u]);
                    match act {
                        IAct::Tint(k) => {
                            if let Some(Some(t)) = isl.swatches.get(*k) {
                                quad(&mut cb, t, rect);
                            }
                        }
                        IAct::OutlineCol(k) => {
                            if let Some(Some(t)) = isl.swatches2.get(*k) {
                                quad(&mut cb, t, rect);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        let _ = g.sc.Present(0, DXGI_PRESENT(0));
    }
}

// ---------------------------------------------------------------- window proc
fn lo(lp: LPARAM) -> f32 {
    (lp.0 & 0xffff) as u16 as i16 as f32
}
fn hi(lp: LPARAM) -> f32 {
    ((lp.0 >> 16) & 0xffff) as u16 as i16 as f32
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
    if p.is_null() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    if (*p).lmode {
        let row = |y: f32| {
            let r = (y / (*p).ui - LHEAD - 4.0) / LROW;
            (r >= 0.0 && ((*p).top + r as usize) < (&(*p).hits).len() && r < LROWS as f32).then(|| (*p).top + r as usize)
        };
        match msg {
            WM_MOUSEMOVE => {
                if let Some(i) = row(hi(lp)) {
                    if i != (*p).sel {
                        (*p).sel = i;
                        (*p).dirty = true;
                        (*p).wake();
                    }
                }
                return LRESULT(0);
            }
            WM_LBUTTONUP => {
                if let Some(i) = row(hi(lp)) {
                    (*p).launcher_run(i);
                }
                return LRESULT(0);
            }
            WM_MOUSEWHEEL => {
                (*p).launcher_move(((wp.0 >> 16) as u16 as i16) < 0);
                return LRESULT(0);
            }
            WM_MOUSELEAVE => {
                (*p).tracking = false;
                return LRESULT(0);
            }
            WM_LBUTTONDOWN | WM_RBUTTONUP => return LRESULT(0),
            _ => {}
        }
    }
    // the floating button shown while locked: drag to move, click to unlock
    if (*p).puck {
        match msg {
            WM_LBUTTONDOWN => {
                let mut c = POINT::default();
                let _ = GetCursorPos(&mut c);
                (*p).puck_grab = Some((c.x, c.y, (*p).puck_pos));
                (*p).puck_moved = false;
                SetCapture(hwnd);
                return LRESULT(0);
            }
            WM_MOUSEMOVE => {
                (*p).puck_drag();
                return LRESULT(0);
            }
            WM_LBUTTONUP => {
                let held = (*p).puck_grab.take().is_some();
                let _ = ReleaseCapture();
                if held && (*p).puck_moved {
                    let pos = (*p).puck_pos;
                    let _ = std::fs::write(data_dir().join("puck.txt"), format!("{} {}", pos.0, pos.1));
                    (*p).gfx.dup = None;
                    (*p).gfx.ensure_dup();
                } else if held {
                    (*p).on_command(11, None);
                }
                return LRESULT(0);
            }
            WM_MOUSELEAVE => {
                (*p).tracking = false;
                return LRESULT(0);
            }
            WM_RBUTTONUP | WM_MOUSEWHEEL | WM_CAPTURECHANGED => return LRESULT(0),
            _ => {}
        }
    }
    match msg {
        WM_SETCURSOR => {
            if (*p).resizing || (*p).hover == Some(Zone::Grip) {
                if let Ok(c) = LoadCursorW(None, IDC_SIZEWE) {
                    SetCursor(c);
                    return LRESULT(1);
                }
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        WM_MOUSEMOVE => {
            (*p).mx = lo(lp);
            (*p).my = hi(lp);
            if (*p).sliding {
                (*p).slide_to(lo(lp));
            }
            if (*p).resizing {
                (*p).resize_to(lo(lp));
                (*p).dirty = true;
                (*p).wake();
                return LRESULT(0);
            }
            if (*p).drag_item.is_some() && !(*p).dragging {
                let (sx, sy) = (*p).press_xy;
                let d = ((lo(lp) - sx).powi(2) + (hi(lp) - sy).powi(2)).sqrt();
                if d > 6.0 * (*p).ui {
                    (*p).dragging = true;
                    (*p).drag_cx = lo(lp);
                }
            }
            if (*p).dragging {
                (*p).drag_move(lo(lp));
            }
            let z = (*p).zone_at(lo(lp), hi(lp));
            if z != (*p).hover {
                (*p).hover = z;
                (*p).dirty = true;
            }
            if !(*p).tracking {
                let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                let _ = TrackMouseEvent(&mut t);
                (*p).tracking = true;
            }
            (*p).wake();
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            (*p).mx = -1000.0;
            (*p).my = -1000.0;
            (*p).tracking = false;
            (*p).hover = None;
            (*p).dirty = true;
            (*p).hide_at = Instant::now() + Duration::from_millis(450);
            (*p).wake();
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let z = (*p).zone_at(lo(lp), hi(lp));
            (*p).press = z;
            if z.is_none() && matches!((*p).popup, Popup::Wifi | Popup::Sound | Popup::Menu | Popup::Tray) && !inside(&(*p).layout().popup, lo(lp), hi(lp)) {
                (*p).set_popup(Popup::None);
            }
            (*p).press_xy = (lo(lp), hi(lp));
            if z == Some(Zone::Grip) {
                (*p).end_search(false);
                (*p).resizing = true;
                (*p).apply_size();
            }
            if z == Some(Zone::PopupBtn(1)) && matches!((*p).popup, Popup::Sound) {
                (*p).sliding = true;
                (*p).slide_to(lo(lp));
            }
            if let Some(Zone::App(i)) = z {
                (*p).drag_item = Some(i);
            }
            SetCapture(hwnd);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            (*p).sliding = false;
            if (*p).resizing {
                (*p).end_resize();
                (*p).press = None;
                let _ = ReleaseCapture();
                return LRESULT(0);
            }
            let was_drag = (*p).dragging;
            let _ = ReleaseCapture();
            if was_drag {
                if (*p).dragging {
                    (*p).drop_drag();
                }
            } else {
                (*p).drag_item = None;
                let z = (*p).zone_at(lo(lp), hi(lp));
                if let Some(z) = z {
                    if Some(z) == (*p).press {
                        (*p).on_click(z);
                    }
                }
            }
            (*p).press = None;
            LRESULT(0)
        }
        WM_CHAR => {
            if (*p).search_active {
                let c = wp.0 as u32 as u16;
                if c >= 32 && c != 127 {
                    (*p).query.push(c);
                } else if c == 8 {
                    let q = &mut (*p).query;
                    let n = q.len();
                    if n >= 2 && (q[n - 1] & 0xFC00) == 0xDC00 {
                        q.pop();
                    }
                    q.pop();
                }
                (*p).caret_t = Instant::now();
                (*p).caret_on = true;
                (*p).build_search();
                (*p).scroll = 0;
                if matches!((*p).popup, Popup::Apps) {
                    (*p).build_popup();
                }
                if (*p).lmode && c != 9 && c != 13 && c != 27 {
                    (*p).launcher_refresh();
                }
                (*p).dirty = true;
                (*p).wake();
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            match wp.0 as u32 {
                0x1B => {
                    if (*p).search_active {
                        (*p).end_search(true);
                    } else if !matches!((*p).popup, Popup::None) {
                        (*p).popup_click(usize::MAX);
                    }
                }
                0x26 | 0x28 if (*p).lmode => (*p).launcher_move(wp.0 == 0x28),
                0x0D => {
                    if (*p).search_active {
                        (*p).submit_search();
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let up = ((wp.0 >> 16) as u16 as i16) > 0;
            if matches!((*p).popup, Popup::Apps) {
                (*p).scroll_by(!up);
            } else if matches!((*p).popup, Popup::Sound) {
                let v = (*p).vol.0 + if up { 0.02 } else { -0.02 };
                (*p).set_volume(v);
            } else {
                (*p).app_wheel(up);
                (*p).wake();
            }
            LRESULT(0)
        }
        WM_ALTSPACE => {
            (*p).toggle_launcher();
            LRESULT(0)
        }
        WM_SYSCHAR => LRESULT(0),
        WM_SYSCOMMAND if wp.0 & 0xFFF0 == SC_KEYMENU as usize => LRESULT(0),
        WM_SYSKEYDOWN if (*p).lmode => {
            match wp.0 as u32 {
                k @ 0x31..=0x35 => {
                    let i = (*p).top + (k - 0x31) as usize;
                    (*p).launcher_run(i);
                }
                0x73 => (*p).end_search(true), // Alt+F4 closes the panel, not the dock
                _ => {}
            }
            LRESULT(0)
        }
        WM_WINKEY => {
            if (*p).search_active {
                (*p).end_search(true);
            } else {
                (*p).begin_search();
            }
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            if (*p).search_active {
                (*p).end_search(false);
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            if (*p).resizing {
                (*p).end_resize();
            }
            if (*p).dragging {
                (*p).drop_drag();
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let z = (*p).zone_at(lo(lp), hi(lp));
            // inside the tray flyout but not on an icon: nothing to show
            if z.is_none() && matches!((*p).popup, Popup::Tray) && inside(&(*p).layout().popup, lo(lp), hi(lp)) {
                return LRESULT(0);
            }
            let (kind, target) = match z {
                Some(Zone::App(i)) => (1u8, (&(*p).items).get(i).map(|it| it.path.clone())),
                Some(Zone::PopupBtn(i)) if matches!((*p).popup, Popup::Tray) => (2u8, (&(*p).tray_apps).get(i).map(|a| a.1.clone())),
                _ => (0u8, None),
            };
            (*p).menu_kind = if target.is_some() { kind } else { 0 };
            (*p).menu_target = target;
            (*p).menu_x = lo(lp);
            if matches!((*p).popup, Popup::Menu) {
                (*p).set_popup(Popup::None);
            }
            (*p).flyout(Popup::Menu);
            LRESULT(0)
        }
        WM_TIMER => {
            match wp.0 {
                TIMER_FRAME => (*p).tick(),
                TIMER_SLOW => (*p).slow_tick(),
                _ => {}
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let _ = ValidateRect(hwnd, None);
            (*p).dirty = true;
            (*p).tick();
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_MOUSEACTIVATE => LRESULT(3), // MA_NOACTIVATE
        WM_DESTROY => {
            if (*p).hide_taskbar {
                set_taskbar(true);
                restore_work_area();
            }
            let _ = KillTimer(hwnd, TIMER_FRAME);
            let _ = KillTimer(hwnd, TIMER_SLOW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            APP.store(0, Relaxed); // the island's window proc must not touch the app after this
            if let Some(i) = (*p).isl.as_ref() {
                let _ = DestroyWindow(i.hwnd);
            }
            drop(Box::from_raw(p));
            PostQuitMessage(0);
            LRESULT(0)
        }
        m if m == (*p).tb_msg && (*p).tb_msg != 0 => {
            // explorer restarted: taskbar was re-created
            if (*p).hide_taskbar {
                (*p).apply_taskbar();
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}


// ---------------------------------------------------------------- crash recorder (writes %APPDATA%\MarshallFlow\crash.txt / log.txt)
fn log(msg: &str) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(data_dir().join("log.txt")) {
        let _ = writeln!(f, "{msg}");
    }
}

unsafe extern "system" fn crash_handler(info: *mut EXCEPTION_POINTERS) -> i32 {
    let rec = (*info).ExceptionRecord;
    let code = (*rec).ExceptionCode.0 as u32;
    if code == 0xC000_0005 {
        set_taskbar(true);
        let addr = (*rec).ExceptionAddress as usize;
        let bt = std::backtrace::Backtrace::force_capture();
        let _ = std::fs::write(data_dir().join("crash.txt"), format!("access violation at {addr:#x}\n{bt}"));
    }
    0 // EXCEPTION_CONTINUE_SEARCH: let Windows handle it as usual
}

fn install_crash_recorder() {
    let _ = std::fs::remove_file(data_dir().join("log.txt"));
    let _ = std::fs::remove_file(data_dir().join("crash.txt"));
    std::panic::set_hook(Box::new(|i| {
        let bt = std::backtrace::Backtrace::force_capture();
        let _ = std::fs::write(data_dir().join("crash.txt"), format!("panic: {i}\n{bt}"));
    }));
    unsafe {
        AddVectoredExceptionHandler(1, Some(crash_handler));
    }
}

// ---------------------------------------------------------------- main
/// Helper copy of the app: waits for the dock to end (even if killed or crashed), then shows the taskbar.
unsafe fn watch(pid: u32) {
    let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) else { return };
    WaitForSingleObject(h, INFINITE);
    let _ = CloseHandle(h);
    std::thread::sleep(Duration::from_millis(1500));
    // if another dock is already running (after an update), leave the taskbar to it
    if let Ok(m) = CreateMutexW(None, false, w!("Local\\MarshallFlowDock")) {
        let running = GetLastError() == ERROR_ALREADY_EXISTS;
        let _ = CloseHandle(m);
        if !running {
            set_taskbar(true);
            restore_work_area();
        }
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() == 3 && a[1] == "--watch" {
        if let Ok(pid) = a[2].parse() {
            unsafe { watch(pid) };
        }
        return;
    }
    if a.len() == 4 && a[1] == "--optimize" {
        optimize_run(a[2] == "apply", Path::new(&a[3]));
        return;
    }
    install_crash_recorder();
    widgets::start();
    unsafe {
        if let Err(e) = run() {
            msgbox(&format!("Marshall Flow failed to start:\n{e}"));
        }
    }
}

unsafe fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--restore") {
        set_taskbar(true);
        restore_work_area();
        return Ok(());
    }
    let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    let (light, autohide, hide_cfg) = load_cfg();
    TINT.store(load_tint(), Relaxed);
    {
        let (tb, oo, oc) = load_look();
        TEXT_BLACK.store(tb, Relaxed);
        OUTLINE_ON.store(oo, Relaxed);
        OUTLINE_COL.store(oc, Relaxed);
    }
    let hide = hide_cfg && !args.iter().any(|a| a == "--show-taskbar");

    // single instance (right after an update the old copy needs a moment to quit)
    let updated = args.iter().any(|a| a == "--updated");
    let mut tries = 0;
    let _mutex = loop {
        let m = CreateMutexW(None, true, w!("Local\\MarshallFlowDock"))?;
        if GetLastError() != ERROR_ALREADY_EXISTS {
            break m;
        }
        let _ = CloseHandle(m);
        tries += 1;
        if !updated || tries > 40 {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(250));
    };
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(&exe).arg("--watch").arg(std::process::id().to_string()).spawn();
        let _ = std::fs::remove_file(exe.with_file_name("MarshallFlow.old.exe"));
        let _ = std::fs::remove_file(exe.with_file_name("MarshallFlow.new.exe"));
    }
    let (upd_tx, upd_rx) = channel::<(u32, UpResult)>();

    let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    let ui = GetDpiForSystem() as f32 / 96.0;

    let hinst: HINSTANCE = GetModuleHandleW(None)?.into();
    let class = w!("MarshallFlowDock");
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(wndproc),
        hInstance: hinst,
        hCursor: LoadCursorW(None, IDC_ARROW)?,
        lpszClassName: class,
        ..Default::default()
    };
    if RegisterClassExW(&wc) == 0 {
        return Err(windows::core::Error::from_win32());
    }

    let mon_h = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
    let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let _ = GetMonitorInfoW(mon_h, &mut mi);
    let mon = mi.rcMonitor;

    let pinned = load_pinned();
    let n0 = pinned.len().clamp(1, MAX_ITEMS);
    let win_w = win_w_px(n0, false, ui);
    let win_h = (WIN_H * ui).round() as i32;
    let x = mon.left + ((mon.right - mon.left) - win_w) / 2;
    let y = mon.bottom - win_h;

    log("1 start");
    let hwnd = CreateWindowExW(
        WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
        class,
        w!("Marshall Flow"),
        WS_POPUP,
        x,
        y,
        win_w,
        win_h,
        None,
        None,
        hinst,
        None,
    )?;

    // keep our own window out of the desktop capture (otherwise the glass would see itself)
    // Hiding from capture makes live glass possible, but blanks the dock in screenshots and blocks NVIDIA desktop recording
    let live = data_dir().join("liveglass.txt").exists();
    let excluded = live && SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE).is_ok();

    log("2 window made");
    let gfx = Gfx::new(hwnd, win_w as u32, win_h as u32, mon)?;
    log("3 graphics ready");

    // now-playing worker (reads the Windows media session, runs commands)
    let media = Arc::new(Mutex::new(Media::default()));
    let (media_tx, media_rx) = channel::<MediaCmd>();
    {
        let st = media.clone();
        std::thread::spawn(move || media_thread(st, media_rx));
    }

    let mut app = Box::new(App {
        hwnd,
        gfx,
        items: Vec::new(),
        pinned,
        icon_cache: HashMap::new(),
        tex: Tex::default(),
        mon,
        ui,
        win_w,
        win_h,
        mx: -1000.0,
        my: -1000.0,
        tracking: false,
        hover: None,
        light,
        autohide,
        slide: 0.0,
        hidden: false,
        hide_at: Instant::now() + Duration::from_millis(1800),
        menu_open: false,
        hide_taskbar: hide,
        autostart: autostart_enabled(),
        run_order: Vec::new(),
        press: None,
        press_xy: (0.0, 0.0),
        drag_item: None,
        dragging: false,
        drag_cx: 0.0,
        query: Vec::new(),
        search_active: false,
        caret_on: true,
        caret_t: Instant::now(),
        caret_x: 0.0,
        prev_fg: HWND::default(),
        popup: Popup::None,
        upd_gen: 0,
        upd_tx,
        upd_rx,
        repo: load_repo(),
        tb_msg: RegisterWindowMessageW(w!("TaskbarCreated")),
        region_mode: 2,
        paused: false,
        interval: 0,
        dirty: true,
        last: Instant::now(),
        media,
        media_tx,
        media_key: String::new(),
        clock_key: String::new(),
        qs_key: String::new(),
        apps: Vec::new(),
        shot: !excluded,
        base_ui: ui,
        want_w: std::fs::read_to_string(data_dir().join("width.txt")).ok().and_then(|t| t.trim().parse().ok()).unwrap_or(0.0),
        dock_w: 0.0,
        first: 0,
        qs_n: 3,
        sliding: false,
        vol: (0.0, false),
        nets: Vec::new(),
        wifi_rx: None,
        seen: None,
        locked: data_dir().join("lock.txt").exists(),
        puck: false,
        puck_pos: std::fs::read_to_string(data_dir().join("puck.txt"))
            .ok()
            .and_then(|t| t.split_once(' ').and_then(|(x, y)| Some((x.parse().ok()?, y.trim().parse().ok()?))))
            .unwrap_or((mon.right - 80, mon.top + (mon.bottom - mon.top) * 7 / 10)),
        puck_grab: None,
        puck_moved: false,
        menu_x: 0.0,
        lmode: false,
        hits: Vec::new(),
        hit_icons: Vec::new(),
        sel: 0,
        top: 0,
        procs: None,
        menu_target: None,
        menu_kind: 0,
        resizing: false,
        scroll: 0,
        tiles: Vec::new(),
        tray_apps: Vec::new(),
        tray_icons: Vec::new(),
        tray_rx: None,
        isl: None,
    });
    if !excluded {
        app.gfx.dup = None; // visible to capture -> built-in backdrop
        app.gfx.frozen = true;
    }
    log("4 app built");
    app.build_static();
    log("5 textures built");
    app.refresh_items(true);
    log("6 items loaded");
    let ptr = Box::into_raw(app);
    SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
    APP.store(ptr as isize, Relaxed);
    TINT.store(load_tint(), Relaxed);
    let (tb, oo, oc) = load_look();
    TEXT_BLACK.store(tb, Relaxed);
    OUTLINE_ON.store(oo, Relaxed);
    OUTLINE_COL.store(oc, Relaxed);
    // the top island is optional: if it can't start, the dock still works
    match make_island(hinst, mon, (*ptr).base_ui, !(*ptr).puck, &(*ptr).gfx) {
        Ok(i) => {
            if excluded && SetWindowDisplayAffinity(i.hwnd, WDA_EXCLUDEFROMCAPTURE).is_ok() {
                if let Some(t) = i.gfx.backdrop.clone() {
                    (*ptr).gfx.extra = Some((t, i.wx - mon.left, 0, i.pw as u32, i.ph as u32));
                }
            }
            (*ptr).isl = Some(i);
        }
        Err(e) => log(&format!("island failed: {e}")),
    }

    if hide {
        (*ptr).apply_taskbar();
    }
    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    SetTimer(hwnd, TIMER_SLOW, 1000, None);
    log("7 window shown");
    hook_win_key(hwnd);
    uwp_apps(); // load the app list now, so the first search is complete
    (*ptr).wake();
    (*ptr).tick();
    log("8 first frame drawn");

    let mut m = MSG::default();
    while GetMessageW(&mut m, None, 0, 0).as_bool() {
        let _ = TranslateMessage(&m);
        DispatchMessageW(&m);
    }
    Ok(())
}

/// Windows' own blur, on a plain window kept right under the dock. Nothing copies the screen, so captures still work.
mod winblur {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicIsize, AtomicU8, Ordering::Relaxed};
    use windows::core::{s, w};
    use windows::Win32::Foundation::*;
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    use windows::Win32::UI::WindowsAndMessaging::*;

    static ON: AtomicU8 = AtomicU8::new(2); // 2 = not read yet
    static WIN: AtomicIsize = AtomicIsize::new(0);

    fn file() -> std::path::PathBuf { super::data_dir().join("winblur.txt") }

    pub fn on() -> bool {
        let v = ON.load(Relaxed);
        if v < 2 {
            return v == 1;
        }
        let v = file().exists();
        ON.store(v as u8, Relaxed);
        v
    }

    pub fn toggle() {
        let v = !on();
        ON.store(v as u8, Relaxed);
        if v {
            let _ = std::fs::write(file(), "1");
        } else {
            let _ = std::fs::remove_file(file());
        }
    }

    #[repr(C)]
    struct Accent { state: u32, flags: u32, color: u32, anim: u32 }
    #[repr(C)]
    struct Attr { attr: u32, data: *mut c_void, size: usize }

    unsafe extern "system" fn proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        if m == WM_NCHITTEST {
            return LRESULT(-1); // clicks pass through
        }
        DefWindowProcW(h, m, wp, lp)
    }

    unsafe fn create() -> Option<HWND> {
        let inst = GetModuleHandleW(None).ok()?;
        let class = w!("MarshallFlowBlur");
        let wc = WNDCLASSW { lpfnWndProc: Some(proc), hInstance: inst.into(), lpszClassName: class, hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0), ..Default::default() };
        RegisterClassW(&wc);
        let h = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST, class, w!(""), WS_POPUP, 0, 0, 1, 1, None, None, inst, None).ok()?;
        let user = GetModuleHandleW(w!("user32.dll")).ok()?;
        let f = GetProcAddress(user, s!("SetWindowCompositionAttribute"))?;
        let f: unsafe extern "system" fn(HWND, *mut Attr) -> BOOL = std::mem::transmute(f);
        let mut a = Accent { state: 4, flags: 0, color: 0x0100_0000, anim: 0 }; // acrylic blur
        let mut d = Attr { attr: 19, data: &mut a as *mut _ as *mut c_void, size: std::mem::size_of::<Accent>() };
        let _ = f(h, &mut d);
        Some(h)
    }

    static LAST: std::sync::Mutex<[i32; 5]> = std::sync::Mutex::new([0; 5]);

    /// r = x, y, width, height inside the dock window
    pub unsafe fn place(dock: HWND, r: [f32; 4], radius: f32, show: bool) {
        let mut h = HWND(WIN.load(Relaxed) as *mut c_void);
        if !show {
            if !h.is_invalid() {
                let _ = ShowWindow(h, SW_HIDE);
            }
            return;
        }
        if h.is_invalid() {
            let Some(n) = create() else { return };
            h = n;
            WIN.store(h.0 as isize, Relaxed);
        }
        let mut d = RECT::default();
        let _ = GetWindowRect(dock, &mut d);
        let now = [d.left + r[0].round() as i32, d.top + r[1].round() as i32, r[2].round() as i32, r[3].round() as i32, (radius * 2.0) as i32];
        let _ = SetWindowPos(h, dock, now[0], now[1], now[2], now[3], SWP_NOACTIVATE | SWP_SHOWWINDOW);
        let mut last = LAST.lock().unwrap();
        if *last != now {
            *last = now;
            // the system owns the region after this call
            let rgn = CreateRoundRectRgn(0, 0, now[2] + 1, now[3] + 1, now[4], now[4]);
            SetWindowRgn(h, rgn, true);
        }
    }
}

/// Chooser shown when an app on the dock has several windows: press 1-9 or click; the cross closes one.
mod picker {
    use super::*;
    use std::sync::Mutex;

    static WINS: Mutex<Vec<isize>> = Mutex::new(Vec::new());
    static OPEN: AtomicIsize = AtomicIsize::new(0);
    use std::sync::atomic::AtomicIsize;
    const W: i32 = 420;
    const ROW: i32 = 40;

    fn k() -> f32 { unsafe { (GetSystemMetrics(SM_CYSCREEN) as f32 / 1080.0).max(1.0) } }
    fn px(v: i32) -> i32 { (v as f32 * k()) as i32 }

    pub unsafe fn windows_of(path: &str) -> Vec<HWND> {
        let mut all: Vec<HWND> = Vec::new();
        let _ = EnumWindows(Some(enum_cb), LPARAM(&mut all as *mut Vec<HWND> as isize));
        all.retain(|&h| exe_of(h).map(|(p, _)| p.eq_ignore_ascii_case(path)).unwrap_or(false));
        // a stable order, so 1 and 2 don't swap places after switching
        all.sort_by_key(|h| h.0 as isize);
        all
    }

    pub unsafe fn show(wins: Vec<HWND>) {
        close();
        let Ok(inst) = GetModuleHandleW(None) else { return };
        let class = w!("MarshallFlowPicker");
        let wc = WNDCLASSW { lpfnWndProc: Some(proc), hInstance: inst.into(), lpszClassName: class, hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(), ..Default::default() };
        RegisterClassW(&wc);
        let n = wins.len() as i32;
        *WINS.lock().unwrap() = wins.iter().map(|h| h.0 as isize).collect();
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        let (wd, ht) = (px(W), px(n * ROW + 16));
        let x = (p.x - wd / 2).clamp(0, (GetSystemMetrics(SM_CXSCREEN) - wd).max(0));
        let y = (p.y - ht - px(50)).max(0);
        let Ok(h) = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_TOPMOST, class, w!(""), WS_POPUP, x, y, wd, ht, None, None, inst, None) else { return };
        SetWindowRgn(h, CreateRoundRectRgn(0, 0, wd + 1, ht + 1, px(24), px(24)), true);
        OPEN.store(h.0 as isize, Relaxed);
        let _ = ShowWindow(h, SW_SHOW);
        let _ = SetForegroundWindow(h);
    }

    unsafe fn close() {
        let h = OPEN.swap(0, Relaxed);
        if h != 0 {
            let _ = DestroyWindow(HWND(h as *mut c_void));
        }
    }

    unsafe fn go(i: usize) {
        let target = WINS.lock().unwrap().get(i).copied();
        let Some(t) = target else { return };
        let t = HWND(t as *mut c_void);
        if IsIconic(t).as_bool() {
            let _ = ShowWindow(t, SW_RESTORE);
        }
        super::bring(t);
        close();
    }

    unsafe fn paint(h: HWND) {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(h, &mut ps);
        let light = widgets::is_light();
        let (bg, fg) = if light { (0x00EB_EBEB, 0x0014_1414) } else { (0x0018_1616, 0x00F5_F5F5) };
        let mut r = RECT::default();
        let _ = GetClientRect(h, &mut r);
        let brush = CreateSolidBrush(COLORREF(bg));
        FillRect(dc, &r, brush);
        let _ = DeleteObject(brush);
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, COLORREF(fg));
        let font = CreateFontW(-px(15), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, w!("Segoe UI"));
        let old = SelectObject(dc, font);
        let wins = WINS.lock().unwrap().clone();
        for (i, &t) in wins.iter().enumerate() {
            let mut name = [0u16; 256];
            let len = GetWindowTextW(HWND(t as *mut c_void), &mut name).max(0) as usize;
            let top = px(8 + i as i32 * ROW);
            let flags = DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX;
            let mut line: Vec<u16> = format!("{}    {}", i + 1, String::from_utf16_lossy(&name[..len])).encode_utf16().collect();
            let mut a = RECT { left: px(18), top, right: px(W - 52), bottom: top + px(ROW) };
            DrawTextW(dc, &mut line, &mut a, flags);
            let mut cross: Vec<u16> = "\u{2715}".encode_utf16().collect();
            let mut b = RECT { left: px(W - 46), top, right: px(W - 10), bottom: top + px(ROW) };
            DrawTextW(dc, &mut cross, &mut b, flags | DT_CENTER);
        }
        SelectObject(dc, old);
        let _ = DeleteObject(font);
        let _ = EndPaint(h, &ps);
    }

    unsafe extern "system" fn proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        match m {
            WM_PAINT => paint(h),
            WM_KEYDOWN => match wp.0 as u32 {
                0x1B => close(),
                c @ 0x31..=0x39 => go((c - 0x31) as usize),
                c @ 0x61..=0x69 => go((c - 0x61) as usize), // number pad
                _ => {}
            },
            WM_LBUTTONUP => {
                let x = (lp.0 & 0xFFFF) as i16 as i32;
                let y = ((lp.0 >> 16) & 0xFFFF) as i16 as i32;
                let i = ((y - px(8)) / px(ROW)).max(0) as usize;
                if x < px(W - 50) {
                    go(i);
                } else {
                    let t = {
                        let mut w = WINS.lock().unwrap();
                        (i < w.len()).then(|| w.remove(i))
                    };
                    if let Some(t) = t {
                        // ask it to close, so it can still prompt about unsaved work
                        let _ = PostMessageW(HWND(t as *mut c_void), WM_CLOSE, WPARAM(0), LPARAM(0));
                    }
                    close();
                }
            }
            WM_ACTIVATE if wp.0 & 0xFFFF == 0 && OPEN.load(Relaxed) == h.0 as isize => {
                OPEN.store(0, Relaxed);
                let _ = DestroyWindow(h);
            }
            _ => return DefWindowProcW(h, m, wp, lp),
        }
        LRESULT(0)
    }
}
