//! Touche Windows : ouvre le lanceur de maxbar à la place du menu Démarrer.
//!
//! Un hook clavier bas niveau suit la touche Win. Relâchée sans qu'aucune autre touche ni aucun clic ne soit
//! survenu entre-temps, elle ouvre (ou referme) le lanceur ; Win+S l'ouvre en mode recherche. Les raccourcis
//! dont maxbar a l'équivalent ouvrent maxbar et pas l'ancienne interface : Win+A (paramètres rapides), Win+N
//! (agenda), Win+V (presse-papiers), Win+B (icônes cachées), Win+1…9 (apps du dock). Les touches volume et
//! musique sont traitées par maxbar : plus de bandeau de volume Windows. Toutes les autres combinaisons
//! passent intactes. Pour que Windows n'ouvre pas son propre menu, une frappe factice est glissée juste avant
//! le relâchement : il croit alors à une combinaison.
//!
//! Windows retire sans prévenir un hook qui tarde à répondre : le callback ne manipule que des atomiques et
//! délègue tout le reste. En plein écran (jeu, vidéo, sur n'importe quel écran) ou si la fonction est désactivée,
//! le hook est désinstallé.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicU8, Ordering::Relaxed};
use std::sync::OnceLock;
use std::thread::{self, Thread};

use tauri::{AppHandle, Emitter};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VK_CAPITAL,
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_KEYUP, MOUSEINPUT, VIRTUAL_KEY, VK_A, VK_B, VK_CONTROL, VK_LWIN, VK_MEDIA_NEXT_TRACK,
    VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK, VK_MENU, VK_N, VK_RWIN, VK_S, VK_SHIFT, VK_V, VK_VOLUME_DOWN,
    VK_VOLUME_MUTE, VK_VOLUME_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetForegroundWindow, GetMessageW, IsIconic, IsWindow, KillTimer, PeekMessageW, PostThreadMessageW,
    SetForegroundWindow, SetTimer, SetWindowsHookExW, UnhookWindowsHookEx, HC_ACTION, HHOOK, HOOKPROC, KBDLLHOOKSTRUCT,
    LLKHF_INJECTED, LLKHF_UP, MSG, PM_NOREMOVE, WH_KEYBOARD_LL, WH_MOUSE_LL, WINDOWS_HOOK_ID, WM_APP, WM_LBUTTONDOWN,
    WM_MBUTTONDOWN, WM_MOUSEHWHEEL, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_TIMER, WM_USER, WM_XBUTTONDOWN,
};

use crate::{appbar, audio, media, tasks};

/// Signature de nos propres frappes injectées (dwExtraInfo) : le hook les laisse passer sans les compter.
const TAG: usize = 0x6D61_7862;
/// Touche virtuelle sans usage, envoyée pour « masquer » le relâchement de Win.
/// Même choix que PowerToys Keyboard Manager (DUMMY_KEY, licence MIT).
const DUMMY: VIRTUAL_KEY = VIRTUAL_KEY(0xFF);

const MSG_SYNC: u32 = WM_APP + 1;
const MSG_MOUSE: u32 = WM_APP + 2;
/// Renouvellement du hook, en tours de minuteur (une seconde chacun).
const RENEW_TICKS: u32 = 60;

/// Aucune touche Win suivie.
const IDLE: u8 = 0;
/// Win tenue seule : son relâchement ouvrira le lanceur.
const ALONE: u8 = 1;
/// Win tenue pendant un clic : Windows n'a vu aucune autre touche, il faut quand même masquer le relâchement.
const MASK: u8 = 2;
/// Combinaison que Windows a vue (Win+E, Ctrl+Win...) : on ne s'en mêle plus.
const CHORD: u8 = 3;

const TOGGLE: u8 = 1;
const SEARCH: u8 = 2;
const QUICK: u8 = 3;
const DRAWER: u8 = 4;
const CLIP: u8 = 5;
const TRAY: u8 = 6;
/// Win+1 à Win+9 : `DOCK + n - 1`.
const DOCK: u8 = 10;

/// Touches musique, en bits de `MEDIA`.
const M_TOGGLE: u8 = 1;
const M_NEXT: u8 = 2;
const M_PREV: u8 = 4;
/// Pas du volume par appui, comme Windows.
const VOLUME_STEP: f32 = 0.02;

static ENABLED: AtomicBool = AtomicBool::new(false);
static HOOK_THREAD: AtomicU32 = AtomicU32::new(0);
static STATE: AtomicU8 = AtomicU8::new(IDLE);
/// Touche Win (gauche ou droite) dont on suit l'appui.
static HELD: AtomicU32 = AtomicU32::new(0);
/// Touches avalées (bit `vk - 0x30`, de 0 à Z) : leurs répétitions et leur relâchement le seront aussi.
static EATEN: AtomicU64 = AtomicU64::new(0);
static REQUEST: AtomicU8 = AtomicU8::new(0);
/// Appuis sur les touches volume pas encore traités (+1 monter, -1 baisser), coupures du son, touches musique.
static VOL_STEPS: AtomicI32 = AtomicI32::new(0);
static MUTES: AtomicU32 = AtomicU32::new(0);
static MEDIA: AtomicU8 = AtomicU8::new(0);
/// Verr. Maj vient d'être relâchée : l'îlot affiche son état.
static CAPS: AtomicBool = AtomicBool::new(false);
static WORKER: OnceLock<Thread> = OnceLock::new();

pub fn start(app: AppHandle) {
    if WORKER.get().is_some() {
        return;
    }
    let Ok(worker) = thread::Builder::new().name("winkey-launcher".into()).spawn(move || serve(app)) else {
        return;
    };
    let _ = WORKER.set(worker.thread().clone());
    let _ = thread::Builder::new().name("winkey-hook".into()).spawn(hook_thread);
}

/// Interception de la touche Win (config `win_key`). Désactivée, le hook est désinstallé.
pub fn set_enabled(on: bool) {
    ENABLED.store(on, Relaxed);
    post(MSG_SYNC, 0);
}

/// Rend le premier plan à la fenêtre active avant l'ouverture du lanceur. À appeler quand il se referme sans
/// rien lancer (Échap, nouvel appui sur Win) : sinon le clavier reste sur la barre, invisible.
#[tauri::command]
pub fn restore_focus() {
    let previous = tasks::active_window();
    unsafe {
        if appbar::is_bar(GetForegroundWindow()) && IsWindow(Some(previous)).as_bool() && !IsIconic(previous).as_bool() {
            let _ = SetForegroundWindow(previous);
        }
    }
}

/// Ouvre le lanceur ou le panneau demandé par le hook, hors du callback ; applique les touches volume et musique.
fn serve(app: AppHandle) {
    loop {
        thread::park();
        let steps = VOL_STEPS.swap(0, Relaxed);
        if steps != 0 {
            audio::send(audio::Action::Step(steps as f32 * VOLUME_STEP));
        }
        if MUTES.swap(0, Relaxed) % 2 == 1 {
            audio::send(audio::Action::ToggleMute);
        }
        let keys = MEDIA.swap(0, Relaxed);
        for (bit, action) in [(M_TOGGLE, "toggle"), (M_NEXT, "next"), (M_PREV, "prev")] {
            if keys & bit != 0 {
                media::control(action);
            }
        }
        if CAPS.swap(false, Relaxed) {
            // L'état de la touche n'est à jour qu'une fois la frappe passée.
            thread::sleep(std::time::Duration::from_millis(40));
            let on = unsafe { GetKeyState(VK_CAPITAL.0 as i32) } & 1 != 0;
            if let Some((label, _)) = appbar::launcher_bar() {
                let _ = app.emit("hotkey", serde_json::json!({ "action": "caps", "on": on, "label": label }));
            }
        }
        let request = REQUEST.swap(0, Relaxed);
        if request == 0 || appbar::fullscreen_anywhere() {
            continue;
        }
        // Win+chiffre : le dock de la barre principale, dans l'ordre affiché (comme Windows).
        if request >= DOCK {
            let label = appbar::shown_labels().into_iter().min_by_key(|l| l != appbar::MAIN);
            if let Some(label) = label {
                let index = request - DOCK;
                let _ = app.emit("hotkey", serde_json::json!({ "action": "dock", "index": index, "label": label }));
            }
            continue;
        }
        // Le lanceur et les panneaux s'ouvrent dans la barre de l'écran où se trouve la souris.
        let Some((label, bar)) = appbar::launcher_bar() else { continue };
        bring_to_front(bar);
        let action = match request {
            TOGGLE => "toggle",
            SEARCH => "search",
            QUICK => "quick",
            DRAWER => "drawer",
            CLIP => "clip",
            TRAY => "tray",
            _ => continue,
        };
        if request == TOGGLE || request == SEARCH {
            let _ = app.emit("launcher", serde_json::json!({ "mode": action, "label": label }));
        } else {
            let _ = app.emit("hotkey", serde_json::json!({ "action": action, "label": label }));
        }
    }
}

/// Donne le premier plan à la barre ; wry passe ensuite le focus clavier à WebView2 (WM_SETFOCUS).
///
/// `WebviewWindow::set_focus()` ne ferait rien ici : tao croit la fenêtre invisible, puisqu'elle est affichée
/// par `appbar::show` et non par tao.
fn bring_to_front(bar: HWND) {
    if bar.is_invalid() {
        return;
    }
    unsafe {
        if GetForegroundWindow() == bar || SetForegroundWindow(bar).as_bool() {
            return;
        }
        // Astuce de PowerToys (FancyZones, licence MIT) : une entrée souris vide fait de nous le dernier
        // processus à avoir reçu une entrée, ce qui lève le verrou de premier plan.
        let nudge = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 { mi: MOUSEINPUT { dwExtraInfo: TAG, ..Default::default() } },
        };
        SendInput(&[nudge], size_of::<INPUT>() as i32);
        let _ = SetForegroundWindow(bar);
    }
}

fn hook_thread() {
    let mut hooks = Hooks::default();
    let mut msg = MSG::default();
    unsafe {
        // Toutes les frappes du système transitent par ce thread : il ne doit pas attendre son tour.
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        // Crée la file de messages avant de publier l'identifiant, sinon PostThreadMessage échoue.
        let _ = PeekMessageW(&mut msg, None, WM_USER, WM_USER, PM_NOREMOVE);
        HOOK_THREAD.store(GetCurrentThreadId(), Relaxed);
        hooks.sync();
        // Les callbacks des hooks sont appelés depuis GetMessageW.
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            match msg.message {
                WM_TIMER | MSG_SYNC => hooks.sync(),
                MSG_MOUSE => hooks.watch_mouse(msg.wParam.0 != 0),
                _ => {}
            }
        }
    }
}

#[derive(Default)]
struct Hooks {
    keyboard: Option<HHOOK>,
    /// Posé seulement tant que Win est tenue seule, pour repérer Win+clic sans ralentir la souris le reste du temps.
    mouse: Option<HHOOK>,
    timer: usize,
    age: u32,
}

impl Hooks {
    /// Installe ou retire le hook selon la config et le plein écran. Rappelé chaque seconde tant que la
    /// fonction est activée.
    fn sync(&mut self) {
        let enabled = ENABLED.load(Relaxed);
        let wanted = enabled && !appbar::fullscreen_anywhere();
        match self.keyboard {
            None if wanted => {
                self.forget();
                EATEN.store(0, Relaxed);
                self.keyboard = install(WH_KEYBOARD_LL, Some(keyboard_proc));
                self.age = 0;
            }
            Some(hook) if !wanted => {
                unhook(hook);
                self.keyboard = None;
                self.forget();
            }
            Some(hook) => self.renew(hook),
            None => {}
        }
        // Relâchement de Win jamais reçu (Win+L, bureau sécurisé...) : on repart de zéro.
        if STATE.load(Relaxed) != IDLE && !win_down() {
            self.forget();
        }
        self.set_timer(enabled);
    }

    /// Windows retire sans rien dire un hook qui a tardé une seule fois (sortie de veille, machine saturée) :
    /// on le renouvelle chaque minute, le nouveau avant l'ancien pour ne perdre aucune frappe.
    fn renew(&mut self, old: HHOOK) {
        self.age += 1;
        if self.age < RENEW_TICKS || STATE.load(Relaxed) != IDLE {
            return;
        }
        self.age = 0;
        if let Some(new) = install(WH_KEYBOARD_LL, Some(keyboard_proc)) {
            self.keyboard = Some(new);
            unhook(old);
        }
    }

    fn watch_mouse(&mut self, on: bool) {
        let on = on && self.keyboard.is_some() && STATE.load(Relaxed) == ALONE;
        match self.mouse {
            None if on => self.mouse = install(WH_MOUSE_LL, Some(mouse_proc)),
            Some(hook) if !on => {
                unhook(hook);
                self.mouse = None;
            }
            _ => {}
        }
    }

    /// Oublie l'appui en cours sur Win.
    fn forget(&mut self) {
        STATE.store(IDLE, Relaxed);
        HELD.store(0, Relaxed);
        self.watch_mouse(false);
    }

    fn set_timer(&mut self, on: bool) {
        unsafe {
            if on && self.timer == 0 {
                self.timer = SetTimer(None, 0, 1000, None);
            } else if !on && self.timer != 0 {
                let _ = KillTimer(None, self.timer);
                self.timer = 0;
            }
        }
    }
}

fn install(kind: WINDOWS_HOOK_ID, proc: HOOKPROC) -> Option<HHOOK> {
    unsafe {
        let module = GetModuleHandleW(None).ok()?;
        SetWindowsHookExW(kind, proc, Some(module.into()), 0).ok()
    }
}

fn unhook(hook: HHOOK) {
    unsafe {
        let _ = UnhookWindowsHookEx(hook);
    }
}

fn post(msg: u32, wparam: usize) {
    let thread = HOOK_THREAD.load(Relaxed);
    if thread != 0 {
        unsafe {
            let _ = PostThreadMessageW(thread, msg, WPARAM(wparam), LPARAM(0));
        }
    }
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && lparam.0 != 0 && on_key(&*(lparam.0 as *const KBDLLHOOKSTRUCT)) {
        return LRESULT(1);
    }
    CallNextHookEx(None, code, wparam, lparam)
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let press = matches!(
        wparam.0 as u32,
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN | WM_MOUSEWHEEL | WM_MOUSEHWHEEL
    );
    if code == HC_ACTION as i32 && press && STATE.compare_exchange(ALONE, MASK, Relaxed, Relaxed).is_ok() {
        post(MSG_MOUSE, 0);
    }
    CallNextHookEx(None, code, wparam, lparam)
}

/// Bit d'une touche de 0 à Z dans `EATEN`.
fn eaten_bit(vk: u32) -> Option<u64> {
    (0x30..=0x5A).contains(&vk).then(|| 1u64 << (vk - 0x30))
}

/// Raccourci Win+touche repris par maxbar.
fn win_action(vk: u32) -> Option<u8> {
    match VIRTUAL_KEY(vk as u16) {
        VK_S => Some(SEARCH),
        VK_A => Some(QUICK),
        VK_N => Some(DRAWER),
        VK_V => Some(CLIP),
        VK_B => Some(TRAY),
        _ if (0x31..=0x39).contains(&vk) => Some(DOCK + (vk - 0x31) as u8),
        _ => None,
    }
}

/// Touches volume et musique : traitées par maxbar (sans le bandeau de Windows). Vrai pour avaler la frappe.
fn media_key(vk: u32, up: bool) -> bool {
    let key = VIRTUAL_KEY(vk as u16);
    let known = matches!(
        key,
        VK_VOLUME_UP | VK_VOLUME_DOWN | VK_VOLUME_MUTE | VK_MEDIA_PLAY_PAUSE | VK_MEDIA_NEXT_TRACK | VK_MEDIA_PREV_TRACK
    );
    if !known || up {
        return known;
    }
    match key {
        VK_VOLUME_UP => {
            VOL_STEPS.fetch_add(1, Relaxed);
        }
        VK_VOLUME_DOWN => {
            VOL_STEPS.fetch_sub(1, Relaxed);
        }
        VK_VOLUME_MUTE => {
            MUTES.fetch_add(1, Relaxed);
        }
        VK_MEDIA_PLAY_PAUSE => {
            MEDIA.fetch_or(M_TOGGLE, Relaxed);
        }
        VK_MEDIA_NEXT_TRACK => {
            MEDIA.fetch_or(M_NEXT, Relaxed);
        }
        _ => {
            MEDIA.fetch_or(M_PREV, Relaxed);
        }
    }
    wake();
    true
}

/// Décide du sort d'une frappe : vrai pour l'avaler. Appelé dans le callback : rien qui bloque ou alloue.
fn on_key(k: &KBDLLHOOKSTRUCT) -> bool {
    let (vk, up) = (k.vkCode, k.flags.contains(LLKHF_UP));
    if k.dwExtraInfo == TAG {
        return false;
    }
    let bit = eaten_bit(vk);
    if let (Some(bit), true) = (bit, up) {
        // Relâchement d'une touche avalée à l'appui : avalé aussi.
        if EATEN.fetch_and(!bit, Relaxed) & bit != 0 {
            return true;
        }
    }
    if !ENABLED.load(Relaxed) || appbar::fullscreen_anywhere() {
        return false;
    }
    // Touches volume et musique : réelles ou injectées par le pilote du clavier.
    if media_key(vk, up) {
        return true;
    }
    if up && vk == VK_CAPITAL.0 as u32 {
        CAPS.store(true, Relaxed);
        wake();
    }
    // Une frappe injectée par un autre logiciel compte comme une touche intermédiaire, comme pour Windows ;
    // une touche Win injectée (sys::press, remappeur, clavier visuel) garde son comportement natif.
    let physical = !k.flags.contains(LLKHF_INJECTED);
    let state = STATE.load(Relaxed);

    if let (Some(bit), Some(action), true, false) = (bit, win_action(vk), physical, up) {
        if EATEN.load(Relaxed) & bit != 0 {
            return true; // répétition automatique d'une touche avalée
        }
        // Avec Maj, Ctrl ou Alt, ce n'est plus le même raccourci (Win+Maj+S : capture d'écran). Touche déjà
        // enfoncée (état d'avant cette frappe) : répétition d'un appui antérieur à Win, que l'appli a reçu ;
        // avaler son relâchement la laisserait enfoncée.
        if state != IDLE && win_down() && !modifiers_down() && !is_down(VIRTUAL_KEY(vk as u16)) {
            EATEN.fetch_or(bit, Relaxed);
            enter(CHORD, state);
            mask_start_menu();
            request(action);
            return true;
        }
    }
    if physical && is_win(vk) {
        let held = HELD.load(Relaxed);
        if up {
            if vk == held {
                win_released(vk, state);
            }
        } else if state == IDLE {
            win_pressed(vk);
        } else if vk != held {
            enter(CHORD, state); // l'autre touche Win ; même touche = répétition automatique
        }
        return false;
    }
    if !up && (state == ALONE || state == MASK) {
        enter(CHORD, state);
    }
    false
}

fn win_pressed(vk: u32) {
    HELD.store(vk, Relaxed);
    // Ctrl, Maj ou Alt déjà tenue : raccourci du système (Ctrl+Win+D, touche Office...), laissé à Windows.
    if modifiers_down() {
        STATE.store(CHORD, Relaxed);
    } else {
        STATE.store(ALONE, Relaxed);
        post(MSG_MOUSE, 1);
    }
}

fn win_released(vk: u32, state: u8) {
    HELD.store(0, Relaxed);
    enter(IDLE, state);
    // L'état asynchrone n'est mis à jour qu'après les hooks : Win y paraît encore enfoncée, sauf si un hook
    // placé après le nôtre a avalé l'appui (bureau à distance, machine virtuelle). Il ne visait pas Windows.
    if !is_down(VIRTUAL_KEY(vk as u16)) {
        return;
    }
    if state == ALONE || state == MASK {
        mask_start_menu();
    }
    if state == ALONE {
        request(TOGGLE);
    }
}

fn enter(next: u8, prev: u8) {
    STATE.store(next, Relaxed);
    if prev == ALONE {
        post(MSG_MOUSE, 0);
    }
}

/// Glisse un appui factice avant le relâchement de Win, qui n'ouvre alors plus le menu Démarrer
/// (technique de PowerToys Keyboard Manager, licence MIT). Envoyé depuis le callback, il est traité avant
/// l'événement en cours ; SendInput rappelle notre hook au passage, d'où la signature TAG.
fn mask_start_menu() {
    let key = |flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: DUMMY, dwFlags: flags, dwExtraInfo: TAG, ..Default::default() } },
    };
    unsafe {
        SendInput(&[key(KEYBD_EVENT_FLAGS::default()), key(KEYEVENTF_KEYUP)], size_of::<INPUT>() as i32);
    }
}

fn request(mode: u8) {
    REQUEST.store(mode, Relaxed);
    wake();
}

fn wake() {
    if let Some(worker) = WORKER.get() {
        worker.unpark();
    }
}

fn is_win(vk: u32) -> bool {
    vk == VK_LWIN.0 as u32 || vk == VK_RWIN.0 as u32
}

/// État asynchrone du clavier : lecture rapide et sans verrou, juste même si des frappes nous ont échappé.
fn is_down(vk: VIRTUAL_KEY) -> bool {
    unsafe { GetAsyncKeyState(vk.0 as i32) < 0 }
}

fn win_down() -> bool {
    is_down(VK_LWIN) || is_down(VK_RWIN)
}

fn modifiers_down() -> bool {
    is_down(VK_SHIFT) || is_down(VK_CONTROL) || is_down(VK_MENU)
}
