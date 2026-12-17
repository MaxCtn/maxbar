//! Touche Windows : ouvre le lanceur de maxbar à la place du menu Démarrer.
//!
//! Un hook clavier bas niveau suit la touche Win. Relâchée sans qu'aucune autre touche ni aucun clic ne soit
//! survenu entre-temps, elle ouvre (ou referme) le lanceur. Les raccourcis dont maxbar a l'équivalent ouvrent
//! maxbar et pas l'ancienne interface : Win+S/Q (recherche), Win+R (exécuter), Win+X (menu système), Win+A
//! (paramètres rapides), Win+N et Win+Maj+V (notifications), Win+W et Win+Alt+D (volet agenda et météo), Win+V
//! (presse-papiers), Win+Ctrl+V (son), Win+B (icônes cachées), Win+P (projeter), Win+T (dock au clavier),
//! Win+Espace (clavier suivant), Win+1…9 (apps du dock ; avec Maj : nouvelle fenêtre, Ctrl : fenêtre
//! suivante, Alt : menu de l'app) et Ctrl+Échap (lanceur). Ceux qui n'ont pas d'équivalent s'ouvrent au moins
//! sur l'écran où l'on travaille, pas sur l'écran principal : Win+K (volet Caster de Windows, déplacé), Win+I
//! et Win+U (Paramètres, agrandis), Win+E (Explorateur). Les touches volume et musique sont traitées par
//! maxbar : plus de bandeau de volume Windows. Toutes les autres combinaisons passent intactes. Pour que
//! Windows n'ouvre pas son propre menu, une frappe factice est glissée juste avant le relâchement : il croit
//! alors à une combinaison.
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
    KEYEVENTF_KEYUP, MOUSEINPUT, VIRTUAL_KEY, VK_A, VK_B, VK_CONTROL, VK_D, VK_ESCAPE, VK_LWIN,
    VK_E, VK_I, VK_K, VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK, VK_MENU, VK_N, VK_P, VK_Q, VK_R,
    VK_RWIN, VK_S, VK_U,
    VK_SHIFT, VK_SPACE, VK_T, VK_V, VK_VOLUME_DOWN, VK_VOLUME_MUTE, VK_VOLUME_UP, VK_W, VK_X,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetForegroundWindow, GetMessageW, IsIconic, IsWindow, KillTimer, PeekMessageW, PostThreadMessageW,
    SetForegroundWindow, SetTimer, SetWindowsHookExW, UnhookWindowsHookEx, HC_ACTION, HHOOK, HOOKPROC, KBDLLHOOKSTRUCT,
    LLKHF_INJECTED, LLKHF_UP, MSG, PM_NOREMOVE, WH_KEYBOARD_LL, WH_MOUSE_LL, WINDOWS_HOOK_ID, WM_APP, WM_LBUTTONDOWN,
    WM_MBUTTONDOWN, WM_MOUSEHWHEEL, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_TIMER, WM_USER, WM_XBUTTONDOWN,
};

use crate::{appbar, audio, keyboard, media, shellui, sys, tasks};

/// Signature de nos propres frappes injectées (dwExtraInfo) : le hook les laisse passer sans les compter.
pub(crate) const TAG: usize = 0x6D61_7862;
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
const RUN: u8 = 7;
const SYSMENU: u8 = 8;
const PROJECT: u8 = 9;
/// Win+1 à Win+9 : `DOCK + n - 1` ; avec Maj (nouvelle fenêtre), Ctrl (fenêtre suivante), Alt (menu de l'app).
const DOCK: u8 = 10;
const DOCK_NEW: u8 = 20;
const DOCK_NEXT: u8 = 30;
const DOCK_MENU: u8 = 40;
const DOCK_END: u8 = 50;
const AGENDA: u8 = 50;
const DOCK_NAV: u8 = 51;
const SOUND: u8 = 52;
const LANG_NEXT: u8 = 53;
const LANG_PREV: u8 = 54;
const CAST: u8 = 55;
const SETTINGS: u8 = 56;
const EXPLORER: u8 = 57;
const ACCESS: u8 = 58;
/// Win+flèche : une fenêtre a pu changer d'écran (Win+Maj+flèche) sans qu'aucun événement ne le dise.
static ARROWS: AtomicBool = AtomicBool::new(false);

/// Touches de modification, en bits pour `win_action`.
const CTRL: u8 = 1;
const SHIFT: u8 = 2;
const ALT: u8 = 4;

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
        if ARROWS.swap(false, Relaxed) {
            thread::spawn(|| {
                thread::sleep(std::time::Duration::from_millis(350));
                tasks::poke();
            });
        }
        let request = REQUEST.swap(0, Relaxed);
        if request == 0 || appbar::fullscreen_anywhere() {
            continue;
        }
        // Raccourcis sans équivalent dans maxbar : ce qu'ils ouvrent arrive sur l'écran où se trouve la souris.
        if matches!(request, CAST | SETTINGS | EXPLORER | ACCESS) {
            let Some((_, bar)) = appbar::launcher_bar() else { continue };
            if request == CAST {
                // Win encore tenue : Windows la voit déjà, seul K est rejoué.
                let keys: &'static [VIRTUAL_KEY] = if win_down() { &[VK_K] } else { &[VK_LWIN, VK_K] };
                shellui::open_on(keys, bar);
            } else {
                // Premier plan pris d'abord : la fenêtre ouverte peut ainsi passer devant.
                bring_to_front(bar);
                tasks::follow(bar, request != EXPLORER);
                sys::open(match request {
                    SETTINGS => "ms-settings:",
                    ACCESS => "ms-settings:easeofaccess",
                    _ => "explorer.exe",
                });
            }
            continue;
        }
        // Win+Espace : disposition suivante de la fenêtre active, sans lui prendre le focus (l'îlot l'annonce).
        if request == LANG_NEXT || request == LANG_PREV {
            if keyboard::cycle(if request == LANG_NEXT { 1 } else { -1 }) <= 1 {
                if let Some((label, _)) = appbar::launcher_bar() {
                    let _ = app.emit("hotkey", serde_json::json!({ "action": "lang-single", "label": label }));
                }
            }
            continue;
        }
        // Win(+Maj, Ctrl ou Alt)+chiffre : le dock de la barre principale, dans l'ordre affiché (comme Windows).
        if (DOCK..DOCK_END).contains(&request) {
            let label = appbar::shown_labels().into_iter().min_by_key(|l| l != appbar::MAIN);
            if let Some(label) = label {
                let (mode, base) = match request {
                    r if r >= DOCK_MENU => ("menu", DOCK_MENU),
                    r if r >= DOCK_NEXT => ("next", DOCK_NEXT),
                    r if r >= DOCK_NEW => ("new", DOCK_NEW),
                    _ => ("open", DOCK),
                };
                // Le menu de l'app se parcourt au clavier : la barre prend le focus.
                if mode == "menu" {
                    if let Some((bar, _)) = appbar::bar_window(&label) {
                        bring_to_front(bar);
                    }
                }
                let index = request - base;
                let payload = serde_json::json!({ "action": "dock", "mode": mode, "index": index, "label": label });
                let _ = app.emit("hotkey", payload);
            }
            continue;
        }
        // Le lanceur et les panneaux s'ouvrent dans la barre de l'écran où se trouve la souris.
        let Some((label, bar)) = appbar::launcher_bar() else { continue };
        bring_to_front(bar);
        let action = match request {
            TOGGLE => "toggle",
            SEARCH => "search",
            RUN => "run",
            QUICK => "quick",
            DRAWER => "drawer",
            AGENDA => "agenda",
            CLIP => "clip",
            TRAY => "tray",
            SYSMENU => "sysmenu",
            PROJECT => "project",
            DOCK_NAV => "docknav",
            SOUND => "sound",
            _ => continue,
        };
        if matches!(request, TOGGLE | SEARCH | RUN) {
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
/// Bit de `EATEN` d'une touche qu'on peut avaler : 0 à Z, Espace, Échap.
fn eaten_bit(vk: u32) -> Option<u64> {
    match vk {
        0x30..=0x5A => Some(1u64 << (vk - 0x30)),
        0x20 => Some(1 << 43),
        0x1B => Some(1 << 44),
        _ => None,
    }
}

/// Ctrl, Maj et Alt tenues, en bits.
fn mods() -> u8 {
    (is_down(VK_CONTROL) as u8 * CTRL) | (is_down(VK_SHIFT) as u8 * SHIFT) | (is_down(VK_MENU) as u8 * ALT)
}

/// Raccourci Win(+Ctrl, Maj ou Alt)+touche repris par maxbar. Les autres (Win+Maj+S, Win+Ctrl+D, Win+L,
/// Win+flèches...) restent à Windows.
fn win_action(vk: u32, mods: u8) -> Option<u8> {
    if (0x31..=0x39).contains(&vk) {
        let n = (vk - 0x31) as u8;
        return match mods {
            0 => Some(DOCK + n),
            SHIFT => Some(DOCK_NEW + n),
            CTRL => Some(DOCK_NEXT + n),
            ALT => Some(DOCK_MENU + n),
            _ => None, // Ctrl+Maj (en administrateur) : laissé à Windows
        };
    }
    match (VIRTUAL_KEY(vk as u16), mods) {
        (VK_S | VK_Q, 0) => Some(SEARCH),
        (VK_R, 0) => Some(RUN),
        (VK_X, 0) => Some(SYSMENU),
        (VK_A, 0) => Some(QUICK),
        (VK_N, 0) | (VK_V, SHIFT) => Some(DRAWER),
        (VK_W, 0) | (VK_D, ALT) => Some(AGENDA),
        (VK_V, 0) => Some(CLIP),
        (VK_V, CTRL) => Some(SOUND),
        (VK_B, 0) => Some(TRAY),
        (VK_P, 0) => Some(PROJECT),
        (VK_T, 0) => Some(DOCK_NAV),
        (VK_SPACE, 0) => Some(LANG_NEXT),
        (VK_SPACE, SHIFT) => Some(LANG_PREV),
        (VK_K, 0) => Some(CAST),
        (VK_I, 0) => Some(SETTINGS),
        (VK_E, 0) => Some(EXPLORER),
        (VK_U, 0) => Some(ACCESS),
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
    if physical && !up && (0x25..=0x28).contains(&vk) && win_down() {
        ARROWS.store(true, Relaxed);
        wake();
    }

    if let (Some(bit), true, false) = (bit, physical, up) {
        if EATEN.load(Relaxed) & bit != 0 {
            return true; // répétition automatique d'une touche avalée
        }
        // Ctrl+Échap : le menu Démarrer de Windows, remplacé par le lanceur (Ctrl+Maj+Échap reste à Windows).
        if vk == VK_ESCAPE.0 as u32 && state == IDLE && !win_down() && mods() == CTRL {
            EATEN.fetch_or(bit, Relaxed);
            request(TOGGLE);
            return true;
        }
        // Ctrl, Maj ou Alt changent le raccourci (Win+Maj+S : capture d'écran, laissée à Windows). Touche déjà
        // enfoncée (état d'avant cette frappe) : répétition d'un appui antérieur à Win, que l'appli a reçu ;
        // avaler son relâchement la laisserait enfoncée.
        if state != IDLE && win_down() && !is_down(VIRTUAL_KEY(vk as u16)) {
            if let Some(action) = win_action(vk, mods()) {
                EATEN.fetch_or(bit, Relaxed);
                enter(CHORD, state);
                mask_start_menu();
                request(action);
                return true;
            }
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
