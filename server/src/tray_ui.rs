//! DuoSound v3.2 native Win32 **Per-Monitor V2 DPI-Aware + GDI+ Anti-Aliased** Liquid Glass UI.
//! Inspired by TeamBitChord/BitChord (Apple Music dark mode):
//! - Zero bitmap stretching blur at 125% / 150% / 200% Windows scaling
//! - Smooth anti-aliased rounded glass cards, pills, specular alpha rims, and circles via GDI+
//! - True ClearType / AntiAliasGridFit typography (Segoe UI Variable / Segoe UI + Consolas)
//! - Crisp 1:1 QR plate, animated 12-bar EQ visualizer, live Spatial 3D + EQ + Bitrate + Boost X200
//! - Friendly device labels (Galaxy Tab A9+, Redmi 12 5G), Solo / All routing, Remove, Hide, Lock, Re-sync

use crate::control_server::revoke_and_disconnect;
use crate::dsp::{boost_pct_to_gain, DspControls, EqPreset, SpatialMode};
use crate::net_info::{check_firewall_rules, preferred_lan_ip, request_firewall_fix, FirewallStatus};
use crate::protocol::{build_qr_uri, DEFAULT_BEACON_PORT};
use crate::security::{generate_pairing_code, TokenStore};
use crate::udp_engine::SessionManager;
use qrcode::QrCode;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::UdpSocket;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIconBuilder};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject,
    EndPaint, InvalidateRect, SelectObject, PAINTSTRUCT, SRCCOPY,
};
use windows::Win32::Graphics::GdiPlus::{
    FillModeAlternate, GdipAddPathArc, GdipClosePathFigure, GdipCreateFont,
    GdipCreateFontFamilyFromName, GdipCreateFromHDC, GdipCreatePath, GdipCreatePen1,
    GdipCreateSolidFill, GdipCreateStringFormat, GdipDeleteBrush, GdipDeleteFont,
    GdipDeleteFontFamily, GdipDeleteGraphics, GdipDeletePath, GdipDeletePen,
    GdipDeleteStringFormat, GdipDrawPath, GdipDrawString, GdipFillEllipse, GdipFillPath,
    GdipFillRectangle, GdipSetPixelOffsetMode, GdipSetSmoothingMode, GdipSetStringFormatAlign,
    GdipSetStringFormatLineAlign, GdipSetTextRenderingHint, GdiplusShutdown, GdiplusStartup,
    GdiplusStartupInput, GpBrush, GpFont, GpFontFamily, GpGraphics, GpPath, GpPen, GpSolidFill,
    GpStringFormat, PixelOffsetModeHighQuality, RectF, SmoothingModeHighQuality,
    StringAlignmentCenter, StringAlignmentFar, StringAlignmentNear,
    TextRenderingHintClearTypeGridFit, UnitPixel, UnitPoint,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, GetDpiForWindow, SetProcessDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetMessageW,
    GetWindowLongPtrW, LoadCursorW, PostQuitMessage, RegisterClassW, SetTimer, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, TranslateMessage, CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW,
    GWLP_USERDATA, IDC_ARROW, MSG, SWP_NOACTIVATE, SWP_NOZORDER, SW_HIDE, SW_SHOW, WM_CLOSE,
    WM_CREATE, WM_DESTROY, WM_DPICHANGED, WM_ERASEBKGND, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_PAINT, WM_TIMER, WNDCLASSW, WS_CAPTION, WS_MINIMIZEBOX, WS_SYSMENU, WS_VISIBLE,
};

// Logical canvas size at 96 DPI (automatically scaled cleanly to native monitor DPI)
const LOGICAL_W: f32 = 888.0;
const LOGICAL_H: f32 = 576.0;

// GDI+ ARGB color helper
const fn argb(a: u8, r: u8, g: u8, b: u8) -> u32 {
    ((a as u32) << 24) | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
}

// BitChord / Apple Music Liquid Glass Dark Palette (with real alpha specular rims!)
const C_OLED: u32 = argb(255, 0x0A, 0x0A, 0x0C);
const C_GLASS: u32 = argb(255, 0x15, 0x15, 0x19);
const C_GLASS_ALT: u32 = argb(255, 0x1D, 0x1D, 0x23);
const C_ELEV: u32 = argb(255, 0x26, 0x26, 0x2E);
const C_ELEV_HOVER: u32 = argb(255, 0x33, 0x33, 0x3E);
const C_RIM: u32 = argb(34, 255, 255, 255);      // crisp 13% white glass border
const C_RIM_SPEC: u32 = argb(64, 255, 255, 255); // soft top rim highlight
const C_TEXT: u32 = argb(255, 0xF5, 0xF5, 0xF7);
const C_TEXT_2: u32 = argb(255, 0xA1, 0xA1, 0xAA);
const C_TEXT_3: u32 = argb(255, 0x6B, 0x6B, 0x73);
const C_ACCENT: u32 = argb(255, 0xFA, 0x24, 0x3C); // BitChord crimson
const C_ACCENT_HOVER: u32 = argb(255, 0xFF, 0x45, 0x5B);
const C_ACCENT_SOFT: u32 = argb(56, 0xFA, 0x24, 0x3C);
const C_ACCENT_TEXT: u32 = argb(255, 0xFF, 0x6E, 0x7F);
const C_GREEN: u32 = argb(255, 0x30, 0xD1, 0x58);
const C_AMBER: u32 = argb(255, 0xFF, 0xD6, 0x0A);
const C_RED_SOFT: u32 = argb(255, 0xFF, 0x45, 0x3A);
const C_WHITE: u32 = argb(255, 0xFF, 0xFF, 0xFF);
const C_QR_DARK: u32 = argb(255, 0x0E, 0x0E, 0x11);
const C_DARK_INK: u32 = argb(255, 0x0A, 0x0A, 0x0C);

// DWM COLORREF (0x00BBGGRR)
const DWM_CAPTION_BG: u32 = 0x000C0A0A;
const DWM_CAPTION_TEXT: u32 = 0x00F7F5F5;

const TIMER_REFRESH: usize = 1;

// Logical geometry (all hit tests & drawing derive from exact same floats)
const SLIDER_X: f32 = 382.0;
const SLIDER_W: f32 = 442.0;
const SLIDER_Y: f32 = 250.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum HitId {
    None,
    HideCode,
    SpatialOff,
    SpatialWide,
    SpatialRoom3d,
    EqFlat,
    EqBass,
    EqVocal,
    EqHifi,
    Br96,
    Br160,
    Br256,
    BoostSlider,
    BtnPause,
    BtnResync,
    BtnNewCode,
    BtnLock,
    BtnFirewall,
    BtnQuit,
    AllOutput,
    SoloDevice(usize),
    KickDevice(usize),
}

#[derive(Clone, Copy)]
struct RectL {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl RectL {
    const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }
    fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.w && py >= self.y && py <= self.y + self.h
    }
}

fn hit_rects(device_count: usize) -> Vec<(HitId, RectL)> {
    let mut v = vec![
        (HitId::HideCode, RectL::new(258.0, 428.0, 58.0, 26.0)),
        // Spatial 3D segmented pills
        (HitId::SpatialOff, RectL::new(382.0, 140.0, 142.0, 32.0)),
        (HitId::SpatialWide, RectL::new(532.0, 140.0, 142.0, 32.0)),
        (HitId::SpatialRoom3d, RectL::new(682.0, 140.0, 142.0, 32.0)),
        // EQ presets (left group)
        (HitId::EqFlat, RectL::new(382.0, 182.0, 62.0, 26.0)),
        (HitId::EqBass, RectL::new(450.0, 182.0, 64.0, 26.0)),
        (HitId::EqVocal, RectL::new(520.0, 182.0, 62.0, 26.0)),
        (HitId::EqHifi, RectL::new(588.0, 182.0, 62.0, 26.0)),
        // Bitrate quality (right group)
        (HitId::Br96, RectL::new(668.0, 182.0, 48.0, 26.0)),
        (HitId::Br160, RectL::new(720.0, 182.0, 52.0, 26.0)),
        (HitId::Br256, RectL::new(776.0, 182.0, 48.0, 26.0)),
        // Boost slider track (generous vertical & horizontal knob grab zone)
        (HitId::BoostSlider, RectL::new(SLIDER_X - 12.0, SLIDER_Y - 14.0, SLIDER_W + 24.0, 34.0)),
        // All pill in devices header
        (HitId::AllOutput, RectL::new(714.0, 297.0, 56.0, 24.0)),
        // Bottom Liquid Glass dock (x=358..860)
        (HitId::BtnPause, RectL::new(370.0, 498.0, 92.0, 36.0)),
        (HitId::BtnResync, RectL::new(470.0, 498.0, 82.0, 36.0)),
        (HitId::BtnNewCode, RectL::new(560.0, 498.0, 86.0, 36.0)),
        (HitId::BtnLock, RectL::new(654.0, 498.0, 66.0, 36.0)),
        (HitId::BtnFirewall, RectL::new(728.0, 498.0, 74.0, 36.0)),
        (HitId::BtnQuit, RectL::new(810.0, 498.0, 36.0, 36.0)),
    ];
    for i in 0..device_count.min(4) {
        let ry = 334.0 + (i as f32) * 38.0;
        v.push((HitId::SoloDevice(i), RectL::new(698.0, ry + 5.0, 50.0, 24.0)));
        v.push((HitId::KickDevice(i), RectL::new(754.0, ry + 5.0, 74.0, 24.0)));
    }
    v
}

/// Maps common Android raw model strings to crisp friendly names for display.
fn friendly_device_name(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("sm-x216") || lower.contains("sm-x210") {
        "Galaxy Tab A9+".to_string()
    } else if lower.contains("23076rn4bi") || lower.contains("23076pc4bi") {
        "Redmi 12 5G".to_string()
    } else {
        raw.chars().take(22).collect()
    }
}

pub struct TrayContext {
    pub tcp_port: u16,
    pub udp_port: u16,
    pub cert_fp: String,
    pub pairing_code: Arc<Mutex<String>>,
    pub pairing_locked: Arc<AtomicBool>,
    pub streaming_enabled: Arc<AtomicBool>,
    pub dsp: Arc<DspControls>,
    pub stop: Arc<AtomicBool>,
    pub sessions: Arc<SessionManager>,
    pub token_store: Arc<Mutex<TokenStore>>,
    pub udp_socket: Arc<UdpSocket>,
    pub data_dir: std::path::PathBuf,
    cached_ip: Mutex<String>,
    cached_fw_ok: AtomicBool,
    cached_fw_label: Mutex<String>,
    hide_code: AtomicBool,
    hover_id: Mutex<HitId>,
    dragging_boost: AtomicBool,
    notice: Mutex<Option<String>>,
    cached_ram_mb: Mutex<u32>,
    rendered_device_ids: Mutex<Vec<String>>,
    meter_smooth: Mutex<[f32; 12]>,
    anim_tick: Mutex<u32>,
}

impl TrayContext {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        tcp_port: u16,
        udp_port: u16,
        cert_fp: String,
        pairing_code: Arc<Mutex<String>>,
        pairing_locked: Arc<AtomicBool>,
        streaming_enabled: Arc<AtomicBool>,
        dsp: Arc<DspControls>,
        stop: Arc<AtomicBool>,
        sessions: Arc<SessionManager>,
        token_store: Arc<Mutex<TokenStore>>,
        udp_socket: Arc<UdpSocket>,
        data_dir: std::path::PathBuf,
    ) -> Self {
        Self {
            tcp_port,
            udp_port,
            cert_fp,
            pairing_code,
            pairing_locked,
            streaming_enabled,
            dsp,
            stop,
            sessions,
            token_store,
            udp_socket,
            data_dir,
            cached_ip: Mutex::new("Detecting...".to_string()),
            cached_fw_ok: AtomicBool::new(false),
            cached_fw_label: Mutex::new("Checking".to_string()),
            hide_code: AtomicBool::new(false),
            hover_id: Mutex::new(HitId::None),
            dragging_boost: AtomicBool::new(false),
            notice: Mutex::new(None),
            cached_ram_mb: Mutex::new(0),
            rendered_device_ids: Mutex::new(Vec::new()),
            meter_smooth: Mutex::new([0.10; 12]),
            anim_tick: Mutex::new(0),
        }
    }

    fn short_fp(&self) -> String {
        if self.cert_fp.len() >= 12 {
            format!("{}-{}", &self.cert_fp[..6], &self.cert_fp[6..12])
        } else {
            self.cert_fp.clone()
        }
    }

    fn refresh_network_cache(&self) {
        let ip = preferred_lan_ip().to_string();
        if let Ok(mut g) = self.cached_ip.lock() {
            *g = ip;
        }
        let (ok, label) = match check_firewall_rules(self.tcp_port, self.udp_port) {
            FirewallStatus::Configured => (true, "Firewall OK".to_string()),
            FirewallStatus::Missing => (false, "Allow Firewall".to_string()),
            FirewallStatus::Unknown(_) => (false, "Check Firewall".to_string()),
        };
        self.cached_fw_ok.store(ok, Ordering::Relaxed);
        if let Ok(mut g) = self.cached_fw_label.lock() {
            *g = label;
        }
        self.refresh_ram_mb();
    }

    fn refresh_ram_mb(&self) {
        let mut pmc = PROCESS_MEMORY_COUNTERS {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            ..Default::default()
        };
        let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc, pmc.cb).as_bool() };
        if ok {
            let mb = (pmc.WorkingSetSize / (1024 * 1024)) as u32;
            if let Ok(mut g) = self.cached_ram_mb.lock() {
                *g = mb;
            }
        }
    }

    fn set_boost_from_logical_x(&self, lx: f32) {
        let t = ((lx - SLIDER_X) / SLIDER_W).clamp(0.0, 1.0);
        let pct = (100.0 + t * 100.0).round() as u16;
        let snapped = ((pct + 2) / 5 * 5).clamp(100, 200);
        self.dsp.set_boost_pct(snapped);
    }

    fn update_visualizer(&self, peak_l: u16, peak_r: u16, streaming: bool) {
        let tick = if let Ok(mut t) = self.anim_tick.lock() {
            *t = t.wrapping_add(1);
            *t
        } else {
            0
        };
        let pl = (peak_l as f32 / 1000.0).clamp(0.0, 1.0);
        let pr = (peak_r as f32 / 1000.0).clamp(0.0, 1.0);
        if let Ok(mut bars) = self.meter_smooth.lock() {
            for (i, slot) in bars.iter_mut().enumerate() {
                let side = if i < 6 { pl } else { pr };
                let target = if streaming && side > 0.015 {
                    let phase = (tick as f32 * 0.45) + (i as f32 * 0.85);
                    let shape = 0.50 + 0.50 * phase.sin().abs();
                    let weight = 1.0 - (((i % 6) as f32 - 2.5).abs() * 0.13);
                    (side * shape * weight).clamp(0.14, 1.0)
                } else {
                    0.10
                };
                *slot = *slot * 0.50 + target * 0.50;
            }
        }
    }

    fn kick_device_index(&self, idx: usize) {
        let dev_id = self.rendered_device_ids.lock().ok().and_then(|v| v.get(idx).cloned());
        if let Some(id) = dev_id {
            match revoke_and_disconnect(&self.token_store, &self.sessions, &id) {
                Ok(bye_pkts) => {
                    for (addr, wire) in bye_pkts {
                        let _ = self.udp_socket.try_send_to(&wire, addr);
                    }
                    if let Ok(mut n) = self.notice.lock() {
                        *n = Some("Device removed".to_string());
                    }
                }
                Err(e) => {
                    if let Ok(mut n) = self.notice.lock() {
                        *n = Some(format!("Failed to save removal: {e}"));
                    }
                }
            }
        }
    }

    fn toggle_solo_index(&self, idx: usize) {
        let dev_id = self.rendered_device_ids.lock().ok().and_then(|v| v.get(idx).cloned());
        if let Some(id) = dev_id {
            let current = self.sessions.solo_device();
            if current.as_deref() == Some(id.as_str()) {
                self.sessions.set_solo_device(None);
                if let Ok(mut n) = self.notice.lock() {
                    *n = Some("Output routed to all devices".to_string());
                }
            } else {
                self.sessions.set_solo_device(Some(id));
                if let Ok(mut n) = self.notice.lock() {
                    *n = Some("Output soloed to selected device".to_string());
                }
            }
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn window_scale(hwnd: HWND) -> f32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 {
        1.0
    } else {
        dpi as f32 / 96.0
    }
}

// === Anti-aliased GDI+ primitive helpers ===

unsafe fn gp_rounded_path(r: RectL, radius: f32, s: f32) -> *mut GpPath {
    let mut path: *mut GpPath = ptr::null_mut();
    let _ = GdipCreatePath(FillModeAlternate, &mut path);
    let x = r.x * s;
    let y = r.y * s;
    let w = r.w * s;
    let h = r.h * s;
    let d = (radius * 2.0 * s).min(w).min(h);
    let _ = GdipAddPathArc(path, x, y, d, d, 180.0, 90.0);
    let _ = GdipAddPathArc(path, x + w - d, y, d, d, 270.0, 90.0);
    let _ = GdipAddPathArc(path, x + w - d, y + h - d, d, d, 0.0, 90.0);
    let _ = GdipAddPathArc(path, x, y + h - d, d, d, 90.0, 90.0);
    let _ = GdipClosePathFigure(path);
    path
}

unsafe fn gp_fill_rect(g: *mut GpGraphics, r: RectL, color: u32, s: f32) {
    let mut b: *mut GpSolidFill = ptr::null_mut();
    let _ = GdipCreateSolidFill(color, &mut b);
    let _ = GdipFillRectangle(g, b as *mut GpBrush, r.x * s, r.y * s, r.w * s, r.h * s);
    let _ = GdipDeleteBrush(b as *mut GpBrush);
}

unsafe fn gp_fill_ellipse(g: *mut GpGraphics, x: f32, y: f32, w: f32, h: f32, color: u32, s: f32) {
    let mut b: *mut GpSolidFill = ptr::null_mut();
    let _ = GdipCreateSolidFill(color, &mut b);
    let _ = GdipFillEllipse(g, b as *mut GpBrush, x * s, y * s, w * s, h * s);
    let _ = GdipDeleteBrush(b as *mut GpBrush);
}

unsafe fn gp_glass_card(
    g: *mut GpGraphics,
    r: RectL,
    radius: f32,
    fill: u32,
    rim: u32,
    stroke_w: f32,
    s: f32,
) {
    let path = gp_rounded_path(r, radius, s);
    let mut b: *mut GpSolidFill = ptr::null_mut();
    let _ = GdipCreateSolidFill(fill, &mut b);
    let _ = GdipFillPath(g, b as *mut GpBrush, path);
    let _ = GdipDeleteBrush(b as *mut GpBrush);

    let mut pen: *mut GpPen = ptr::null_mut();
    let _ = GdipCreatePen1(rim, (stroke_w * s).max(1.0), UnitPixel, &mut pen);
    let _ = GdipDrawPath(g, pen, path);
    let _ = GdipDeletePen(pen);
    let _ = GdipDeletePath(path);
}

unsafe fn gp_specular_rim(g: *mut GpGraphics, r: RectL, radius: f32, s: f32) {
    let inset = RectL::new(r.x + 1.0, r.y + 1.0, r.w - 2.0, 1.0);
    let mut b: *mut GpSolidFill = ptr::null_mut();
    let _ = GdipCreateSolidFill(C_RIM_SPEC, &mut b);
    let _ = GdipFillRectangle(
        g,
        b as *mut GpBrush,
        (inset.x + radius * 0.7) * s,
        inset.y * s,
        (inset.w - radius * 1.4).max(4.0) * s,
        (1.0 * s).max(1.0),
    );
    let _ = GdipDeleteBrush(b as *mut GpBrush);
}

struct FontSet {
    brand: *mut GpFont,
    title: *mut GpFont,
    body: *mut GpFont,
    small: *mut GpFont,
    mono: *mut GpFont,
    mono_lg: *mut GpFont,
    fam_ui: *mut GpFontFamily,
    fam_mono: *mut GpFontFamily,
    fmt_left: *mut GpStringFormat,
    fmt_right: *mut GpStringFormat,
    fmt_center: *mut GpStringFormat,
}

impl FontSet {
    unsafe fn create(s: f32) -> Self {
        let mut fam_ui: *mut GpFontFamily = ptr::null_mut();
        let mut fam_mono: *mut GpFontFamily = ptr::null_mut();
        let ui_name = wide("Segoe UI");
        let mono_name = wide("Consolas");
        let _ = GdipCreateFontFamilyFromName(PCWSTR(ui_name.as_ptr()), ptr::null_mut(), &mut fam_ui);
        let _ = GdipCreateFontFamilyFromName(PCWSTR(mono_name.as_ptr()), ptr::null_mut(), &mut fam_mono);

        let mk = |fam: *mut GpFontFamily, pt: f32, style: i32| -> *mut GpFont {
            let mut f: *mut GpFont = ptr::null_mut();
            let _ = GdipCreateFont(fam, pt * s, style, UnitPoint, &mut f);
            f
        };

        let mut fmt_left: *mut GpStringFormat = ptr::null_mut();
        let mut fmt_right: *mut GpStringFormat = ptr::null_mut();
        let mut fmt_center: *mut GpStringFormat = ptr::null_mut();
        let _ = GdipCreateStringFormat(0, 0, &mut fmt_left);
        let _ = GdipCreateStringFormat(0, 0, &mut fmt_right);
        let _ = GdipCreateStringFormat(0, 0, &mut fmt_center);
        let _ = GdipSetStringFormatAlign(fmt_left, StringAlignmentNear);
        let _ = GdipSetStringFormatLineAlign(fmt_left, StringAlignmentCenter);
        let _ = GdipSetStringFormatAlign(fmt_right, StringAlignmentFar);
        let _ = GdipSetStringFormatLineAlign(fmt_right, StringAlignmentCenter);
        let _ = GdipSetStringFormatAlign(fmt_center, StringAlignmentCenter);
        let _ = GdipSetStringFormatLineAlign(fmt_center, StringAlignmentCenter);

        Self {
            brand: mk(fam_ui, 16.0, 1), // Bold
            title: mk(fam_ui, 11.0, 1),
            body: mk(fam_ui, 9.75, 0),
            small: mk(fam_ui, 8.75, 0),
            mono: mk(fam_mono, 9.5, 0),
            mono_lg: mk(fam_mono, 12.5, 1),
            fam_ui,
            fam_mono,
            fmt_left,
            fmt_right,
            fmt_center,
        }
    }
}

impl Drop for FontSet {
    fn drop(&mut self) {
        unsafe {
            let _ = GdipDeleteFont(self.brand);
            let _ = GdipDeleteFont(self.title);
            let _ = GdipDeleteFont(self.body);
            let _ = GdipDeleteFont(self.small);
            let _ = GdipDeleteFont(self.mono);
            let _ = GdipDeleteFont(self.mono_lg);
            let _ = GdipDeleteFontFamily(self.fam_ui);
            let _ = GdipDeleteFontFamily(self.fam_mono);
            let _ = GdipDeleteStringFormat(self.fmt_left);
            let _ = GdipDeleteStringFormat(self.fmt_right);
            let _ = GdipDeleteStringFormat(self.fmt_center);
        }
    }
}

unsafe fn gp_text(
    g: *mut GpGraphics,
    text: &str,
    font: *mut GpFont,
    r: RectL,
    fmt: *mut GpStringFormat,
    color: u32,
    s: f32,
) {
    let w = wide(text);
    let len = (w.len().saturating_sub(1)) as i32;
    if len <= 0 {
        return;
    }
    let rect = RectF {
        X: r.x * s,
        Y: r.y * s,
        Width: r.w * s,
        Height: r.h * s,
    };
    let mut b: *mut GpSolidFill = ptr::null_mut();
    let _ = GdipCreateSolidFill(color, &mut b);
    let _ = GdipDrawString(g, PCWSTR(w.as_ptr()), len, font, &rect, fmt, b as *mut GpBrush);
    let _ = GdipDeleteBrush(b as *mut GpBrush);
}

#[allow(clippy::too_many_arguments)]
unsafe fn gp_pill_btn(
    g: *mut GpGraphics,
    r: RectL,
    label: &str,
    font: *mut GpFont,
    fmt: *mut GpStringFormat,
    fill: u32,
    rim: u32,
    fg: u32,
    s: f32,
) {
    gp_glass_card(g, r, r.h * 0.5, fill, rim, 1.0, s);
    gp_text(g, label, font, r, fmt, fg, s);
}

unsafe fn render_frame(ctx: &TrayContext, hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    let screen_dc = BeginPaint(hwnd, &mut ps);
    let mut client = RECT::default();
    let _ = GetClientRect(hwnd, &mut client);
    let w = (client.right - client.left).max(1);
    let h = (client.bottom - client.top).max(1);
    let s = window_scale(hwnd);

    let mem_dc = CreateCompatibleDC(Some(screen_dc));
    let mem_bmp = CreateCompatibleBitmap(screen_dc, w, h);
    let old_bmp = SelectObject(mem_dc, mem_bmp.into());

    let mut g: *mut GpGraphics = ptr::null_mut();
    let _ = GdipCreateFromHDC(mem_dc, &mut g);
    let _ = GdipSetSmoothingMode(g, SmoothingModeHighQuality);
    let _ = GdipSetPixelOffsetMode(g, PixelOffsetModeHighQuality);
    let _ = GdipSetTextRenderingHint(g, TextRenderingHintClearTypeGridFit);

    // Pure OLED canvas
    gp_fill_rect(g, RectL::new(0.0, 0.0, w as f32 / s + 2.0, h as f32 / s + 2.0), C_OLED, s);

    let fonts = FontSet::create(s);

    let ip = ctx.cached_ip.lock().map(|v| v.clone()).unwrap_or_default();
    let fw_ok = ctx.cached_fw_ok.load(Ordering::Relaxed);
    let fw_label = ctx.cached_fw_label.lock().map(|v| v.clone()).unwrap_or_default();
    let code = ctx.pairing_code.lock().map(|v| v.clone()).unwrap_or_default();
    let hide = ctx.hide_code.load(Ordering::Relaxed);
    let locked = ctx.pairing_locked.load(Ordering::Relaxed);
    let streaming = ctx.streaming_enabled.load(Ordering::Relaxed);
    let hover = ctx.hover_id.lock().map(|v| *v).unwrap_or(HitId::None);
    let ram_mb = ctx.cached_ram_mb.lock().map(|v| *v).unwrap_or(0);
    let mode = ctx.dsp.spatial_mode();
    let eq = ctx.dsp.eq_preset();
    let bitrate = ctx.dsp.target_bitrate();
    let boost = ctx.dsp.boost_pct();
    let (peak_l, peak_r) = ctx.dsp.peaks();
    let devices = ctx.sessions.snapshot();
    ctx.update_visualizer(peak_l, peak_r, streaming);
    let bars = ctx.meter_smooth.lock().map(|v| *v).unwrap_or([0.10; 12]);

    // === LEFT PANE: Liquid Glass QR Artwork Card ===
    let left_card = RectL::new(24.0, 22.0, 314.0, 530.0);
    gp_glass_card(g, left_card, 18.0, C_GLASS, C_RIM, 1.0, s);
    gp_specular_rim(g, left_card, 18.0, s);

    gp_fill_ellipse(g, 48.0, 50.0, 14.0, 14.0, C_ACCENT, s);
    gp_text(g, "DuoSound", fonts.brand, RectL::new(70.0, 41.0, 128.0, 32.0), fonts.fmt_left, C_TEXT, s);
    gp_pill_btn(
        g,
        RectL::new(192.0, 47.0, 28.0, 19.0),
        "v3",
        fonts.small,
        fonts.fmt_center,
        C_ELEV,
        C_RIM,
        C_TEXT_2,
        s,
    );
    gp_text(
        g,
        "Scan with your phone or tablet",
        fonts.small,
        RectL::new(48.0, 74.0, 260.0, 18.0),
        fonts.fmt_left,
        C_TEXT_2,
        s,
    );

    // Bright matte-white QR card (the single luminous centerpiece)
    let qr_card = RectL::new(48.0, 104.0, 266.0, 266.0);
    gp_glass_card(g, qr_card, 16.0, C_WHITE, C_RIM_SPEC, 1.0, s);
    if locked {
        gp_text(g, "Pairing locked", fonts.title, RectL::new(48.0, 212.0, 266.0, 24.0), fonts.fmt_center, C_QR_DARK, s);
        gp_text(g, "Saved devices stay connected", fonts.small, RectL::new(48.0, 238.0, 266.0, 20.0), fonts.fmt_center, C_TEXT_3, s);
    } else if hide {
        gp_text(g, "QR hidden", fonts.title, RectL::new(48.0, 212.0, 266.0, 24.0), fonts.fmt_center, C_QR_DARK, s);
        gp_text(g, "Click Show to reveal code", fonts.small, RectL::new(48.0, 238.0, 266.0, 20.0), fonts.fmt_center, C_TEXT_3, s);
    } else {
        let qr_uri = build_qr_uri(&ip, ctx.tcp_port, ctx.udp_port, &code, &ctx.cert_fp);
        if let Ok(qr) = QrCode::new(qr_uri.as_bytes()) {
            let qw = qr.width() as f32;
            let module = ((226.0 / qw.max(1.0)) * s).floor() / s;
            let total = qw * module;
            let ox = qr_card.x + (qr_card.w - total) * 0.5;
            let oy = qr_card.y + (qr_card.h - total) * 0.5;
            let mut db: *mut GpSolidFill = ptr::null_mut();
            let _ = GdipCreateSolidFill(C_QR_DARK, &mut db);
            for y in 0..qr.width() {
                for x in 0..qr.width() {
                    if qr[(x, y)] == qrcode::Color::Dark {
                        let _ = GdipFillRectangle(
                            g,
                            db as *mut GpBrush,
                            (ox + x as f32 * module) * s,
                            (oy + y as f32 * module) * s,
                            module * s + 0.35,
                            module * s + 0.35,
                        );
                    }
                }
            }
            let _ = GdipDeleteBrush(db as *mut GpBrush);
        }
    }

    // Pairing metadata rows
    gp_text(g, "Wi-Fi address", fonts.small, RectL::new(48.0, 382.0, 180.0, 16.0), fonts.fmt_left, C_TEXT_3, s);
    gp_text(g, &format!("{ip}:{}", ctx.tcp_port), fonts.mono, RectL::new(48.0, 398.0, 266.0, 20.0), fonts.fmt_left, C_TEXT, s);

    gp_text(g, "Pairing code", fonts.small, RectL::new(48.0, 428.0, 160.0, 16.0), fonts.fmt_left, C_TEXT_3, s);
    let shown_code = if hide || locked { "••••••" } else { code.as_str() };
    gp_text(g, shown_code, fonts.mono_lg, RectL::new(48.0, 444.0, 160.0, 24.0), fonts.fmt_left, C_ACCENT, s);
    gp_pill_btn(
        g,
        RectL::new(258.0, 428.0, 58.0, 26.0),
        if hide { "Show" } else { "Hide" },
        fonts.small,
        fonts.fmt_center,
        if hover == HitId::HideCode { C_ELEV_HOVER } else { C_ELEV },
        C_RIM,
        C_TEXT,
        s,
    );

    gp_text(g, "Fingerprint", fonts.small, RectL::new(48.0, 480.0, 180.0, 16.0), fonts.fmt_left, C_TEXT_3, s);
    gp_text(g, &ctx.short_fp(), fonts.mono, RectL::new(48.0, 496.0, 266.0, 20.0), fonts.fmt_left, C_TEXT_2, s);

    // === RIGHT TOP: Live Status Capsule with Smooth 12-bar EQ Visualizer ===
    let top_bar = RectL::new(358.0, 22.0, 502.0, 56.0);
    gp_glass_card(g, top_bar, 16.0, C_GLASS, C_RIM, 1.0, s);
    gp_specular_rim(g, top_bar, 16.0, s);

    let s_dot = if streaming { C_GREEN } else { C_AMBER };
    gp_fill_ellipse(g, 380.0, 45.0, 10.0, 10.0, s_dot, s);
    let s_label = if streaming {
        format!("Streaming · {} {}", devices.len(), if devices.len() == 1 { "device" } else { "devices" })
    } else {
        "Paused".to_string()
    };
    gp_text(g, &s_label, fonts.title, RectL::new(398.0, 36.0, 190.0, 28.0), fonts.fmt_left, C_TEXT, s);

    // 12-bar animated rounded equalizer
    let eq_x0 = 594.0;
    let eq_base = 63.0;
    for (i, &val) in bars.iter().enumerate() {
        let bh = (val * 26.0).max(3.0);
        let col = if streaming && val > 0.22 { C_ACCENT } else { C_ELEV_HOVER };
        gp_glass_card(g, RectL::new(eq_x0 + i as f32 * 7.5, eq_base - bh, 4.0, bh), 2.0, col, col, 0.5, s);
    }

    gp_text(
        g,
        &fw_label,
        fonts.mono,
        RectL::new(692.0, 36.0, 98.0, 28.0),
        fonts.fmt_right,
        if fw_ok { C_GREEN } else { C_AMBER },
        s,
    );
    gp_text(
        g,
        &format!("{ram_mb} MB"),
        fonts.mono,
        RectL::new(796.0, 36.0, 48.0, 28.0),
        fonts.fmt_right,
        C_TEXT_3,
        s,
    );

    // === RIGHT CARD 1: Spatial 3D, EQ, Bitrate Quality, Audio Boost X200 ===
    let dsp_card = RectL::new(358.0, 94.0, 502.0, 178.0);
    gp_glass_card(g, dsp_card, 18.0, C_GLASS, C_RIM, 1.0, s);
    gp_specular_rim(g, dsp_card, 18.0, s);

    // Clean non-overlapping header: left title, right subtitle
    gp_text(g, "Spatial 3D & EQ", fonts.title, RectL::new(382.0, 108.0, 200.0, 22.0), fonts.fmt_left, C_TEXT, s);
    let sp_sub = match mode {
        SpatialMode::Off => "Direct stereo",
        SpatialMode::Wide => "Expanded soundstage",
        SpatialMode::Room3d => "Warm room reflections",
    };
    gp_text(g, sp_sub, fonts.small, RectL::new(620.0, 108.0, 204.0, 22.0), fonts.fmt_right, C_TEXT_3, s);

    let segs = [
        (HitId::SpatialOff, SpatialMode::Off, RectL::new(382.0, 140.0, 142.0, 32.0)),
        (HitId::SpatialWide, SpatialMode::Wide, RectL::new(532.0, 140.0, 142.0, 32.0)),
        (HitId::SpatialRoom3d, SpatialMode::Room3d, RectL::new(682.0, 140.0, 142.0, 32.0)),
    ];
    for (hid, sm, rr) in segs {
        let active = mode == sm;
        gp_pill_btn(
            g,
            rr,
            sm.label(),
            fonts.body,
            fonts.fmt_center,
            if active { C_ACCENT_SOFT } else if hover == hid { C_ELEV_HOVER } else { C_ELEV },
            if active { C_ACCENT } else { C_RIM },
            if active { C_ACCENT_TEXT } else { C_TEXT_2 },
            s,
        );
    }

    let eqs = [
        (HitId::EqFlat, EqPreset::Flat, RectL::new(382.0, 182.0, 62.0, 26.0)),
        (HitId::EqBass, EqPreset::Bass, RectL::new(450.0, 182.0, 64.0, 26.0)),
        (HitId::EqVocal, EqPreset::Vocal, RectL::new(520.0, 182.0, 62.0, 26.0)),
        (HitId::EqHifi, EqPreset::Hifi, RectL::new(588.0, 182.0, 62.0, 26.0)),
    ];
    for (hid, ep, rr) in eqs {
        let active = eq == ep;
        gp_pill_btn(
            g,
            rr,
            ep.label(),
            fonts.small,
            fonts.fmt_center,
            if active { C_ACCENT_SOFT } else if hover == hid { C_ELEV_HOVER } else { C_ELEV },
            if active { C_ACCENT } else { C_RIM },
            if active { C_ACCENT_TEXT } else { C_TEXT_2 },
            s,
        );
    }

    let brs = [
        (HitId::Br96, 96_000u32, "96k", RectL::new(668.0, 182.0, 48.0, 26.0)),
        (HitId::Br160, 160_000u32, "160k", RectL::new(720.0, 182.0, 52.0, 26.0)),
        (HitId::Br256, 256_000u32, "256k", RectL::new(776.0, 182.0, 48.0, 26.0)),
    ];
    for (hid, bps, lbl, rr) in brs {
        let active = bitrate == bps;
        gp_pill_btn(
            g,
            rr,
            lbl,
            fonts.small,
            fonts.fmt_center,
            if active { C_ACCENT } else if hover == hid { C_ELEV_HOVER } else { C_ELEV },
            if active { C_ACCENT } else { C_RIM },
            if active { C_WHITE } else { C_TEXT_2 },
            s,
        );
    }

    // Audio Boost X200 row
    gp_text(g, "Audio boost", fonts.title, RectL::new(382.0, 218.0, 110.0, 22.0), fonts.fmt_left, C_TEXT, s);
    gp_text(
        g,
        &format!("{boost}%"),
        fonts.mono_lg,
        RectL::new(488.0, 218.0, 70.0, 22.0),
        fonts.fmt_left,
        if boost > 100 { C_ACCENT } else { C_TEXT_2 },
        s,
    );
    let db = 20.0 * boost_pct_to_gain(boost).log10();
    let boost_sub = if boost > 100 {
        format!("+{db:.1} dB · Peak limiter")
    } else {
        "Bypass · 0% DSP CPU".to_string()
    };
    gp_text(g, &boost_sub, fonts.small, RectL::new(620.0, 218.0, 204.0, 22.0), fonts.fmt_right, C_TEXT_3, s);

    // Smooth anti-aliased boost slider
    gp_glass_card(g, RectL::new(SLIDER_X, SLIDER_Y, SLIDER_W, 6.0), 3.0, C_ELEV, C_RIM, 0.5, s);
    let frac = (boost - 100) as f32 / 100.0;
    let fill_w = SLIDER_W * frac;
    if fill_w > 4.0 {
        gp_glass_card(g, RectL::new(SLIDER_X, SLIDER_Y, fill_w, 6.0), 3.0, C_ACCENT, C_ACCENT, 0.5, s);
    }
    let kx = SLIDER_X + fill_w;
    gp_fill_ellipse(g, kx - 9.0, SLIDER_Y - 6.0, 18.0, 18.0, C_WHITE, s);

    // === RIGHT CARD 2: Output Devices with Solo / All Routing ===
    let dev_card = RectL::new(358.0, 286.0, 502.0, 192.0);
    gp_glass_card(g, dev_card, 18.0, C_GLASS, C_RIM, 1.0, s);
    gp_specular_rim(g, dev_card, 18.0, s);

    let solo_id = ctx.sessions.solo_device();
    gp_text(g, "Output devices", fonts.title, RectL::new(382.0, 297.0, 180.0, 24.0), fonts.fmt_left, C_TEXT, s);

    let all_active = solo_id.is_none();
    gp_pill_btn(
        g,
        RectL::new(714.0, 297.0, 56.0, 24.0),
        "All",
        fonts.small,
        fonts.fmt_center,
        if all_active { C_ACCENT_SOFT } else if hover == HitId::AllOutput { C_ELEV_HOVER } else { C_ELEV },
        if all_active { C_ACCENT } else { C_RIM },
        if all_active { C_ACCENT_TEXT } else { C_TEXT_2 },
        s,
    );
    gp_text(
        g,
        &format!("{}/{}", devices.len(), ctx.sessions.max_clients()),
        fonts.mono,
        RectL::new(778.0, 297.0, 50.0, 24.0),
        fonts.fmt_right,
        C_TEXT_3,
        s,
    );

    if let Ok(mut ids) = ctx.rendered_device_ids.lock() {
        ids.clear();
        for d in devices.iter().take(4) {
            ids.push(d.device_id.clone());
        }
    }

    if devices.is_empty() {
        gp_text(g, "No devices connected", fonts.body, RectL::new(382.0, 368.0, 300.0, 22.0), fonts.fmt_left, C_TEXT_2, s);
        gp_text(g, "Scan the QR plate to link your tablet or phone", fonts.small, RectL::new(382.0, 392.0, 360.0, 18.0), fonts.fmt_left, C_TEXT_3, s);
    } else {
        for (i, d) in devices.iter().take(4).enumerate() {
            let ry = 334.0 + (i as f32) * 38.0;
            let is_solo = solo_id.as_deref() == Some(d.device_id.as_str());
            gp_glass_card(
                g,
                RectL::new(378.0, ry, 462.0, 34.0),
                11.0,
                C_GLASS_ALT,
                if is_solo { C_ACCENT } else { C_RIM },
                1.0,
                s,
            );
            let name = friendly_device_name(&d.device_name);
            gp_text(g, &name, fonts.body, RectL::new(392.0, ry, 180.0, 34.0), fonts.fmt_left, C_TEXT, s);
            gp_text(
                g,
                &format!("{}ms · L:{}", d.buffer_ms, d.rx_lost),
                fonts.mono,
                RectL::new(560.0, ry, 128.0, 34.0),
                fonts.fmt_right,
                C_TEXT_2,
                s,
            );
            gp_pill_btn(
                g,
                RectL::new(698.0, ry + 5.0, 50.0, 24.0),
                "Solo",
                fonts.small,
                fonts.fmt_center,
                if is_solo { C_ACCENT } else if hover == HitId::SoloDevice(i) { C_ELEV_HOVER } else { C_ELEV },
                if is_solo { C_ACCENT } else { C_RIM },
                if is_solo { C_WHITE } else { C_TEXT },
                s,
            );
            let kh = hover == HitId::KickDevice(i);
            gp_pill_btn(
                g,
                RectL::new(754.0, ry + 5.0, 74.0, 24.0),
                "Remove",
                fonts.small,
                fonts.fmt_center,
                if kh { C_RED_SOFT } else { C_ELEV },
                if kh { C_RED_SOFT } else { C_RIM },
                if kh { C_DARK_INK } else { C_TEXT_2 },
                s,
            );
        }
    }

    // === FLOATING BOTTOM LIQUID GLASS DOCK ===
    let dock = RectL::new(358.0, 490.0, 502.0, 52.0);
    gp_glass_card(g, dock, 20.0, C_GLASS, C_RIM, 1.0, s);
    gp_specular_rim(g, dock, 20.0, s);

    gp_pill_btn(
        g,
        RectL::new(370.0, 498.0, 92.0, 36.0),
        if streaming { "Pause" } else { "Stream" },
        fonts.body,
        fonts.fmt_center,
        if hover == HitId::BtnPause { C_ACCENT_HOVER } else { C_ACCENT },
        C_ACCENT,
        C_WHITE,
        s,
    );
    gp_pill_btn(
        g,
        RectL::new(470.0, 498.0, 82.0, 36.0),
        "Re-sync",
        fonts.body,
        fonts.fmt_center,
        if hover == HitId::BtnResync { C_ELEV_HOVER } else { C_ELEV },
        C_RIM,
        C_TEXT,
        s,
    );
    gp_pill_btn(
        g,
        RectL::new(560.0, 498.0, 86.0, 36.0),
        "New code",
        fonts.body,
        fonts.fmt_center,
        if hover == HitId::BtnNewCode { C_ELEV_HOVER } else { C_ELEV },
        C_RIM,
        C_TEXT,
        s,
    );
    gp_pill_btn(
        g,
        RectL::new(654.0, 498.0, 66.0, 36.0),
        if locked { "Unlock" } else { "Lock" },
        fonts.body,
        fonts.fmt_center,
        if locked { C_AMBER } else if hover == HitId::BtnLock { C_ELEV_HOVER } else { C_ELEV },
        if locked { C_AMBER } else { C_RIM },
        if locked { C_DARK_INK } else { C_TEXT },
        s,
    );
    gp_pill_btn(
        g,
        RectL::new(728.0, 498.0, 74.0, 36.0),
        "Firewall",
        fonts.body,
        fonts.fmt_center,
        if !fw_ok { C_AMBER } else if hover == HitId::BtnFirewall { C_ELEV_HOVER } else { C_ELEV },
        if !fw_ok { C_AMBER } else { C_RIM },
        if !fw_ok { C_DARK_INK } else { C_TEXT },
        s,
    );
    gp_pill_btn(
        g,
        RectL::new(810.0, 498.0, 36.0, 36.0),
        "×",
        fonts.title,
        fonts.fmt_center,
        if hover == HitId::BtnQuit { C_RED_SOFT } else { C_ELEV },
        if hover == HitId::BtnQuit { C_RED_SOFT } else { C_RIM },
        if hover == HitId::BtnQuit { C_DARK_INK } else { C_TEXT_2 },
        s,
    );

    if let Ok(Some(msg)) = ctx.notice.lock().map(|v| v.clone()) {
        gp_text(g, &msg, fonts.small, RectL::new(364.0, 548.0, 490.0, 18.0), fonts.fmt_left, C_TEXT_3, s);
    }

    drop(fonts);
    let _ = GdipDeleteGraphics(g);

    let _ = BitBlt(screen_dc, 0, 0, w, h, Some(mem_dc), 0, 0, SRCCOPY);
    SelectObject(mem_dc, old_bmp);
    let _ = DeleteObject(mem_bmp.into());
    let _ = DeleteDC(mem_dc);
    let _ = EndPaint(hwnd, &ps);
}

fn mouse_logical_xy(hwnd: HWND, lparam: LPARAM) -> (f32, f32) {
    let px = (lparam.0 & 0xFFFF) as i16 as f32;
    let py = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
    let s = window_scale(hwnd);
    (px / s, py / s)
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_CREATE => {
            let cs = lparam.0 as *const CREATESTRUCTW;
            if !cs.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, (*cs).lpCreateParams as isize);
            }
            SetTimer(Some(hwnd), TIMER_REFRESH, 80, None);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let suggested = lparam.0 as *const RECT;
            if !suggested.is_null() {
                let r = &*suggested;
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_MOUSEMOVE => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const TrayContext;
            if !ptr.is_null() {
                let ctx = &*ptr;
                let (lx, ly) = mouse_logical_xy(hwnd, lparam);
                if ctx.dragging_boost.load(Ordering::Relaxed) {
                    ctx.set_boost_from_logical_x(lx);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                } else {
                    let count = ctx.sessions.count();
                    let found = hit_rects(count)
                        .into_iter()
                        .find(|(_, r)| r.contains(lx, ly))
                        .map(|(id, _)| id)
                        .unwrap_or(HitId::None);
                    if let Ok(mut h) = ctx.hover_id.lock() {
                        if *h != found {
                            *h = found;
                            let _ = InvalidateRect(Some(hwnd), None, false);
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const TrayContext;
            if !ptr.is_null() {
                let ctx = &*ptr;
                let (lx, ly) = mouse_logical_xy(hwnd, lparam);
                let count = ctx.sessions.count();
                let hit = hit_rects(count)
                    .into_iter()
                    .find(|(_, r)| r.contains(lx, ly))
                    .map(|(id, _)| id)
                    .unwrap_or(HitId::None);
                match hit {
                    HitId::HideCode => {
                        let prev = ctx.hide_code.load(Ordering::Relaxed);
                        ctx.hide_code.store(!prev, Ordering::Relaxed);
                    }
                    HitId::SpatialOff => ctx.dsp.set_spatial_mode(SpatialMode::Off),
                    HitId::SpatialWide => ctx.dsp.set_spatial_mode(SpatialMode::Wide),
                    HitId::SpatialRoom3d => ctx.dsp.set_spatial_mode(SpatialMode::Room3d),
                    HitId::EqFlat => ctx.dsp.set_eq_preset(EqPreset::Flat),
                    HitId::EqBass => ctx.dsp.set_eq_preset(EqPreset::Bass),
                    HitId::EqVocal => ctx.dsp.set_eq_preset(EqPreset::Vocal),
                    HitId::EqHifi => ctx.dsp.set_eq_preset(EqPreset::Hifi),
                    HitId::Br96 => ctx.dsp.set_target_bitrate(96_000),
                    HitId::Br160 => ctx.dsp.set_target_bitrate(160_000),
                    HitId::Br256 => ctx.dsp.set_target_bitrate(256_000),
                    HitId::BoostSlider => {
                        ctx.dragging_boost.store(true, Ordering::Relaxed);
                        SetCapture(hwnd);
                        ctx.set_boost_from_logical_x(lx);
                    }
                    HitId::BtnPause => {
                        let prev = ctx.streaming_enabled.load(Ordering::Relaxed);
                        ctx.streaming_enabled.store(!prev, Ordering::Relaxed);
                    }
                    HitId::BtnResync => {
                        let bye = ctx.sessions.resync_all();
                        let n_dev = bye.len();
                        for (addr, wire) in bye {
                            let _ = ctx.udp_socket.try_send_to(&wire, addr);
                        }
                        if let Ok(mut n) = ctx.notice.lock() {
                            *n = Some(format!("Re-syncing {n_dev} devices"));
                        }
                    }
                    HitId::BtnNewCode => {
                        if let Ok(mut g) = ctx.pairing_code.lock() {
                            *g = generate_pairing_code();
                        }
                        if let Ok(mut n) = ctx.notice.lock() {
                            *n = Some("New pairing code generated".to_string());
                        }
                    }
                    HitId::BtnLock => {
                        let prev = ctx.pairing_locked.load(Ordering::Relaxed);
                        ctx.pairing_locked.store(!prev, Ordering::Relaxed);
                        if let Ok(mut n) = ctx.notice.lock() {
                            *n = Some(if !prev {
                                "Pairing locked — new devices blocked".to_string()
                            } else {
                                "Pairing unlocked".to_string()
                            });
                        }
                    }
                    HitId::BtnFirewall => {
                        let tcp = ctx.tcp_port;
                        let udp = ctx.udp_port;
                        let _ = std::thread::Builder::new()
                            .name("duosound-fw-fix".to_string())
                            .spawn(move || {
                                let _ = request_firewall_fix(tcp, udp, DEFAULT_BEACON_PORT);
                            });
                        if let Ok(mut n) = ctx.notice.lock() {
                            *n = Some("Firewall update requested (approve UAC)".to_string());
                        }
                    }
                    HitId::AllOutput => {
                        ctx.sessions.set_solo_device(None);
                        if let Ok(mut n) = ctx.notice.lock() {
                            *n = Some("Output routed to all devices".to_string());
                        }
                    }
                    HitId::SoloDevice(i) => ctx.toggle_solo_index(i),
                    HitId::KickDevice(i) => ctx.kick_device_index(i),
                    HitId::BtnQuit => {
                        ctx.stop.store(true, Ordering::Relaxed);
                        let _ = DestroyWindow(hwnd);
                        return LRESULT(0);
                    }
                    HitId::None => {}
                }
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const TrayContext;
            if !ptr.is_null() {
                let was_dragging = (*ptr).dragging_boost.swap(false, Ordering::Relaxed);
                if was_dragging {
                    let _ = ReleaseCapture();
                }
            }
            LRESULT(0)
        }
        WM_TIMER => {
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_PAINT => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const TrayContext;
            if !ptr.is_null() {
                render_frame(&*ptr, hwnd);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = ShowWindow(hwnd, SW_HIDE);
            LRESULT(0)
        }
        WM_DESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn apply_dwm_dark_glass(hwnd: HWND) {
    unsafe {
        let dark: u32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );
        let corner: u32 = DWMWCP_ROUND.0 as u32;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_CAPTION_COLOR,
            &DWM_CAPTION_BG as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_TEXT_COLOR,
            &DWM_CAPTION_TEXT as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );
    }
}

fn make_tray_icon() -> Icon {
    let size = 32usize;
    let mut rgba = vec![0u8; size * size * 4];
    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 - 15.5;
            let dy = y as f32 - 15.5;
            let r = (dx * dx + dy * dy).sqrt();
            let idx = (y * size + x) * 4;
            let alpha = ((15.0 - r).clamp(0.0, 1.0) * 255.0) as u8;
            if alpha > 0 {
                let wave = ((r - 5.5).abs() < 1.5) || ((r - 10.0).abs() < 1.4 && dx > -1.0);
                if wave || r < 2.8 {
                    rgba[idx] = 0xFA;
                    rgba[idx + 1] = 0x24;
                    rgba[idx + 2] = 0x3C;
                } else {
                    rgba[idx] = 0x10;
                    rgba[idx + 1] = 0x10;
                    rgba[idx + 2] = 0x14;
                }
                rgba[idx + 3] = alpha;
            }
        }
    }
    Icon::from_rgba(rgba, size as u32, size as u32).expect("valid RGBA icon")
}

pub fn run_tray_loop(ctx: Arc<TrayContext>) -> anyhow::Result<()> {
    // CRITICAL: Opt into Per-Monitor V2 DPI Awareness so Windows NEVER stretches the UI blurry
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let mut gdip_token: usize = 0;
    let startup_input = GdiplusStartupInput {
        GdiplusVersion: 1,
        ..Default::default()
    };
    let st = unsafe { GdiplusStartup(&mut gdip_token, &startup_input, ptr::null_mut()) };
    if st.0 != 0 {
        anyhow::bail!("GdiplusStartup failed with status {}", st.0);
    }

    ctx.refresh_network_cache();

    let bg_ctx = Arc::clone(&ctx);
    std::thread::Builder::new()
        .name("duosound-tray-poll".to_string())
        .spawn(move || {
            while !bg_ctx.stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_secs(10));
                if bg_ctx.stop.load(Ordering::Relaxed) {
                    break;
                }
                bg_ctx.refresh_network_cache();
            }
        })?;

    let hinstance = unsafe { GetModuleHandleW(None)? };
    let class_name = w!("DuoSoundBitChordDpiV2Wnd");

    let wc = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(wnd_proc),
        hInstance: hinstance.into(),
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
        lpszClassName: class_name,
        ..Default::default()
    };
    unsafe { RegisterClassW(&wc) };

    let style = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_VISIBLE;
    let dpi = 96u32; // Adjusted accurately right after creation via GetDpiForWindow
    let mut outer = RECT {
        left: 0,
        top: 0,
        right: LOGICAL_W as i32,
        bottom: LOGICAL_H as i32,
    };
    unsafe {
        let _ = AdjustWindowRectExForDpi(&mut outer, style, false, Default::default(), dpi);
    }

    let ctx_raw = Arc::into_raw(Arc::clone(&ctx));
    let hwnd = match unsafe {
        CreateWindowExW(
            Default::default(),
            class_name,
            w!("DuoSound v3.2"),
            style,
            80,
            60,
            outer.right - outer.left,
            outer.bottom - outer.top,
            None,
            None,
            Some(hinstance.into()),
            Some(ctx_raw as *const _),
        )
    } {
        Ok(h) => h,
        Err(e) => {
            unsafe {
                drop(Arc::from_raw(ctx_raw));
                GdiplusShutdown(gdip_token);
            }
            return Err(e.into());
        }
    };

    // Scale initial outer frame to the actual monitor DPI (125% / 150% / 200% crisp 1:1!)
    let actual_dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    if actual_dpi != 96 {
        let scale = actual_dpi as f32 / 96.0;
        let mut r = RECT {
            left: 0,
            top: 0,
            right: (LOGICAL_W * scale).round() as i32,
            bottom: (LOGICAL_H * scale).round() as i32,
        };
        unsafe {
            let _ = AdjustWindowRectExForDpi(&mut r, style, false, Default::default(), actual_dpi);
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                r.right - r.left,
                r.bottom - r.top,
                SWP_NOZORDER | SWP_NOACTIVATE | windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE,
            );
        }
    }

    apply_dwm_dark_glass(hwnd);
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
    }

    let menu = Menu::new();
    let item_show = MenuItem::new("Open DuoSound", true, None);
    let item_toggle = MenuItem::new("Pause / Stream", true, None);
    let item_resync = MenuItem::new("Re-sync Devices", true, None);
    let item_lock = MenuItem::new("Lock / Unlock Pairing", true, None);
    let item_fw = MenuItem::new("Fix Windows Firewall", true, None);
    let item_regen = MenuItem::new("New Pairing Code", true, None);
    let item_quit = MenuItem::new("Quit", true, None);
    let _ = menu.append(&item_show);
    let _ = menu.append(&item_toggle);
    let _ = menu.append(&item_resync);
    let _ = menu.append(&item_lock);
    let _ = menu.append(&item_fw);
    let _ = menu.append(&item_regen);
    let _ = menu.append(&PredefinedMenuItem::separator());
    let _ = menu.append(&item_quit);

    let _tray = match TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("DuoSound v3.2 — BitChord Liquid Glass Audio")
        .with_icon(make_tray_icon())
        .build()
    {
        Ok(t) => t,
        Err(e) => {
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(hwnd);
                drop(Arc::from_raw(ctx_raw));
                GdiplusShutdown(gdip_token);
            }
            return Err(e.into());
        }
    };

    let menu_rx = MenuEvent::receiver();
    let mut msg = MSG::default();
    unsafe {
        while !ctx.stop.load(Ordering::Relaxed) && GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            while let Ok(ev) = menu_rx.try_recv() {
                if ev.id == item_show.id() {
                    let _ = ShowWindow(hwnd, SW_SHOW);
                } else if ev.id == item_toggle.id() {
                    let prev = ctx.streaming_enabled.load(Ordering::Relaxed);
                    ctx.streaming_enabled.store(!prev, Ordering::Relaxed);
                } else if ev.id == item_resync.id() {
                    let bye = ctx.sessions.resync_all();
                    for (addr, wire) in bye {
                        let _ = ctx.udp_socket.try_send_to(&wire, addr);
                    }
                } else if ev.id == item_lock.id() {
                    let prev = ctx.pairing_locked.load(Ordering::Relaxed);
                    ctx.pairing_locked.store(!prev, Ordering::Relaxed);
                } else if ev.id == item_fw.id() {
                    let tcp = ctx.tcp_port;
                    let udp = ctx.udp_port;
                    let _ = std::thread::Builder::new()
                        .name("duosound-fw-fix".to_string())
                        .spawn(move || {
                            let _ = request_firewall_fix(tcp, udp, DEFAULT_BEACON_PORT);
                        });
                } else if ev.id == item_regen.id() {
                    if let Ok(mut g) = ctx.pairing_code.lock() {
                        *g = generate_pairing_code();
                    }
                } else if ev.id == item_quit.id() {
                    ctx.stop.store(true, Ordering::Relaxed);
                    let _ = DestroyWindow(hwnd);
                }
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    ctx.stop.store(true, Ordering::Relaxed);
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        let _ = DestroyWindow(hwnd);
        drop(Arc::from_raw(ctx_raw));
        GdiplusShutdown(gdip_token);
    }
    Ok(())
}
