//! Géométrie des barres : une barre par écran.
//!
//! - Chaque écran a sa fenêtre : `bar` sur l'écran principal, `bar-1`, `bar-2`… sur les autres. Elles sont
//!   créées à la demande et gardées cachées quand leur écran disparaît, pour resservir.
//! - Sur chaque écran, une bande est réservée via l'API "AppBar" : les fenêtres maximisées s'arrêtent au bord.
//! - Chaque fenêtre couvre tout son écran (moins 1 px, pour ne pas être prise pour une app plein écran),
//!   mais une *région* Win32 limite la zone visible et cliquable à la barre + aux éléments ouverts
//!   (îlot, panneaux, volet). Le reste est invisible et laisse passer les clics.
//! - Écran branché ou débranché, résolution ou mise à l'échelle changée : tout est recalculé
//!   (WM_DISPLAYCHANGE, WM_DPICHANGED, et une vérification toutes les 800 ms en filet de sécurité).
//! - Quand un jeu occupe un écran, seule la barre de cet écran se cache.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, TryLockError};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, WebviewWindow, WebviewWindowBuilder};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DwmSetWindowAttribute, DWMNCRP_DISABLED, DWMWA_BORDER_COLOR, DWMWA_CLOAKED,
    DWMWA_EXTENDED_FRAME_BOUNDS, DWMWA_NCRENDERING_POLICY, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
    DWMWINDOWATTRIBUTE,
};
use windows::Win32::Graphics::Gdi::{
    CombineRgn, CreateRectRgn, CreateRoundRectRgn, DeleteObject, GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow,
    SetWindowRgn, HGDIOBJ, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST, RGN_OR,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
use windows::Win32::UI::Shell::{
    DefSubclassProc, SHAppBarMessage, SetWindowSubclass, ABE_BOTTOM, ABE_TOP, ABM_GETSTATE, ABM_NEW, ABM_QUERYPOS,
    ABM_REMOVE, ABM_SETPOS, ABM_SETSTATE, ABN_POSCHANGED, ABS_ALWAYSONTOP, ABS_AUTOHIDE, APPBARDATA,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetCursorPos, GetForegroundWindow, GetWindowLongPtrW, GetWindowRect, IsIconic, IsWindow,
    IsWindowVisible, IsZoomed, KillTimer, PostMessageW, RegisterWindowMessageW, SetTimer, SetWindowLongPtrW,
    SetWindowPos, ShowWindowAsync, GWL_EXSTYLE, GWL_STYLE, HWND_TOPMOST, SWP_ASYNCWINDOWPOS, SWP_FRAMECHANGED,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, SW_MAXIMIZE, SW_RESTORE, SW_SHOWNOACTIVATE, WM_APP,
    WM_DISPLAYCHANGE, WM_DPICHANGED, WM_NCACTIVATE, WM_NCPAINT, WM_TIMER, WS_CAPTION, WS_CHILD, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
};

use crate::{publish, sys::class_name, tray};

const CALLBACK_MSG: u32 = WM_APP + 0x51;
/// Minuterie qui regroupe les changements d'écran : ils arrivent en rafale, sur chaque barre.
const RESYNC_TIMER: usize = 0x6d63;
const RESYNC_DELAY_MS: u32 = 300;
/// Étiquette de la barre de l'écran principal (déclarée dans tauri.conf.json).
pub const MAIN: &str = "bar";
/// Création de fenêtre ratée plusieurs fois : on arrête d'essayer.
const MAX_FAILS: u32 = 3;

static APP: OnceLock<AppHandle> = OnceLock::new();
static BARS: Mutex<Vec<Bar>> = Mutex::new(Vec::new());
/// Fenêtres en cours de création (étiquettes).
static PENDING: Mutex<Vec<String>> = Mutex::new(Vec::new());
static FAILS: AtomicU32 = AtomicU32::new(0);
static SYNCING: AtomicBool = AtomicBool::new(false);
/// Faux tant que l'app démarre : les barres sont placées mais pas encore affichées.
static STARTED: AtomicBool = AtomicBool::new(false);
/// Écrans (clé) où un jeu est affiché, et sa fenêtre : la barre de ces écrans se cache. Le jeu reste
/// noté tant qu'il est affiché, même quand on travaille sur un autre écran.
static GAMES: Mutex<Option<HashMap<String, isize>>> = Mutex::new(None);
/// Une app plein écran est au premier plan, sur n'importe quel écran.
static GAME: AtomicBool = AtomicBool::new(false);
/// Écrans vus à la dernière mise en place (clés, tailles, échelles) : un écart relance tout.
static SCREENS_SEEN: Mutex<String> = Mutex::new(String::new());
static BOTTOM: AtomicBool = AtomicBool::new(false);
static HEIGHT: AtomicU32 = AtomicU32::new(42);
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
static EXPLORER: AtomicIsize = AtomicIsize::new(0);
const ZERO: RECT = RECT { left: 0, top: 0, right: 0, bottom: 0 };
/// Fenêtres maximisées déjà remises dans la zone de travail (une seule tentative par fenêtre).
static REFLOWED: Mutex<Option<HashSet<isize>>> = Mutex::new(None);

struct Bar {
    label: String,
    hwnd: isize,
    /// Écran couvert (clé "x,y" de son coin, en pixels physiques) ; vide : aucun écran pour elle.
    mon: String,
    scale: f64,
    /// Rectangle de la fenêtre et bande réservée, en pixels physiques écran.
    win: RECT,
    band: RECT,
    shapes: Vec<Shape>,
    registered: bool,
    /// Affichée : un écran, pas de jeu dessus, démarrage terminé.
    shown: bool,
}

/// Rectangle arrondi en px CSS, relatif à la fenêtre (envoyé par l'interface).
#[derive(Deserialize, Clone, Copy, PartialEq)]
pub struct Shape {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    r: f64,
}

/// Position de la barre dans sa fenêtre, en px CSS, et écran qu'elle couvre.
#[derive(Serialize, PartialEq)]
struct Geometry {
    bar_top: f64,
    bar_height: f64,
    bottom: bool,
    /// Clé de l'écran : le dock d'une barre secondaire n'y montre que les fenêtres de cet écran.
    mon: String,
    main: bool,
}

struct Screen {
    key: String,
    rect: RECT,
    scale: f64,
}

fn as_hwnd(h: isize) -> HWND {
    HWND(h as *mut c_void)
}

/// Barre de l'écran principal.
pub fn hwnd() -> HWND {
    BARS.lock().unwrap().iter().find(|b| b.label == MAIN).map_or(HWND::default(), |b| as_hwnd(b.hwnd))
}

/// Fenêtre et échelle (pixels physiques par pixel CSS) de la barre `label`.
pub fn bar_window(label: &str) -> Option<(HWND, f64)> {
    BARS.lock().unwrap().iter().find(|b| b.label == label).map(|b| (as_hwnd(b.hwnd), b.scale.max(1.0)))
}

/// Une des barres (affichée ou non).
pub fn is_bar(h: HWND) -> bool {
    !h.is_invalid() && BARS.lock().unwrap().iter().any(|b| b.hwnd == h.0 as isize)
}

fn data(h: HWND) -> APPBARDATA {
    APPBARDATA { cbSize: std::mem::size_of::<APPBARDATA>() as u32, hWnd: h, ..Default::default() }
}

fn key(x: i32, y: i32) -> String {
    format!("{x},{y}")
}

/// Clé de l'écran d'une fenêtre (celui qui en contient la plus grande part).
pub fn monitor_key(h: HWND) -> String {
    unsafe { monitor_rect(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST)) }.map_or_else(String::new, |r| key(r.left, r.top))
}

/// Écrans, le principal en premier, puis de gauche à droite.
fn screens(app: &AppHandle) -> Vec<Screen> {
    let primary = app.primary_monitor().ok().flatten().map(|m| (m.position().x, m.position().y));
    let mut list: Vec<Screen> = app
        .available_monitors()
        .unwrap_or_default()
        .iter()
        .map(|m| {
            let (p, s) = (m.position(), m.size());
            Screen {
                key: key(p.x, p.y),
                rect: RECT { left: p.x, top: p.y, right: p.x + s.width as i32, bottom: p.y + s.height as i32 },
                scale: m.scale_factor(),
            }
        })
        .collect();
    list.sort_by_key(|s| (Some((s.rect.left, s.rect.top)) != primary, s.rect.left, s.rect.top));
    list
}

fn signature(list: &[Screen]) -> String {
    list.iter()
        .map(|s| format!("{}:{}x{}@{}", s.key, s.rect.right - s.rect.left, s.rect.bottom - s.rect.top, s.scale))
        .collect::<Vec<_>>()
        .join(";")
}

pub fn init(app: &AppHandle, bottom: bool, height: u32) -> tauri::Result<()> {
    let _ = APP.set(app.clone());
    BOTTOM.store(bottom, Relaxed);
    HEIGHT.store(height, Relaxed);
    EXPLORER.store(tray::explorer_tray().0 as isize, Relaxed);
    unsafe {
        TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Relaxed);
    }
    let win = app.get_webview_window(MAIN).ok_or(tauri::Error::WindowNotFound)?;
    adopt(&win)?;
    Ok(())
}

/// Prend en charge une fenêtre de barre : sans cadre, messages d'écran et d'AppBar, puis placement.
/// Sur le thread des fenêtres.
fn adopt(win: &WebviewWindow) -> tauri::Result<()> {
    let h = HWND(win.hwnd()?.0);
    unsafe {
        strip_frame(h);
        let _ = SetWindowSubclass(h, Some(subclass), 0x6d62, 0);
    }
    BARS.lock().unwrap().push(Bar {
        label: win.label().to_string(),
        hwnd: h.0 as isize,
        mon: String::new(),
        scale: 1.0,
        win: ZERO,
        band: ZERO,
        shapes: Vec::new(),
        registered: false,
        shown: false,
    });
    sync(true);
    Ok(())
}

/// Hauteur ou bord changés. Sur le thread des fenêtres.
pub fn configure(bottom: bool, height: u32) {
    BOTTOM.store(bottom, Relaxed);
    HEIGHT.store(height, Relaxed);
    sync(true);
}

/// Fin du démarrage : les barres s'affichent.
pub fn show() {
    STARTED.store(true, Relaxed);
    sync(false);
}

/// Remet tout en place depuis n'importe quel thread.
fn request_sync(force: bool) {
    if let Some(app) = APP.get() {
        let _ = app.run_on_main_thread(move || sync(force));
    }
}

/// Attribue un écran à chaque barre, place les fenêtres, réserve les bandes. Toujours sur le thread des
/// fenêtres. `force` redemande chaque bande à Explorer même si elle n'a pas bougé (écrans changés).
fn sync(force: bool) {
    // Explorer peut nous notifier (ABN_POSCHANGED) pendant nos propres appels : on ne s'y relance pas.
    if SYNCING.swap(true, Relaxed) {
        return;
    }
    sync_now(force);
    SYNCING.store(false, Relaxed);
}

fn sync_now(force: bool) {
    let Some(app) = APP.get() else { return };
    let list = screens(app);
    if list.is_empty() {
        return;
    }
    *SCREENS_SEEN.lock().unwrap() = signature(&list);
    let games: HashSet<String> = GAMES.lock().unwrap().as_ref().map(|g| g.keys().cloned().collect()).unwrap_or_default();
    let started = STARTED.load(Relaxed);
    let bottom = BOTTOM.load(Relaxed);
    let height = HEIGHT.load(Relaxed) as f64;

    // Attribution : la barre principale sur l'écran principal ; les autres gardent leur écran si possible.
    let (plan, missing) = {
        let bars = BARS.lock().unwrap();
        let mut taken = vec![false; list.len()];
        let mut target: Vec<Option<usize>> = vec![None; bars.len()];
        if let Some(i) = bars.iter().position(|b| b.label == MAIN) {
            target[i] = Some(0);
            taken[0] = true;
        }
        for (i, b) in bars.iter().enumerate().filter(|(_, b)| b.label != MAIN) {
            if let Some(m) = list.iter().position(|s| s.key == b.mon).filter(|&m| !taken[m]) {
                target[i] = Some(m);
                taken[m] = true;
            }
        }
        for (i, _) in bars.iter().enumerate().filter(|(_, b)| b.label != MAIN) {
            if target[i].is_none() {
                if let Some(m) = taken.iter().position(|t| !t) {
                    target[i] = Some(m);
                    taken[m] = true;
                }
            }
        }
        let plan: Vec<(String, isize, RECT, bool, bool, Option<usize>)> = bars
            .iter()
            .zip(&target)
            .map(|(b, t)| (b.label.clone(), b.hwnd, b.band, b.registered, b.shown, *t))
            .collect();
        (plan, taken.iter().filter(|t| !**t).count())
    };

    let mut geometry = BTreeMap::new();
    for (label, hwnd, old_band, registered, was_shown, target) in plan {
        let h = as_hwnd(hwnd);
        let Some(m) = target else {
            // Plus d'écran pour cette barre : cachée, bande rendue.
            if was_shown {
                hide(h, &label);
            }
            if registered {
                let mut d = data(h);
                unsafe {
                    SHAppBarMessage(ABM_REMOVE, &mut d);
                }
            }
            update(&label, |b| {
                b.mon.clear();
                b.registered = false;
                b.shown = false;
                b.band = ZERO;
            });
            continue;
        };
        let screen = &list[m];
        let full = screen.rect;
        let scale = screen.scale;
        let thick = (height * scale).round() as i32;
        // 1 px de moins que l'écran, du côté opposé à la barre. La fenêtre d'abord, sur son écran, avant de
        // réserver la bande : Windows recale lui-même les fenêtres maximisées.
        let win = if bottom { RECT { top: full.top + 1, ..full } } else { RECT { bottom: full.bottom - 1, ..full } };
        place(h, win);
        let band = unsafe { reserve(h, full, thick, bottom, registered, old_band, force) };
        let show = started && !games.contains(&screen.key);
        update(&label, |b| {
            b.mon = screen.key.clone();
            b.scale = scale;
            b.win = win;
            b.band = band;
            b.registered = true;
            b.shown = show;
        });
        apply_region(&label);
        if show && !was_shown {
            unsafe {
                let _ = ShowWindowAsync(h, SW_SHOWNOACTIVATE);
            }
            set_webview_visible(&label, true);
        } else if !show && was_shown {
            hide(h, &label);
        }
        geometry.insert(
            label.clone(),
            Geometry {
                bar_top: (band.top - win.top) as f64 / scale,
                bar_height: (band.bottom - band.top) as f64 / scale,
                bottom,
                mon: screen.key.clone(),
                main: label == MAIN,
            },
        );
    }
    publish(app, "geometry", &geometry);
    if missing > 0 {
        create_bars(missing);
    }
}

fn update(label: &str, change: impl FnOnce(&mut Bar)) {
    if let Some(b) = BARS.lock().unwrap().iter_mut().find(|b| b.label == label) {
        change(b);
    }
}

/// Réserve la bande de la barre sur son écran ; renvoie la bande accordée par Explorer.
unsafe fn reserve(h: HWND, full: RECT, thick: i32, bottom: bool, registered: bool, old: RECT, force: bool) -> RECT {
    let clamp = |rc: &mut RECT| {
        if bottom {
            rc.top = rc.bottom - thick
        } else {
            rc.bottom = rc.top + thick
        }
    };
    let mut d = data(h);
    d.uCallbackMessage = CALLBACK_MSG;
    d.uEdge = if bottom { ABE_BOTTOM } else { ABE_TOP };
    d.rc = full;
    clamp(&mut d.rc);
    if !registered {
        SHAppBarMessage(ABM_NEW, &mut d);
    }
    SHAppBarMessage(ABM_QUERYPOS, &mut d);
    clamp(&mut d.rc);
    // Une bande inchangée n'est pas reposée : chaque pose notifie les autres barres, qui se repositionnent.
    if force || !registered || d.rc != old {
        SHAppBarMessage(ABM_SETPOS, &mut d);
    }
    d.rc
}

fn hide(h: HWND, label: &str) {
    unsafe {
        let _ = ShowWindowAsync(h, SW_HIDE);
    }
    set_webview_visible(label, false);
}

/// Crée les fenêtres des écrans qui n'en ont pas encore (hors du thread des fenêtres, sinon WebView2
/// bloque) puis les prend en charge.
fn create_bars(count: usize) {
    let Some(app) = APP.get().cloned() else { return };
    if FAILS.load(Relaxed) >= MAX_FAILS {
        return;
    }
    let labels: Vec<String> = {
        let mut pending = PENDING.lock().unwrap();
        if !pending.is_empty() {
            return;
        }
        let used: HashSet<String> = BARS.lock().unwrap().iter().map(|b| b.label.clone()).collect();
        let labels: Vec<String> = (1..).map(|n| format!("{MAIN}-{n}")).filter(|l| !used.contains(l)).take(count).collect();
        pending.extend(labels.iter().cloned());
        labels
    };
    std::thread::spawn(move || {
        let Some(base) = app.config().app.windows.iter().find(|w| w.label == MAIN).cloned() else { return };
        for label in labels {
            let mut cfg = base.clone();
            cfg.label = label.clone();
            let built = WebviewWindowBuilder::from_config(&app, &cfg).and_then(|b| b.build());
            if let Err(e) = &built {
                FAILS.fetch_add(1, Relaxed);
                crate::watchdog::log(&format!("barre {label} : création impossible ({e})"));
            }
            let handle = app.clone();
            let _ = app.run_on_main_thread(move || {
                PENDING.lock().unwrap().retain(|l| *l != label);
                if let Some(win) = handle.get_webview_window(&label) {
                    crate::setup_webview(&win);
                    let _ = adopt(&win);
                }
            });
        }
    });
}

/// Rectangle en px CSS de la fenêtre `label` -> pixels physiques écran. None si cette barre est cachée.
pub fn to_screen(label: &str, x: f64, y: f64, w: f64, h: f64) -> Option<RECT> {
    let bars = BARS.lock().unwrap();
    let b = bars.iter().find(|b| b.label == label && b.shown)?;
    let px = |v: f64| (v * b.scale).round() as i32;
    let win = b.win;
    Some(RECT { left: win.left + px(x), top: win.top + px(y), right: win.left + px(x + w), bottom: win.top + px(y + h) })
}

fn place(h: HWND, r: RECT) {
    unsafe {
        let _ = SetWindowPos(h, Some(HWND_TOPMOST), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOACTIVATE);
    }
}

/// Zones visibles en plus de la barre (îlot déployé, panneaux, volet latéral), pour la fenêtre `label`.
pub fn set_shapes(label: &str, shapes: Vec<Shape>) {
    {
        let mut bars = BARS.lock().unwrap();
        let Some(b) = bars.iter_mut().find(|b| b.label == label) else { return };
        if b.shapes == shapes {
            return;
        }
        b.shapes = shapes;
    }
    apply_region(label);
}

fn apply_region(label: &str) {
    let Some((h, band, win, shapes, s)) = BARS
        .lock()
        .unwrap()
        .iter()
        .find(|b| b.label == label)
        .map(|b| (as_hwnd(b.hwnd), b.band, b.win, b.shapes.clone(), b.scale.max(1.0)))
    else {
        return;
    };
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
        SetWindowRgn(h, Some(region), true);
    }
}

/// Rend les bandes réservées (et la barre Windows) : sortie, plantage ou relance.
pub fn remove() {
    if TASKBAR_HIDDEN.load(Relaxed) {
        set_taskbar_hidden(false);
    }
    // Plus aucune remise en place : Explorer notifie les autres barres pendant chaque retrait.
    SYNCING.store(true, Relaxed);
    // Jamais d'attente infinie : le thread qui plante tient peut-être la liste.
    let mut handles = Vec::new();
    for _ in 0..40 {
        let mut bars = match BARS.try_lock() {
            Ok(bars) => bars,
            Err(TryLockError::Poisoned(p)) => p.into_inner(),
            Err(TryLockError::WouldBlock) => {
                std::thread::sleep(std::time::Duration::from_millis(5));
                continue;
            }
        };
        handles = bars
            .iter_mut()
            .filter(|b| b.registered)
            .map(|b| {
                b.registered = false;
                as_hwnd(b.hwnd)
            })
            .collect();
        break;
    }
    // Hors du verrou : chaque retrait peut nous renvoyer des messages sur ce thread.
    for h in handles {
        let mut d = data(h);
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

/// Les changements d'écran arrivent en rafale (et sur chaque barre) : une seule remise en place, un peu après.
fn schedule_resync() {
    let main = hwnd();
    if !main.is_invalid() {
        unsafe {
            let _ = SetTimer(Some(main), RESYNC_TIMER, RESYNC_DELAY_MS, None);
        }
    }
}

unsafe extern "system" fn subclass(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _id: usize, _data: usize) -> LRESULT {
    match msg {
        // lParam = -1 : changer l'état actif sans redessiner de cadre.
        WM_NCACTIVATE => return DefSubclassProc(h, msg, wp, LPARAM(-1)),
        WM_NCPAINT => return LRESULT(0),
        WM_DISPLAYCHANGE => schedule_resync(),
        // tao redimensionne la fenêtre selon la nouvelle échelle ; on la remet ensuite à sa place.
        WM_DPICHANGED => {
            let result = DefSubclassProc(h, msg, wp, lp);
            schedule_resync();
            return result;
        }
        WM_TIMER if wp.0 == RESYNC_TIMER => {
            let _ = KillTimer(Some(h), RESYNC_TIMER);
            sync(true);
            return LRESULT(0);
        }
        _ => {}
    }
    if msg == CALLBACK_MSG && wp.0 as u32 == ABN_POSCHANGED {
        sync(false);
    } else if msg != 0 && msg == TASKBAR_CREATED.load(Relaxed) {
        // Vrai redémarrage d'Explorer (pas notre propre diffusion) : il a oublié nos AppBar.
        let current = tray::explorer_tray().0 as isize;
        if EXPLORER.swap(current, Relaxed) != current {
            BARS.lock().unwrap().iter_mut().for_each(|b| b.registered = false);
            sync(true);
            // Le nouvel Explorer ne sait pas non plus que sa barre doit rester cachée.
            if TASKBAR_HIDDEN.load(Relaxed) {
                set_taskbar_hidden(true);
            }
        }
    }
    DefSubclassProc(h, msg, wp, lp)
}

/// Barres affichées : étiquette, fenêtre, écran.
fn shown_bars() -> Vec<(String, HWND, String)> {
    BARS.lock().unwrap().iter().filter(|b| b.shown).map(|b| (b.label.clone(), as_hwnd(b.hwnd), b.mon.clone())).collect()
}

pub fn shown_labels() -> Vec<String> {
    shown_bars().into_iter().map(|(label, ..)| label).collect()
}

/// Barre affichée sur l'écran `mon`.
pub fn label_on(mon: &str) -> Option<String> {
    shown_bars().into_iter().find(|(_, _, m)| m == mon).map(|(label, ..)| label)
}

/// Barre où ouvrir le lanceur : celle de l'écran sous la souris, sinon la principale.
pub fn launcher_bar() -> Option<(String, HWND)> {
    let bars = shown_bars();
    let mut pt = POINT::default();
    let here = unsafe { GetCursorPos(&mut pt).is_ok() }
        .then(|| unsafe { monitor_rect(MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST)) })
        .flatten()
        .map(|r| key(r.left, r.top));
    bars.iter()
        .find(|(_, _, m)| Some(m) == here.as_ref())
        .or_else(|| bars.iter().find(|(label, ..)| label == MAIN))
        .or(bars.first())
        .map(|(label, h, _)| (label.clone(), *h))
}

/// Vrai quand un jeu ou une vidéo plein écran est affiché sur un écran (sa barre est cachée). Les travaux
/// lourds (compteurs GPU, ping Claude, météo) attendent.
pub fn fullscreen_active() -> bool {
    GAMES.lock().unwrap().as_ref().is_some_and(|g| !g.is_empty())
}

/// Vrai quand aucune barre n'est affichée : l'interface n'a rien à montrer.
pub fn bar_hidden() -> bool {
    !BARS.lock().unwrap().iter().any(|b| b.shown)
}

/// Vrai quand une app plein écran est au premier plan, sur n'importe quel écran : les travaux de fond
/// (hook clavier, indexation) s'effacent alors aussi, les autres barres restant affichées.
pub fn fullscreen_anywhere() -> bool {
    GAME.load(Relaxed)
}

/// Cache la barre d'un écran où un jeu (ou une vidéo plein écran) s'affiche ; elle revient quand le jeu se
/// ferme, se réduit ou qu'on travaille dans une autre fenêtre de cet écran. Vérifie aussi que les écrans
/// n'ont pas changé sans qu'on le sache. Appelé toutes les 800 ms et à chaque changement de fenêtre active.
pub fn check_fullscreen() {
    let main = hwnd();
    if main.is_invalid() {
        return;
    }
    enforce_taskbar();
    watch_explorer(main);
    watch_screens();
    unsafe {
        let fg = GetForegroundWindow();
        if is_bar(fg) {
            GAME.store(false, Relaxed);
        }
        // Une barre ou le bureau : rien ne change (un clic sur le bureau d'un autre écran ne doit pas
        // ramener la barre par-dessus le jeu).
        if fg.is_invalid() || is_bar(fg) || is_shell_window(fg) {
            return;
        }
        // Fenêtre maximisée avant que la bande ne soit réservée : elle couvre tout l'écran comme un
        // jeu, et cacherait la barre. On la remet dans la zone de travail au lieu de s'effacer.
        if reflow_maximized(fg) {
            return;
        }
        let fg_mon = monitor_key(fg);
        let fg_game = is_game(fg);
        GAME.store(fg_game, Relaxed);
        let changed = {
            let mut guard = GAMES.lock().unwrap();
            let games = guard.get_or_insert_with(HashMap::new);
            let before: HashSet<String> = games.keys().cloned().collect();
            if fg_game {
                games.insert(fg_mon, fg.0 as isize);
            } else {
                games.remove(&fg_mon);
            }
            // Jeux restés affichés sur les autres écrans pendant qu'on travaille ailleurs.
            games.retain(|mon, h| {
                let h = as_hwnd(*h);
                IsWindow(Some(h)).as_bool() && monitor_key(h) == *mon && shown(h) && is_game(h)
            });
            before != games.keys().cloned().collect::<HashSet<_>>()
        };
        if changed {
            request_sync(false);
        }
    }
}

/// Filet de sécurité : écrans changés sans que les barres aient reçu WM_DISPLAYCHANGE.
fn watch_screens() {
    let Some(app) = APP.get() else { return };
    let now = signature(&screens(app));
    if !now.is_empty() && *SCREENS_SEEN.lock().unwrap() != now {
        request_sync(true);
    }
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

/// Une barre affichée occupe l'écran de cette fenêtre.
fn bar_shown_on(h: HWND) -> bool {
    let mon = monitor_key(h);
    BARS.lock().unwrap().iter().any(|b| b.shown && b.mon == mon)
}

/// Une fenêtre à barre de titre, maximisée, ne devrait jamais couvrir l'écran d'une barre : la bande
/// réservée l'en empêche. Si c'est le cas, elle a été maximisée avant la réservation. Vrai si on vient
/// de la replacer.
unsafe fn reflow_maximized(h: HWND) -> bool {
    let style = GetWindowLongPtrW(h, GWL_STYLE) as u32;
    if !IsZoomed(h).as_bool() || style & WS_CAPTION.0 != WS_CAPTION.0 || !covers_monitor(h) || !bar_shown_on(h) {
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
    if h.is_invalid() || is_bar(h) {
        return;
    }
    if !unsafe { reflow_maximized(h) } {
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
pub fn set_webview_visible(label: &str, visible: bool) {
    let Some(win) = APP.get().and_then(|app| app.get_webview_window(label)) else { return };
    let _ = win.with_webview(move |wv| unsafe {
        let _ = wv.controller().SetIsVisible(visible);
    });
}

/// La fenêtre couvre tout son écran.
unsafe fn covers_monitor(fg: HWND) -> bool {
    if is_shell_window(fg) {
        return false;
    }
    let Some(m) = monitor_rect(MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST)) else { return false };
    let mut r = RECT::default();
    if GetWindowRect(fg, &mut r).is_err() {
        return false;
    }
    r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom
}

/// Appelé à chaque changement de fenêtre active.
pub fn on_foreground(fg: HWND) {
    if fg.is_invalid() || is_bar(fg) {
        return;
    }
    let full = unsafe { covers_monitor(fg) };
    let fg_mon = if full { monitor_key(fg) } else { String::new() };
    // Une autre fenêtre "toujours au-dessus" activée passe devant nous : on reprend la main, sauf sur
    // l'écran d'un plein écran (sa barre va se cacher).
    for (_, h, mon) in shown_bars() {
        if full && mon == fg_mon {
            continue;
        }
        unsafe {
            let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }
    keep_clear(fg);
}

/// Décale sous la barre une fenêtre dont la barre de titre se retrouve dessous
/// (fenêtre ouverte en haut de l'écran ou lâchée contre le bord).
pub fn keep_clear(h: HWND) {
    if h.is_invalid() || BOTTOM.load(Relaxed) || is_bar(h) {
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
        if dwm_attr::<u32>(h, DWMWA_CLOAKED).unwrap_or(0) != 0 || is_shell_window(h) || covers_monitor(h) {
            return;
        }
        let Some(frame) = dwm_attr::<RECT>(h, DWMWA_EXTENDED_FRAME_BOUNDS) else { return };
        // Bande d'une barre affichée sous laquelle passe le haut de la fenêtre.
        let Some((band, win)) = BARS
            .lock()
            .unwrap()
            .iter()
            .filter(|b| b.shown)
            .map(|b| (b.band, b.win))
            .find(|(band, _)| {
                frame.left < band.right && frame.right > band.left && frame.top < band.bottom && frame.bottom > band.top
            })
        else {
            return;
        };
        let mut r = RECT::default();
        if GetWindowRect(h, &mut r).is_err() {
            return;
        }
        let dy = band.bottom - frame.top;
        let flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS;
        // Trop haute pour simplement descendre : on la raccourcit, son bas ne doit pas sortir de l'écran.
        let floor = win.bottom + 1;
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

/// Tours de `enforce_taskbar` (800 ms chacun) entre deux vérifications du masquage auto.
static AUTOHIDE_CHECK: AtomicU32 = AtomicU32::new(0);

/// Explorer réaffiche parfois sa barre (redémarrage, changement d'écran) : on la recache.
///
/// Il peut aussi perdre le masquage auto : réglage envoyé avant que sa barre soit prête à l'ouverture de
/// session, ou remis à son état enregistré une fois prête. Cachée mais plus en masquage auto, sa barre
/// réserve toujours 48 px en bas de chaque écran : les fenêtres maximisées s'arrêtent au-dessus d'un trou
/// vide. On le vérifie toutes les 4 s environ (un message à Explorer).
fn enforce_taskbar() {
    if !TASKBAR_HIDDEN.load(Relaxed) {
        return;
    }
    show_taskbars(false);
    if AUTOHIDE_CHECK.fetch_add(1, Relaxed) % 5 == 0 && !tray::explorer_tray().is_invalid() && !taskbar_autohide() {
        set_taskbar_autohide(true);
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
