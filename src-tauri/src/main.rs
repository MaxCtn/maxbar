#![windows_subsystem = "windows"]

mod appbar;
mod audio;
mod claude;
mod clipboard;
mod config;
mod icons;
mod keyboard;
mod launcher;
mod media;
mod minrect;
mod network;
mod pins;
mod quick;
mod stats;
mod shellui;
mod sys;
mod tasks;
mod notifs;
mod teams;
mod thumbs;
mod tray;
mod watchdog;
mod weather;
mod winkey;

use std::sync::Mutex;

use config::Config;
use serde_json::{Map, Value};
use tauri::menu::{CheckMenuItem, IsMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Emitter, Manager, WebviewWindow, Wry};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VIRTUAL_KEY, VK_CONTROL, VK_D, VK_ESCAPE, VK_LWIN, VK_N, VK_SHIFT, VK_X,
};

/// Dernier état publié par chaque source, pour que l'interface démarre avec des données.
#[derive(Default)]
pub struct Store(Mutex<Map<String, Value>>);

pub struct ConfigState(pub Mutex<Config>);

struct TrayItems {
    top: CheckMenuItem<Wry>,
    bottom: CheckMenuItem<Wry>,
    hide_taskbar: CheckMenuItem<Wry>,
    remove_taskbar: CheckMenuItem<Wry>,
    win_key: CheckMenuItem<Wry>,
    autostart: CheckMenuItem<Wry>,
}

/// Publie un état vers l'interface, seulement s'il a changé.
pub fn publish<T: serde::Serialize>(app: &AppHandle, topic: &str, payload: &T) {
    let Ok(value) = serde_json::to_value(payload) else { return };
    if let Some(store) = app.try_state::<Store>() {
        let mut map = store.0.lock().unwrap();
        if map.get(topic) == Some(&value) {
            return;
        }
        map.insert(topic.to_string(), value.clone());
    }
    let _ = app.emit(topic, value);
}

fn current_config(app: &AppHandle) -> Config {
    app.state::<ConfigState>().0.lock().unwrap().clone()
}

// ------------------------------------------------------------------ commandes

#[tauri::command]
fn snapshot(store: tauri::State<Store>) -> Map<String, Value> {
    store.0.lock().unwrap().clone()
}

#[tauri::command]
fn activate(hwnd: isize) {
    tasks::activate(hwnd);
}

/// Clic sur une app ouverte sur un autre écran : sa fenêtre vient sur l'écran de la barre cliquée.
#[tauri::command]
fn bring_here(window: WebviewWindow, hwnd: isize) {
    match appbar::bar_window(window.label()) {
        Some((bar, _)) => tasks::bring_to(hwnd, bar),
        None => tasks::activate(hwnd),
    }
}

/// Ferme une fenêtre (bouton × d'un aperçu du dock).
#[tauri::command]
fn close_window(hwnd: isize) {
    tasks::close(hwnd);
}

/// Aperçus en direct des fenêtres survolées dans le dock, aux emplacements donnés par la page.
#[tauri::command]
fn thumbs_show(window: WebviewWindow, slots: Vec<thumbs::Slot>) -> Vec<thumbs::Shown> {
    thumbs::show(window.label(), slots)
}

#[tauri::command]
fn thumbs_hide(window: WebviewWindow) {
    thumbs::hide(window.label());
}

#[tauri::command]
fn launch(window: WebviewWindow, path: String) {
    if !path.is_empty() {
        follow(&window, &path);
        sys::open(&path);
    }
}

/// Ce qu'on ouvre depuis une barre s'ouvre sur son écran.
pub fn follow(window: &WebviewWindow, target: &str) {
    if let Some((bar, _)) = appbar::bar_window(window.label()) {
        let t = target.trim_start_matches(|c: char| c == '"' || c.is_whitespace()).to_ascii_lowercase();
        tasks::follow(bar, t.starts_with("ms-settings:"));
    }
}

#[tauri::command]
fn media_control(action: String) {
    media::control(&action);
}

/// Zones visibles et cliquables en plus de la barre (îlot, panneaux, volet), pour la barre qui appelle.
#[tauri::command]
fn set_shapes(window: WebviewWindow, shapes: Vec<appbar::Shape>) {
    appbar::set_shapes(window.label(), shapes);
}

/// Position des boutons d'apps : point de départ de l'animation de réduction des fenêtres.
#[tauri::command]
fn set_dock_rects(window: WebviewWindow, buttons: Vec<minrect::Button>) {
    minrect::set_buttons(window.label(), buttons);
}

#[tauri::command]
fn tray_click(id: String, button: String) {
    tray::click(&id, &button);
}

#[tauri::command]
fn volume(action: String, value: Option<f32>) {
    match action.as_str() {
        "set" => audio::send(audio::Action::Set(value.unwrap_or(0.0))),
        "step" => audio::send(audio::Action::Step(value.unwrap_or(0.0))),
        "mute" => audio::send(audio::Action::ToggleMute),
        _ => {}
    }
}

#[tauri::command]
async fn audio_mixer() -> audio::Mixer {
    audio::mixer()
}

#[tauri::command]
async fn audio_output(id: String) {
    audio::set_output(id);
}

#[tauri::command]
async fn app_volume(key: String, level: Option<f32>, mute: Option<bool>) {
    audio::set_app(key, level, mute.unwrap_or(false));
}

/// Villes qui correspondent à une recherche, pour le panneau météo.
#[tauri::command]
async fn weather_search(query: String) -> Vec<Value> {
    tauri::async_runtime::spawn_blocking(move || weather::search(&query)).await.unwrap_or_default()
}

/// Ville choisie dans le panneau météo, pour le réseau actuel (`null` : position automatique).
#[tauri::command]
fn weather_choose(app: AppHandle, place: Option<config::Place>) {
    update_config(&app, |c| weather::choose(c, place));
}

/// Notifications : passer par l'îlot (bannières Windows coupées) et « ne pas déranger ».
#[tauri::command]
fn notif_settings(app: AppHandle, island: Option<bool>, quiet: Option<bool>) {
    update_config(&app, |c| {
        if let Some(on) = island {
            c.island_notifications = on;
            notifs::island_changed(on);
        }
        if let Some(q) = quiet {
            c.quiet = q;
        }
    });
}

/// Son de fin de minuteur : celui des rappels de Windows (réglable dans les sons du système).
#[tauri::command]
fn chime() {
    use windows::Win32::Media::Audio::{PlaySoundW, SND_ALIAS, SND_ASYNC, SND_NODEFAULT};
    unsafe {
        if !PlaySoundW(windows::core::w!("Notification.Reminder"), None, SND_ALIAS | SND_ASYNC | SND_NODEFAULT).as_bool() {
            let _ = PlaySoundW(windows::core::w!("SystemNotification"), None, SND_ALIAS | SND_ASYNC);
        }
    }
}

/// Minuteur partagé par les barres de tous les écrans (sujet `timer`). `seconds` = 0 l'arrête.
static TIMER_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[tauri::command]
fn timer_set(app: AppHandle, seconds: f64, label: Option<String>) {
    if seconds <= 0.0 {
        publish(&app, "timer", &Value::Null);
        return;
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as f64).unwrap_or(0.0);
    let id = TIMER_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    publish(&app, "timer", &serde_json::json!({
        "id": id, "total": seconds * 1000.0, "ends_at": now + seconds * 1000.0, "label": label.unwrap_or_default()
    }));
}

/// Pause ou reprise : le temps restant est gardé (`left`), ou une nouvelle fin calculée.
#[tauri::command]
fn timer_pause(app: AppHandle, paused: bool, left: f64) {
    let Some(mut t) = app.try_state::<Store>().and_then(|s| s.0.lock().unwrap().get("timer").cloned()) else { return };
    if !t.is_object() {
        return;
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as f64).unwrap_or(0.0);
    if paused {
        t["left"] = serde_json::json!(left);
        t["ends_at"] = Value::Null;
    } else {
        t["ends_at"] = serde_json::json!(now + left);
        t["left"] = Value::Null;
    }
    publish(&app, "timer", &t);
}

/// Rangement de la barre : éléments affichés (dans l'ordre) et éléments masqués.
#[tauri::command]
fn set_layout(app: AppHandle, bar: Vec<String>, hidden: Vec<String>) {
    update_config(&app, |c| {
        c.bar_items = bar;
        c.hidden_items = hidden;
    });
}

#[tauri::command]
fn keyboard_layout(id: isize) {
    keyboard::select(id);
}

/// Raccourcis du shell Windows sans équivalent maxbar (menu système, notifications, bureau...).
/// Les touches injectées échappent au hook de `winkey` et gardent leur comportement natif.
#[tauri::command]
fn shortcut(window: WebviewWindow, name: String) {
    if matches!(name.as_str(), "settings" | "sound" | "mixer" | "keyboard" | "taskmgr") {
        follow(&window, if name == "taskmgr" { "" } else { "ms-settings:" });
    }
    // Centre de notifications de Windows : sur l'écran de la barre d'où on l'ouvre.
    if name == "notifications" {
        if let Some((bar, _)) = appbar::bar_window(window.label()) {
            return shellui::open_on(&[VK_LWIN, VK_N], bar);
        }
    }
    let keys: &[VIRTUAL_KEY] = match name.as_str() {
        "power" => &[VK_LWIN, VK_X],
        "notifications" => &[VK_LWIN, VK_N],
        "desktop" => &[VK_LWIN, VK_D],
        "taskmgr" => &[VK_CONTROL, VK_SHIFT, VK_ESCAPE],
        "settings" => return sys::open("ms-settings:"),
        "sound" => return sys::open("ms-settings:sound"),
        "mixer" => return sys::open("ms-settings:apps-volume"),
        "keyboard" => return sys::open("ms-settings:keyboard"),
        _ => return,
    };
    sys::press(keys);
}

#[tauri::command]
fn toggle_pin(app: AppHandle, path: String) {
    update_config(&app, |c| {
        let before = c.pinned.len();
        c.pinned.retain(|p| !p.eq_ignore_ascii_case(&path));
        if c.pinned.len() == before {
            c.pinned.push(path);
        }
    });
}

/// Menu d'une app du dock : réduire une fenêtre, ou la rouvrir devant.
#[tauri::command]
fn window_show(hwnd: isize, minimize: bool) {
    tasks::show(hwnd, minimize);
}

/// Menu d'une app du dock : « Forcer l'arrêt ».
#[tauri::command]
async fn kill_app(hwnds: Vec<isize>) -> Result<(), String> {
    tasks::kill(&hwnds)
}

/// Ce que le menu d'une app montre en plus : son volume, si elle a du son, et si on peut forcer son arrêt.
#[tauri::command]
async fn app_extra(hwnds: Vec<isize>) -> Value {
    let pids: Vec<u32> = hwnds.iter().map(|&h| tasks::pid_of(h)).filter(|&p| p != 0).collect();
    let mut exes: Vec<String> = pids.iter().map(|&p| tasks::exe_path(p).to_lowercase()).collect();
    exes.retain(|e| !e.is_empty());
    let killable = !pids.is_empty() && pids.iter().all(|&p| tasks::killable(p));
    let audio = if exes.is_empty() { None } else { audio::app_level(exes) };
    serde_json::json!({
        "killable": killable,
        "audio": audio.map(|(key, level, muted)| serde_json::json!({ "key": key, "level": level, "muted": muted })),
    })
}

/// Win+R : exécute une commande comme la boîte « Exécuter ».
#[tauri::command]
async fn run_command(window: WebviewWindow, cmd: String) -> Result<(), String> {
    follow(&window, &cmd);
    tauri::async_runtime::spawn_blocking(move || sys::run(&cmd)).await.map_err(|e| e.to_string())?
}

/// Win+P : disposition actuelle des écrans.
#[tauri::command]
fn display_mode() -> Option<&'static str> {
    sys::display_mode()
}

#[tauri::command]
async fn set_display_mode(mode: String) -> Result<(), String> {
    sys::set_display_mode(&mode)
}

// ---------------------------------------------------------------------- menus

fn apply_config(app: &AppHandle, cfg: Config) {
    *app.state::<ConfigState>().0.lock().unwrap() = cfg.clone();
    appbar::configure(cfg.bottom(), cfg.height);
    if cfg.hide_windows_taskbar != appbar::taskbar_hidden() {
        appbar::set_taskbar_hidden(cfg.hide_windows_taskbar);
    }
    winkey::set_enabled(cfg.win_key);
    publish(app, "config", &cfg);
    sync_tray(app);
    tasks::poke();
    weather::poke();
}

fn update_config(app: &AppHandle, change: impl FnOnce(&mut Config)) {
    let mut cfg = current_config(app);
    change(&mut cfg);
    config::save(&cfg);
    apply_config(app, cfg);
}

fn sync_tray(app: &AppHandle) {
    let Some(t) = app.try_state::<TrayItems>() else { return };
    let cfg = current_config(app);
    let _ = t.top.set_checked(!cfg.bottom());
    let _ = t.bottom.set_checked(cfg.bottom());
    let _ = t.hide_taskbar.set_checked(appbar::taskbar_autohide());
    let _ = t.remove_taskbar.set_checked(appbar::taskbar_hidden());
    let _ = t.win_key.set_checked(cfg.win_key);
    let _ = t.autostart.set_checked(sys::autostart_enabled());
}

fn on_menu(app: &AppHandle, id: &str) {
    match id {
        "quit" => {
            minrect::stop();
            notifs::restore_banners();
            appbar::remove();
            app.exit(0);
        }
        "config" => sys::open(&config::path().to_string_lossy()),
        "reload" => apply_config(app, config::load()),
        "edge-top" | "edge-bottom" => {
            update_config(app, |c| c.edge = if id == "edge-top" { "top" } else { "bottom" }.into())
        }
        "hide-taskbar" => {
            appbar::set_taskbar_autohide(!appbar::taskbar_autohide());
            sync_tray(app);
        }
        "remove-taskbar" => update_config(app, |c| c.hide_windows_taskbar = !c.hide_windows_taskbar),
        "win-key" => update_config(app, |c| c.win_key = !c.win_key),
        "import-pins" => update_config(app, |c| c.pinned = pins::merge(&c.pinned)),
        "autostart" => {
            sys::set_autostart(!sys::autostart_enabled());
            sync_tray(app);
        }
        _ => {}
    }
}

fn build_tray(app: &tauri::App) -> tauri::Result<()> {
    let cfg = current_config(app.handle());
    let top = CheckMenuItem::with_id(app, "edge-top", "Barre en haut de l'écran", true, !cfg.bottom(), None::<&str>)?;
    let bottom =
        CheckMenuItem::with_id(app, "edge-bottom", "Barre en bas de l'écran", true, cfg.bottom(), None::<&str>)?;
    let hide_taskbar = CheckMenuItem::with_id(
        app,
        "hide-taskbar",
        "Masquer automatiquement la barre des tâches Windows",
        true,
        appbar::taskbar_autohide(),
        None::<&str>,
    )?;
    let remove_taskbar = CheckMenuItem::with_id(
        app,
        "remove-taskbar",
        "Cacher complètement la barre des tâches Windows",
        true,
        cfg.hide_windows_taskbar,
        None::<&str>,
    )?;
    let win_key = CheckMenuItem::with_id(
        app,
        "win-key",
        "Touche Windows : ouvrir le lanceur maxbar",
        true,
        cfg.win_key,
        None::<&str>,
    )?;
    let import = MenuItem::with_id(app, "import-pins", "Réimporter les épingles de Windows", true, None::<&str>)?;
    let autostart = CheckMenuItem::with_id(
        app,
        "autostart",
        "Lancer au démarrage de Windows",
        true,
        sys::autostart_enabled(),
        None::<&str>,
    )?;
    let edit = MenuItem::with_id(app, "config", "Modifier la configuration…", true, None::<&str>)?;
    let reload = MenuItem::with_id(app, "reload", "Recharger la configuration", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quitter maxbar", true, None::<&str>)?;
    let (s1, s2, s3) =
        (PredefinedMenuItem::separator(app)?, PredefinedMenuItem::separator(app)?, PredefinedMenuItem::separator(app)?);
    let items: [&dyn IsMenuItem<Wry>; 13] = [
        &top,
        &bottom,
        &s1,
        &hide_taskbar,
        &remove_taskbar,
        &win_key,
        &import,
        &autostart,
        &s2,
        &edit,
        &reload,
        &s3,
        &quit,
    ];
    let menu = Menu::with_items(app, &items)?;

    let mut tray = TrayIconBuilder::with_id("maxbar").tooltip("maxbar").menu(&menu).show_menu_on_left_click(true);
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    app.manage(TrayItems { top, bottom, hide_taskbar, remove_taskbar, win_key, autostart });
    Ok(())
}

/// Demande à WebView2 de garder une empreinte mémoire minimale (caches réduits) et note son process
/// principal pour le chien de garde.
fn setup_webview(win: &WebviewWindow) {
    use webview2_com::Microsoft::Web::WebView2::Win32::{ICoreWebView2_19, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW};
    use windows::core::Interface;
    let _ = win.with_webview(|wv| unsafe {
        if let Ok(core) = wv.controller().CoreWebView2() {
            let mut pid = 0u32;
            if core.BrowserProcessId(&mut pid).is_ok() {
                watchdog::set_browser_pid(pid);
            }
            if let Ok(core19) = core.cast::<ICoreWebView2_19>() {
                let _ = core19.SetMemoryUsageTargetLevel(COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW);
            }
        }
    });
}

fn main() {
    // Relancée par le chien de garde : l'instance figée met quelques secondes à sortir.
    let relaunched = std::env::args().any(|a| a == watchdog::RELAUNCH_ARG);
    let wait = std::time::Duration::from_secs(if relaunched { 20 } else { 0 });
    if !sys::single_instance(wait) {
        return;
    }
    // Pas de priorité haute pour une relance : un jeu tourne peut-être.
    if !relaunched {
        sys::boost_startup();
    }
    // Raccourcis et éléments du shell (import des épingles) : COM requis avant de lire la configuration.
    unsafe {
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    // Ne jamais laisser une bande d'écran réservée (ni la barre Windows cachée) si l'app plante.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        appbar::remove();
        default_hook(info);
    }));

    let cfg = config::load();
    tauri::Builder::default()
        .manage(Store::default())
        .manage(ConfigState(Mutex::new(cfg.clone())))
        .invoke_handler(tauri::generate_handler![
            snapshot,
            activate,
            close_window,
            bring_here,
            thumbs_show,
            thumbs_hide,
            launch,
            media_control,
            set_shapes,
            set_dock_rects,
            tray_click,
            volume,
            audio_mixer,
            audio_output,
            app_volume,
            keyboard_layout,
            weather_search,
            weather_choose,
            set_layout,
            teams::call_shown,
            teams::call_action,
            notifs::notif_open,
            notifs::notif_action,
            notifs::notif_dismiss,
            notif_settings,
            timer_set,
            timer_pause,
            chime,
            shortcut,
            toggle_pin,
            window_show,
            kill_app,
            app_extra,
            run_command,
            display_mode,
            set_display_mode,
            stats::stats_detail,
            launcher::launcher_apps,
            launcher::launcher_refresh,
            launcher::launcher_launch,
            launcher::launcher_reveal,
            launcher::launcher_state,
            launcher::launcher_pin,
            launcher::launcher_recent,
            launcher::launcher_search_files,
            launcher::clipboard_set,
            launcher::power_action,
            clipboard::clip_copy,
            clipboard::clip_delete,
            clipboard::clip_clear,
            clipboard::clip_add,
            network::network_info,
            network::wifi_networks,
            network::wifi_connect,
            network::wifi_disconnect,
            quick::quick_radios,
            quick::quick_set_radio,
            quick::quick_monitors,
            quick::quick_set_brightness,
            quick::quick_power_plans,
            quick::quick_set_power_plan,
            quick::quick_shortcut,
            winkey::restore_focus,
            watchdog::heartbeat
        ])
        // Alt+F4 sur la barre ne doit pas la fermer : on quitte via l'icône de notification.
        .on_window_event(|_, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
            }
        })
        .setup(move |app| {
            let handle = app.handle().clone();
            publish(&handle, "config", &cfg);
            appbar::init(&handle, cfg.bottom(), cfg.height)?;
            if cfg.hide_windows_taskbar {
                appbar::set_taskbar_hidden(true);
            }
            build_tray(app)?;
            app.on_menu_event(|app, event| on_menu(app, event.id().as_ref()));
            let tray_handle = handle.clone();
            sys::init_autostart(move || {
                let app = tray_handle.clone();
                let _ = tray_handle.run_on_main_thread(move || sync_tray(&app));
            });
            tasks::start(handle.clone());
            minrect::start();
            media::start(handle.clone());
            stats::start(handle.clone());
            audio::start(handle.clone());
            keyboard::start(handle.clone());
            weather::start(handle.clone());
            launcher::start(handle.clone());
            clipboard::start(handle.clone());
            // Toujours démarré : le menu de l'icône peut activer la touche Windows en cours de route.
            winkey::set_enabled(cfg.win_key);
            winkey::start(handle.clone());
            if cfg.tray {
                tray::start(handle.clone());
            }
            teams::start(handle.clone());
            notifs::start(handle.clone());
            claude::start(handle);
            if let Some(win) = app.get_webview_window("bar") {
                setup_webview(&win);
            }
            watchdog::start(app.handle().clone());
            appbar::show();
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("maxbar : démarrage impossible")
        .run(|_, event| {
            if let tauri::RunEvent::Exit = event {
                minrect::stop();
                notifs::restore_banners();
                appbar::remove();
            }
        });
}
