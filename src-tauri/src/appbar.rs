//! Géométrie de la barre.
//!
//! - Une bande de l'écran est réservée via l'API "AppBar" : les fenêtres maximisées s'arrêtent au bord.
//! - La fenêtre couvre tout l'écran (moins 1 px, pour ne pas être prise pour une app plein écran),
//!   mais une *région* Win32 limite la zone visible et cliquable à la barre + aux éléments ouverts
//!   (îlot, panneaux, volet). Le reste est invisible et laisse passer les clics.
//! - Quand un jeu occupe l'écran principal, la barre (et sa bande réservée) passe sur un autre écran ;
//!   sans autre écran, elle se cache.

use std::collections::HashSet;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, AtomicU8, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, Monitor};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DwmSetWindowAttribute, DWMNCRP_DISABLED, DWMWA_BORDER_COLOR, DWMWA_CLOAKED,
    DWMWA_EXTENDED_FRAME_BOUNDS, DWMWA_NCRENDERING_POLICY, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
    DWMWINDOWATTRIBUTE,
};
use windows::Win32::Graphics::Gdi::{
    CombineRgn, CreateRectRgn, CreateRoundRectRgn, DeleteObject, GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow,
    SetWindowRgn, HGDIOBJ, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, RGN_OR,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
use windows::Win32::UI::Shell::{
    DefSubclassProc, SHAppBarMessage, SetWindowSubclass, ABE_BOTTOM, ABE_TOP, ABM_GETSTATE, ABM_NEW, ABM_QUERYPOS,
    ABM_REMOVE, ABM_SETPOS, ABM_SETSTATE, ABN_POSCHANGED, ABS_ALWAYSONTOP, ABS_AUTOHIDE, APPBARDATA,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetForegroundWindow, GetWindowLongPtrW, GetWindowRect, IsIconic, IsWindow, IsWindowVisible,
    IsZoomed, PostMessageW, RegisterWindowMessageW, SetWindowLongPtrW, SetWindowPos, ShowWindowAsync, GWL_EXSTYLE,
    GWL_STYLE, HWND_TOPMOST, SWP_ASYNCWINDOWPOS, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SW_HIDE, SW_MAXIMIZE, SW_RESTORE, SW_SHOWNOACTIVATE, WM_APP, WM_NCACTIVATE, WM_NCPAINT, WS_CAPTION,
    WS_CHILD, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
};

use crate::{publish, sys::class_name, tray};

const CALLBACK_MSG: u32 = WM_APP + 0x51;

static APP: OnceLock<AppHandle> = OnceLock::new();
static BAR: AtomicIsize = AtomicIsize::new(0);
static REGISTERED: AtomicBool = AtomicBool::new(false);
static REPOSITIONING: AtomicBool = AtomicBool::new(false);
/// Place de la barre : sur l'écran principal, sur un autre écran pendant un jeu, ou cachée.
const HOME: u8 = 0;
const AWAY: u8 = 1;
const HIDDEN: u8 = 2;
static PLACE: AtomicU8 = AtomicU8::new(HOME);
/// Jeu affiché sur l'écran principal : la barre reste sur l'autre écran tant qu'il y est, même quand
/// on travaille sur cet autre écran.
static GAME_WIN: AtomicIsize = AtomicIsize::new(0);
/// Une app plein écran est au premier plan, sur n'importe quel écran.
static GAME: AtomicBool = AtomicBool::new(false);
static BOTTOM: AtomicBool = AtomicBool::new(false);
static HEIGHT: AtomicU32 = AtomicU32::new(42);
static SCALE: AtomicU64 = AtomicU64::new(0);
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
static EXPLORER: AtomicIsize = AtomicIsize::new(0);
const ZERO: RECT = RECT { left: 0, top: 0, right: 0, bottom: 0 };
/// Bande réservée et rectangle de la fenêtre, en pixels physiques écran.
static BAND: Mutex<RECT> = Mutex::new(ZERO);
static WIN: Mutex<RECT> = Mutex::new(ZERO);
static EXTRA: Mutex<Vec<Shape>> = Mutex::new(Vec::new());
/// Fenêtres maximisées déjà remises dans la zone de travail (une seule tentative par fenêtre).
static REFLOWED: Mutex<Option<HashSet<isize>>> = Mutex::new(None);

/// Rectangle arrondi en px CSS, relatif à la fenêtre (envoyé par l'interface).
#[derive(Deserialize, Clone, Copy, PartialEq)]
pub struct Shape {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    r: f64,
}

/// Position de la barre dans la fenêtre, en px CSS.
#[derive(Serialize, PartialEq)]
struct Geometry {
    bar_top: f64,
    bar_height: f64,
    bottom: bool,
}

pub fn hwnd() -> HWND {
    HWND(BAR.load(Relaxed) as *mut c_void)
}

fn scale() -> f64 {
    f64::from_bits(SCALE.load(Relaxed)).max(1.0)
}

fn data(h: HWND) -> APPBARDATA {
    APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, hWnd: h, ..Default::default() }
}

pub fn init(app: &AppHandle, bottom: bool, height: u32) -> tauri::Result<()> {
    let _ = APP.set(app.clone());
    let win = app.get_webview_window("bar").ok_or(tauri::Error::WindowNotFound)?;
    let h = HWND(win.hwnd()?.0);
    BAR.store(h.0 as isize, Relaxed);
    EXPLORER.store(tray::explorer_tray().0 as isize, Relaxed);
    unsafe {
        strip_frame(h);
        TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Relaxed);
        let _ = SetWindowSubclass(h, Some(subclass), 0x6d62, 0);
    }
    configure(bottom, height);
    Ok(())
}

pub fn configure(bottom: bool, height: u32) {
    BOTTOM.store(bottom, Relaxed);
    HEIGHT.store(height, Relaxed);
    reposition();
}

/// Place la fenêtre et réserve la bande sur l'écran voulu. Toujours sur le thread de la fenêtre.
fn reposition() {
    // Explorer peut nous notifier (ABN_POSCHANGED) pendant nos propres appels : on ne s'y relance pas.
    if REPOSITIONING.swap(true, Relaxed) {
        return;
    }
    reposition_now();
    REPOSITIONING.store(false, Relaxed);
}

fn reposition_now() {
    let Some(app) = APP.get() else { return };
    let away = if PLACE.load(Relaxed) == AWAY { other_monitor() } else { None };
    let Some(mon) = away.or_else(|| app.primary_monitor().ok().flatten()) else { return };
    let scale = mon.scale_factor();
    SCALE.store(scale.to_bits(), Relaxed);
    let (p, s) = (mon.position(), mon.size());
    let full = RECT { left: p.x, top: p.y, right: p.x + s.width as i32, bottom: p.y + s.height as i32 };
    let thick = (HEIGHT.load(Relaxed) as f64 * scale).round() as i32;
    let bottom = BOTTOM.load(Relaxed);
    let clamp = |rc: &mut RECT| {
        if bottom {
            rc.top = rc.bottom - thick
        } else {
            rc.bottom = rc.top + thick
        }
    };
    // 1 px de moins que l'écran, du côté opposé à la barre.
    let win = if bottom { RECT { top: full.top + 1, ..full } } else { RECT { bottom: full.bottom - 1, ..full } };
    // La fenêtre d'abord, sur son nouvel écran, avant de réserver la bande.
    *WIN.lock().unwrap() = win;
    place();
    // Une bande placée sur un autre écran y déplace la réservation ; Windows recale lui-même les fenêtres
    // maximisées des deux écrans.
    let mut d = data(hwnd());
    d.uCallbackMessage = CALLBACK_MSG;
    d.uEdge = if bottom { ABE_BOTTOM } else { ABE_TOP };
    d.rc = full;
    clamp(&mut d.rc);
    unsafe {
        if !REGISTERED.swap(true, Relaxed) {
            SHAppBarMessage(ABM_NEW, &mut d);
        }
        SHAppBarMessage(ABM_QUERYPOS, &mut d);
        clamp(&mut d.rc);
        SHAppBarMessage(ABM_SETPOS, &mut d);
    }
    *BAND.lock().unwrap() = d.rc;
    apply_region();
    publish(
        app,
        "geometry",
        &Geometry {
            bar_top: (d.rc.top - win.top) as f64 / scale,
            bar_height: (d.rc.bottom - d.rc.top) as f64 / scale,
            bottom,
        },
    );
}

/// Premier écran autre que le principal : refuge de la barre pendant un jeu.
fn other_monitor() -> Option<Monitor> {
    let app = APP.get()?;
    let primary = app.primary_monitor().ok()??;
    app.available_monitors().ok()?.into_iter().find(|m| m.position() != primary.position())
}

/// Rectangle en px CSS de la fenêtre -> pixels physiques écran.
pub fn to_screen(x: f64, y: f64, w: f64, h: f64) -> RECT {
    let (s, win) = (scale(), *WIN.lock().unwrap());
    let px = |v: f64| (v * s).round() as i32;
    RECT { left: win.left + px(x), top: win.top + px(y), right: win.left + px(x + w), bottom: win.top + px(y + h) }
}

pub fn place() {
    let r = *WIN.lock().unwrap();
    unsafe {
        let _ =
            SetWindowPos(hwnd(), Some(HWND_TOPMOST), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOACTIVATE);
    }
}

/// Zones visibles en plus de la barre (îlot déployé, panneaux, volet latéral).
pub fn set_shapes(shapes: Vec<Shape>) {
    let mut extra = EXTRA.lock().unwrap();
    if *extra == shapes {
        return;
    }
    *extra = shapes;
    drop(extra);
    apply_region();
}

fn apply_region() {
    let (band, win) = (*BAND.lock().unwrap(), *WIN.lock().unwrap());
    let shapes = EXTRA.lock().unwrap().clone();
    let s = scale();
    let px = |v: f64| (v * s).round() as i32;
    unsafe {
        let region =
            CreateRectRgn(band.left - win.left, band.top - win.top, band.right - win.left, band.bottom - win.top);
        for sh in shapes.iter().filter(|sh| sh.w > 0.0 && sh.h > 0.0) {
            let (x, y) = (px(sh.x), px(sh.y));
            let d = px(sh.r) * 2;
            let part = CreateRoundRectRgn(x, y, x + px(sh.w) + 1, y + px(sh.h) + 1, d, d);
            CombineRgn(Some(region), Some(region), Some(part), RGN_OR);
            let _ = DeleteObject(HGDIOBJ(part.0));
        }
        // Le système devient propriétaire de la région.
        SetWindowRgn(hwnd(), Some(region), true);
    }
}

pub fn show() {
    unsafe {
        let _ = ShowWindowAsync(hwnd(), SW_SHOWNOACTIVATE);
    }
    place();
}

pub fn remove() {
    if TASKBAR_HIDDEN.load(Relaxed) {
        set_taskbar_hidden(false);
    }
    if REGISTERED.swap(false, Relaxed) {
        let mut d = data(hwnd());
        unsafe {
            SHAppBarMessage(ABM_REMOVE, &mut d);
        }
    }
}

/// Retire tout cadre Windows. Sans ça, une fenêtre transparente sans bordure reçoit une barre de titre
/// blanche (titre + bouton fermer) quand elle prend le focus.
unsafe fn strip_frame(h: HWND) {
    let frame = WS_CAPTION | WS_THICKFRAME | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX;
    let style = (GetWindowLongPtrW(h, GWL_STYLE) as u32 & !frame.0) | WS_POPUP.0;
    SetWindowLongPtrW(h, GWL_STYLE, style as isize);
    let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
    SetWindowLongPtrW(h, GWL_EXSTYLE, ex | WS_EX_TOOLWINDOW.0 as isize);

    let set = |attr: DWMWINDOWATTRIBUTE, value: u32| {
        let _ = DwmSetWindowAttribute(h, attr, &value as *const u32 as *const c_void, 4);
    };
    set(DWMWA_NCRENDERING_POLICY, DWMNCRP_DISABLED.0 as u32);
    set(DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND.0 as u32);
    set(DWMWA_BORDER_COLOR, 0xFFFF_FFFE); // DWMWA_COLOR_NONE : pas de liseré Windows 11
    let flags = SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
    let _ = SetWindowPos(h, None, 0, 0, 0, 0, flags);
}

unsafe extern "system" fn subclass(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _id: usize, _data: usize) -> LRESULT {
    match msg {
        // lParam = -1 : changer l'état actif sans redessiner de cadre.
        WM_NCACTIVATE => return DefSubclassProc(h, msg, wp, LPARAM(-1)),
        WM_NCPAINT => return LRESULT(0),
        _ => {}
    }
    if msg == CALLBACK_MSG && wp.0 as u32 == ABN_POSCHANGED {
        reposition();
    } else if msg != 0 && msg == TASKBAR_CREATED.load(Relaxed) {
        // Vrai redémarrage d'Explorer (pas notre propre diffusion) : il a oublié notre AppBar.
        let current = tray::explorer_tray().0 as isize;
        if EXPLORER.swap(current, Relaxed) != current {
            REGISTERED.store(false, Relaxed);
            reposition();
            // Le nouvel Explorer ne sait pas non plus que sa barre doit rester cachée.
            if TASKBAR_HIDDEN.load(Relaxed) {
                set_taskbar_hidden(true);
            }
        }
    }
    DefSubclassProc(h, msg, wp, lp)
}

/// Vrai quand une app plein écran (jeu, vidéo) occupe l'écran principal : la barre est partie sur un
/// autre écran ou cachée. Les travaux lourds (compteurs GPU, ping Claude, météo) attendent.
pub fn fullscreen_active() -> bool {
    PLACE.load(Relaxed) != HOME
}

/// Vrai quand la barre est cachée : l'interface n'a rien à afficher.
pub fn bar_hidden() -> bool {
    PLACE.load(Relaxed) == HIDDEN
}

/// Vrai quand une app plein écran est au premier plan, même sur un autre écran que la barre : les travaux
/// de fond (hook clavier, indexation) s'effacent alors aussi, la barre restant affichée.
pub fn fullscreen_anywhere() -> bool {
    GAME.load(Relaxed)
}

/// Écarte la barre quand une app plein écran (jeu, vidéo) occupe l'écran principal : elle passe sur un
/// autre écran s'il y en a un de libre, sinon elle se cache. Elle revient quand le jeu se ferme, se réduit
/// ou qu'on travaille dans une autre fenêtre de l'écran principal.
pub fn check_fullscreen() {
    let bar = hwnd();
    if bar.is_invalid() {
        return;
    }
    enforce_taskbar();
    watch_explorer(bar);
    unsafe {
        let fg = GetForegroundWindow();
        if fg == bar {
            GAME.store(false, Relaxed);
        }
        // La barre elle-même ou le bureau : rien ne change (un clic sur le bureau de l'autre écran ne doit
        // pas ramener la barre par-dessus le jeu).
        if fg.is_invalid() || fg == bar || is_shell_window(fg) {
            return;
        }
        // Fenêtre maximisée avant que la bande ne soit réservée : elle couvre tout l'écran comme un
        // jeu, et cacherait la barre. On la remet dans la zone de travail au lieu de s'effacer.
        if reflow_maximized(fg, bar) {
            return;
        }
        let home = MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY);
        let fg_mon = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
        let fg_game = is_game(fg);
        // Sur un écran sans barre des tâches, une fenêtre maximisée le couvre aussi : ce n'est pas un jeu.
        GAME.store(fg_game && (fg_mon == home || !IsZoomed(fg).as_bool()), Relaxed);
        let game_home = if fg_mon == home {
            fg_game
        } else {
            // On travaille sur un autre écran : le dernier jeu vu peut rester affiché sur le principal.
            let last = HWND(GAME_WIN.load(Relaxed) as *mut c_void);
            !last.is_invalid()
                && IsWindow(Some(last)).as_bool()
                && MonitorFromWindow(last, MONITOR_DEFAULTTONEAREST) == home
                && shown(last)
                && is_game(last)
        };
        if !game_home {
            GAME_WIN.store(0, Relaxed);
        } else if fg_mon == home {
            GAME_WIN.store(fg.0 as isize, Relaxed);
        }
        // Le refuge doit être libre : pas une vidéo plein écran au premier plan sur l'autre écran.
        let refuge = || {
            other_monitor().is_some_and(|m| {
                let p = m.position();
                !(fg_game && monitor_rect(fg_mon).is_some_and(|r| r.left == p.x && r.top == p.y))
            })
        };
        set_place(if !game_home {
            HOME
        } else if refuge() {
            AWAY
        } else {
            HIDDEN
        });
    }
}

/// Déplace, cache ou réaffiche la barre ; sans effet si elle est déjà à cette place.
fn set_place(place: u8) {
    let old = PLACE.swap(place, Relaxed);
    if old == place {
        return;
    }
    if place == HIDDEN {
        unsafe {
            let _ = ShowWindowAsync(hwnd(), SW_HIDE);
        }
        set_webview_visible(false);
        return;
    }
    // Bande réservée et fenêtre suivent l'écran, sur le thread de la fenêtre ; on n'affiche qu'une fois
    // la barre à sa nouvelle place.
    let Some(app) = APP.get() else { return };
    let _ = app.run_on_main_thread(move || {
        reposition();
        unsafe {
            let _ = ShowWindowAsync(hwnd(), SW_SHOWNOACTIVATE);
        }
        if old == HIDDEN {
            set_webview_visible(true);
        }
    });
}

/// Rectangle physique d'un écran.
unsafe fn monitor_rect(mon: HMONITOR) -> Option<RECT> {
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    GetMonitorInfoW(mon, &mut mi).as_bool().then_some(mi.rcMonitor)
}

/// Fenêtre affichée : visible, ni réduite, ni masquée par le bureau virtuel.
unsafe fn shown(h: HWND) -> bool {
    IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool() && dwm_attr::<u32>(h, DWMWA_CLOAKED).unwrap_or(0) == 0
}

/// Jeu ou vidéo : couvre tout son écran sans être une fenêtre d'app simplement maximisée (barre de titre).
/// Sur un écran sans bande réservée, une fenêtre maximisée couvre elle aussi tout l'écran.
unsafe fn is_game(h: HWND) -> bool {
    let style = GetWindowLongPtrW(h, GWL_STYLE) as u32;
    covers_monitor(h) && !(IsZoomed(h).as_bool() && style & WS_CAPTION.0 == WS_CAPTION.0)
}

/// Explorer est apparu ou a redémarré sans qu'on reçoive son annonce (barre lancée avant lui à
/// l'ouverture de session) : on rejoue l'annonce, traitée sur le thread de la fenêtre.
fn watch_explorer(bar: HWND) {
    let current = tray::explorer_tray().0 as isize;
    let msg = TASKBAR_CREATED.load(Relaxed);
    if current != 0 && msg != 0 && current != EXPLORER.load(Relaxed) {
        unsafe {
            let _ = PostMessageW(Some(bar), msg, WPARAM(0), LPARAM(0));
        }
    }
}

/// Une fenêtre à barre de titre, maximisée, ne devrait jamais couvrir l'écran de la barre : la bande
/// réservée l'en empêche. Si c'est le cas, elle a été maximisée avant la réservation. Vrai si on vient
/// de la replacer.
unsafe fn reflow_maximized(h: HWND, bar: HWND) -> bool {
    let style = GetWindowLongPtrW(h, GWL_STYLE) as u32;
    if !IsZoomed(h).as_bool() || style & WS_CAPTION.0 != WS_CAPTION.0 || !is_fullscreen(h, bar) {
        return false;
    }
    if !REFLOWED.lock().unwrap().get_or_insert_with(HashSet::new).insert(h.0 as isize) {
        return false;
    }
    let _ = ShowWindowAsync(h, SW_RESTORE);
    let _ = ShowWindowAsync(h, SW_MAXIMIZE);
    true
}

/// Remet à sa place une fenêtre déjà ouverte au lancement de la barre.
pub fn settle(h: HWND) {
    let bar = hwnd();
    if bar.is_invalid() || h == bar {
        return;
    }
    if !unsafe { reflow_maximized(h, bar) } {
        keep_clear(h);
    }
}

/// Vérifie la fenêtre active, sauf pendant un déplacement à la souris (on ne se bat pas avec la main).
pub fn nudge_foreground() {
    unsafe {
        if GetAsyncKeyState(VK_LBUTTON.0 as i32) < 0 {
            return;
        }
        keep_clear(GetForegroundWindow());
    }
}

/// Une WebView invisible ne dessine plus et ralentit ses timers : 0 % CPU pendant un jeu.
pub fn set_webview_visible(visible: bool) {
    let Some(win) = APP.get().and_then(|app| app.get_webview_window("bar")) else { return };
    let _ = win.with_webview(move |wv| unsafe {
        let _ = wv.controller().SetIsVisible(visible);
    });
}

unsafe fn is_fullscreen(fg: HWND, bar: HWND) -> bool {
    MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST) == MonitorFromWindow(bar, MONITOR_DEFAULTTONEAREST)
        && covers_monitor(fg)
}

/// La fenêtre couvre tout son écran.
unsafe fn covers_monitor(fg: HWND) -> bool {
    if is_shell_window(fg) {
        return false;
    }
    let mon = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    if !GetMonitorInfoW(mon, &mut mi).as_bool() {
        return false;
    }
    let mut r = RECT::default();
    if GetWindowRect(fg, &mut r).is_err() {
        return false;
    }
    let m = mi.rcMonitor;
    r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom
}

/// Appelé à chaque changement de fenêtre active.
pub fn on_foreground(fg: HWND) {
    let bar = hwnd();
    if bar.is_invalid() || fg.is_invalid() || unsafe { is_fullscreen(fg, bar) } {
        return;
    }
    // Une autre fenêtre "toujours au-dessus" activée passe devant nous : on reprend la main.
    unsafe {
        let _ = SetWindowPos(bar, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    }
    keep_clear(fg);
}

/// Décale sous la barre une fenêtre dont la barre de titre se retrouve dessous
/// (fenêtre ouverte en haut de l'écran ou lâchée contre le bord).
pub fn keep_clear(h: HWND) {
    let bar = hwnd();
    if bar.is_invalid() || h == bar || BOTTOM.load(Relaxed) || bar_hidden() {
        return;
    }
    unsafe {
        if !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() || IsZoomed(h).as_bool() {
            return;
        }
        let style = GetWindowLongPtrW(h, GWL_STYLE) as u32;
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
        let framed = style & WS_CAPTION.0 == WS_CAPTION.0 || style & WS_THICKFRAME.0 != 0;
        if style & WS_CHILD.0 != 0 || ex & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) != 0 {
            return;
        }
        // Sans cadre : seulement les vraies fenêtres d'app (Steam, lanceurs de jeux), pas les menus,
        // bulles et écrans de démarrage.
        if !framed && !crate::tasks::is_task(h) {
            return;
        }
        if dwm_attr::<u32>(h, DWMWA_CLOAKED).unwrap_or(0) != 0 || is_shell_window(h) || is_fullscreen(h, bar) {
            return;
        }
        let Some(frame) = dwm_attr::<RECT>(h, DWMWA_EXTENDED_FRAME_BOUNDS) else { return };
        let band = *BAND.lock().unwrap();
        let overlaps = frame.left < band.right && frame.right > band.left && frame.top < band.bottom;
        let mut r = RECT::default();
        if !overlaps || frame.bottom <= band.top || GetWindowRect(h, &mut r).is_err() {
            return;
        }
        let dy = band.bottom - frame.top;
        let flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS;
        // Trop haute pour simplement descendre : on la raccourcit, son bas ne doit pas sortir de l'écran.
        let floor = WIN.lock().unwrap().bottom + 1;
        let (width, height) = (r.right - r.left, r.bottom - r.top);
        let over = frame.bottom + dy - floor;
        if over > 0 && height - over >= 240 && style & WS_THICKFRAME.0 != 0 {
            let _ = SetWindowPos(h, None, r.left, r.top + dy, width, height - over, flags);
        } else {
            let _ = SetWindowPos(h, None, r.left, r.top + dy, 0, 0, flags | SWP_NOSIZE);
        }
    }
}

unsafe fn dwm_attr<T: Default>(h: HWND, attr: DWMWINDOWATTRIBUTE) -> Option<T> {
    let mut value = T::default();
    let size = std::mem::size_of::<T>() as u32;
    DwmGetWindowAttribute(h, attr, &mut value as *mut T as *mut c_void, size).ok()?;
    Some(value)
}

fn is_shell_window(h: HWND) -> bool {
    matches!(
        class_name(h).as_str(),
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "Windows.UI.Core.CoreWindow"
            | "XamlExplorerHostIslandWindow"
            | "TopLevelWindowForOverflowXamlIsland"
            | "NotifyIconOverflowWindow"
    )
}

static TASKBAR_HIDDEN: AtomicBool = AtomicBool::new(false);
/// Le masquage auto a été activé par nous : à désactiver quand on rend la barre.
static AUTOHIDE_BY_US: AtomicBool = AtomicBool::new(false);

pub fn taskbar_hidden() -> bool {
    TASKBAR_HIDDEN.load(Relaxed)
}

/// Cache complètement les barres des tâches Windows (masquage auto activé pour libérer l'écran),
/// ou les réaffiche dans leur état d'origine.
pub fn set_taskbar_hidden(hidden: bool) {
    TASKBAR_HIDDEN.store(hidden, Relaxed);
    if hidden && !taskbar_autohide() {
        set_taskbar_autohide(true);
        AUTOHIDE_BY_US.store(true, Relaxed);
    }
    show_taskbars(!hidden);
    if !hidden && AUTOHIDE_BY_US.swap(false, Relaxed) {
        set_taskbar_autohide(false);
    }
}

/// Explorer réaffiche parfois sa barre (redémarrage, changement d'écran) : on la recache.
fn enforce_taskbar() {
    if TASKBAR_HIDDEN.load(Relaxed) {
        show_taskbars(false);
    }
}

fn show_taskbars(show: bool) {
    unsafe {
        let mut bars = vec![tray::explorer_tray()];
        let mut after: Option<HWND> = None;
        while let Ok(h) = FindWindowExW(None, after, w!("Shell_SecondaryTrayWnd"), PCWSTR::null()) {
            if h.is_invalid() {
                break;
            }
            bars.push(h);
            after = Some(h);
        }
        for h in bars.into_iter().filter(|h| !h.is_invalid()) {
            if IsWindowVisible(h).as_bool() != show {
                let _ = ShowWindowAsync(h, if show { SW_SHOWNOACTIVATE } else { SW_HIDE });
            }
        }
    }
}

pub fn taskbar_autohide() -> bool {
    let mut d = data(HWND::default());
    unsafe { (SHAppBarMessage(ABM_GETSTATE, &mut d) as u32 & ABS_AUTOHIDE) != 0 }
}

pub fn set_taskbar_autohide(on: bool) {
    let mut d = data(tray::explorer_tray());
    d.lParam = LPARAM(if on { ABS_AUTOHIDE } else { ABS_ALWAYSONTOP } as isize);
    unsafe {
        SHAppBarMessage(ABM_SETSTATE, &mut d);
    }
}
