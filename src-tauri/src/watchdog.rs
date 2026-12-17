//! Chien de garde de l'interface.
//!
//! WebView2 peut cesser de dessiner sans planter. Le 2026-12-05, au lancement d'un jeu (changement de mode
//! d'affichage), son process est parti en boucle (150 % d'un cœur, 1,1 Go de RAM) et la barre est restée
//! transparente pendant des heures, process maxbar vivant. L'interface envoie un battement toutes les 2 s
//! avec le nombre d'images dessinées. Si les battements ou les images s'arrêtent alors que la barre devrait
//! être visible et que quelqu'un utilise le PC, maxbar se relance. Chaque relance est notée dans
//! `%APPDATA%\maxbar\watchdog.log`.

use std::collections::HashMap;
use std::io::Write;
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tauri::{AppHandle, WebviewWindow};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::SystemInformation::{GetLocalTime, GetTickCount};
use windows::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

use crate::{appbar, tasks};

/// Argument d'une instance lancée par le chien de garde : elle attend la sortie de l'ancienne.
pub const RELAUNCH_ARG: &str = "--relance";

const TICK: Duration = Duration::from_secs(2);
/// Page figée ou plantée. Même cachée par Windows (écran verrouillé), une page bat au moins une fois par
/// minute, et la surveillance repart de zéro quand on revient au PC.
const NO_BEAT: Duration = Duration::from_secs(45);
/// La page se croit visible mais plus aucune image n'est dessinée : affichage mort.
const NO_FRAME: Duration = Duration::from_secs(20);
/// Sans clavier ni souris depuis ce délai, l'écran est peut-être éteint : on ne juge pas.
const IDLE_MS: u32 = 60_000;
/// Temps de démarrage d'une instance neuve ; évite aussi les relances en boucle.
const STARTUP: Duration = Duration::from_secs(60);

struct Beat {
    at: Instant,
    visible: bool,
    frames: u64,
    /// Dernier battement où le compteur d'images avait avancé.
    progress: Instant,
}

/// Dernier battement de chaque barre (étiquette de sa fenêtre).
static BEATS: Mutex<Option<HashMap<String, Beat>>> = Mutex::new(None);
static BROWSER_PID: AtomicU32 = AtomicU32::new(0);

/// Process principal de WebView2, à tuer avant la relance.
pub fn set_browser_pid(pid: u32) {
    BROWSER_PID.store(pid, Relaxed);
}

#[tauri::command]
pub fn heartbeat(window: WebviewWindow, visible: bool, frames: u64) {
    let now = Instant::now();
    let mut guard = BEATS.lock().unwrap();
    let beats = guard.get_or_insert_with(HashMap::new);
    let progress = match beats.get(window.label()) {
        Some(b) if b.frames == frames => b.progress,
        _ => now,
    };
    beats.insert(window.label().to_string(), Beat { at: now, visible, frames, progress });
}

pub fn start(app: AppHandle) {
    std::thread::spawn(move || {
        let started = Instant::now();
        let mut last_tick = started;
        // Début de la période surveillée en cours, par barre : barre affichée et PC utilisé.
        let mut watched: HashMap<String, Instant> = HashMap::new();
        let mut healed: HashMap<String, Instant> = HashMap::new();
        loop {
            std::thread::sleep(TICK);
            let now = Instant::now();
            // Retour de veille : le temps a sauté, on repart de zéro.
            let resumed = now - last_tick > TICK * 5;
            last_tick = now;
            let shown = appbar::shown_labels();
            if resumed || shown.is_empty() || !user_active() || now - started < STARTUP {
                watched.clear();
                continue;
            }
            // Une barre cachée (jeu sur son écran, écran débranché) n'est plus surveillée ; elle repart de
            // zéro quand elle revient.
            watched.retain(|label, _| shown.contains(label));
            for label in &shown {
                let since = *watched.entry(label.clone()).or_insert(now);
                let (quiet, frozen, visible) = {
                    let guard = BEATS.lock().unwrap();
                    let beat = guard.as_ref().and_then(|all| all.get(label));
                    (
                        now - beat.map_or(since, |b| b.at.max(since)),
                        now - beat.map_or(since, |b| b.progress.max(since)),
                        beat.is_some_and(|b| b.visible),
                    )
                };
                if quiet > NO_BEAT {
                    relaunch(&app, &format!("{label} : plus de battement de l'interface depuis {} s", quiet.as_secs()));
                }
                if visible && frozen > NO_FRAME {
                    relaunch(&app, &format!("{label} : plus aucune image dessinée depuis {} s", frozen.as_secs()));
                }
                // La page se croit cachée alors que la barre est affichée : on le lui redit (sans relancer,
                // Windows la cache aussi quand l'écran est verrouillé).
                if !visible
                    && now - since > Duration::from_secs(10)
                    && healed.get(label).is_none_or(|t| now - *t > Duration::from_secs(60))
                {
                    log(&format!("{label} : page cachée alors que la barre est affichée : visibilité réaffirmée"));
                    appbar::set_webview_visible(label, true);
                    healed.insert(label.clone(), now);
                }
            }
        }
    });
}

/// Quelqu'un utilise le PC : clavier ou souris touchés récemment (écran allumé), session déverrouillée
/// (écran verrouillé : aucune fenêtre au premier plan pour nous).
fn user_active() -> bool {
    let mut li = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    unsafe {
        GetLastInputInfo(&mut li).as_bool()
            && GetTickCount().wrapping_sub(li.dwTime) < IDLE_MS
            && !GetForegroundWindow().is_invalid()
    }
}

/// Relance maxbar : nouvelle instance (qui attend la sortie de celle-ci), puis sortie propre.
fn relaunch(app: &AppHandle, why: &str) -> ! {
    log(&format!("relance : {why}"));
    // Le process WebView2 figé garde le dossier de données : la nouvelle instance s'y rattacherait.
    kill_browser();
    match std::env::current_exe().and_then(|exe| Command::new(exe).arg(RELAUNCH_ARG).spawn()) {
        Ok(_) => {}
        Err(e) => log(&format!("relance impossible : {e}")),
    }
    app.exit(0);
    std::thread::sleep(Duration::from_secs(5));
    // Sortie normale bloquée : on rend quand même la bande réservée et la barre Windows.
    appbar::remove();
    std::process::exit(0);
}

fn kill_browser() {
    let pid = BROWSER_PID.load(Relaxed);
    // Le numéro a pu être réattribué à un autre process : on vérifie que c'est bien WebView2.
    if pid == 0 || !tasks::exe_path(pid).to_lowercase().ends_with("\\msedgewebview2.exe") {
        return;
    }
    unsafe {
        if let Ok(h) = OpenProcess(PROCESS_TERMINATE, false, pid) {
            let _ = TerminateProcess(h, 1);
            let _ = CloseHandle(h);
        }
    }
}

pub(crate) fn log(line: &str) {
    let t = unsafe { GetLocalTime() };
    let path = crate::config::path().with_file_name("watchdog.log");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(
            f,
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02} {line}",
            t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
        );
    }
}
