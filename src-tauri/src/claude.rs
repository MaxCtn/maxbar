//! Utilisation de Claude Code : quota 5 h / 7 j, historique pour les deltas, sessions actives.
//!
//! Deux sources pour le quota, la plus récente gagne :
//! - ~/.claude/monitor/quota.json, écrit par la status line (sessions en terminal seulement) ;
//! - l'API d'usage d'Anthropic, interrogée avec le jeton de Claude Code (~/.claude/.credentials.json).
//!   Le jeton est seulement lu : maxbar ne le renouvelle pas et ne l'écrit nulle part.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::Value;
use tauri::AppHandle;

use crate::publish;

const ACTIVE_SECS: u64 = 120;
/// Historique conservé : toute la fenêtre de 7 jours (conso de la semaine, jour par jour).
const KEEP_SECS: i64 = 8 * 86_400;
/// Au-delà, le détail fin ne sert plus (deltas 15 min / 1 h, courbe de la fenêtre de 5 h).
const FINE_SECS: i64 = 26 * 3600;
/// Pas des points anciens.
const COARSE_STEP_SECS: i64 = 1800;
/// Valeur inchangée : un point toutes les 5 min suffit pour la courbe.
const IDLE_POINT_SECS: i64 = 300;

#[derive(Serialize, PartialEq)]
struct Window {
    used: f64,
    resets_at: Option<i64>,
}

/// Limite hebdomadaire propre à un modèle (Fable par exemple).
#[derive(Serialize, PartialEq, Clone)]
struct Model {
    name: String,
    used: f64,
    resets_at: Option<i64>,
}

#[derive(Serialize, PartialEq)]
struct Session {
    project: String,
    idle_s: u64,
}

#[derive(Serialize, PartialEq)]
struct Claude {
    five_hour: Option<Window>,
    seven_day: Option<Window>,
    /// Limite du modèle, connue seulement par l'API d'usage.
    model: Option<Model>,
    updated: Option<f64>,
    sessions: Vec<Session>,
    /// [horodatage, % 5 h, % 7 j]
    history: Vec<[f64; 3]>,
    /// État de la lecture par l'API : "ok", "expired" (jeton périmé), "none" (pas de jeton), "error".
    auth: &'static str,
}

const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const API_EVERY_SECS: i64 = 60;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const IDLE_PRIORITY_CLASS: u32 = 0x0000_0040;
/// Ping de renouvellement : dès qu'il reste moins de 5 min au jeton.
const PING_BEFORE_SECS: i64 = 300;
const PING_EVERY_SECS: i64 = 1800;

/// (% utilisé, remise à zéro) pour la fenêtre de 5 h puis celle de 7 j.
type Windows = [(f64, Option<i64>); 2];

/// Dernière réponse de l'API d'usage.
#[derive(Default)]
struct Api {
    next: i64,
    state: &'static str,
    /// Horodatage de la réponse et son contenu.
    last: Option<(f64, Windows, Option<Model>)>,
    /// Pas de nouveau ping avant cette date.
    next_ping: i64,
}

impl Api {
    /// Reprend la dernière mesure enregistrée : le quota s'affiche dès le lancement, sans attendre l'API.
    fn load() -> Self {
        let mut api = Api::default();
        let saved = std::fs::read(last_file()).ok().and_then(|b| serde_json::from_slice::<[f64; 5]>(&b).ok());
        if let Some([t, q5, r5, q7, r7]) = saved.filter(|v| v[0] as i64 > now() - 8 * 3600) {
            let reset = |r: f64| (r > 0.0).then_some(r as i64);
            api.last = Some((t, [(q5, reset(r5)), (q7, reset(r7))], None));
            api.state = "ok";
        }
        api
    }

    fn poll(&mut self) {
        if now() < self.next {
            return;
        }
        self.next = now() + API_EVERY_SECS;
        let Some((token, expires)) = credentials() else {
            self.state = "none";
            return;
        };
        if expires <= now() + PING_BEFORE_SECS {
            self.ping();
        }
        if expires <= now() + 30 {
            self.state = "expired";
            return;
        }
        match fetch(&token) {
            Ok((windows, model)) => {
                let t = now() as f64;
                let [(q5, r5), (q7, r7)] = windows;
                let row = [t, q5, r5.unwrap_or(0) as f64, q7, r7.unwrap_or(0) as f64];
                let _ = std::fs::write(last_file(), serde_json::to_vec(&row).unwrap_or_default());
                self.last = Some((t, windows, model));
                self.state = "ok";
            }
            // Réponse valide mais sans fenêtre 5 h ni semaine : compte sans limites affichées.
            Err(Fail::Unlimited) => self.state = "unlimited",
            // Trop de requêtes (Claude Code interroge la même API) : on espace, la dernière mesure reste.
            Err(Fail::Http(429)) => {
                self.next = now() + 300;
                if self.last.is_none() {
                    self.state = "error";
                }
            }
            Err(Fail::Http(_)) => self.state = if self.last.is_some() { "ok" } else { "error" },
        }
    }

    /// Le jeton dure environ 8 h et seul Claude Code le renouvelle. Quand il arrive à échéance, on lance
    /// un échange minimal avec Claude Code, caché et en priorité basse : c'est lui qui renouvelle et
    /// réécrit le jeton, maxbar n'y touche pas. Jamais pendant un plein écran (jeu), une fois par
    /// demi-heure au plus.
    fn ping(&mut self) {
        if now() < self.next_ping || crate::appbar::fullscreen_active() {
            return;
        }
        self.next_ping = now() + PING_EVERY_SECS;
        let child = Command::new("claude")
            .args(["-p", "ok", "--model", "haiku", "--strict-mcp-config", "--no-session-persistence"])
            .args(["--disable-slash-commands", "--tools", ""])
            .current_dir(std::env::temp_dir())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW | IDLE_PRIORITY_CLASS)
            .spawn();
        if let Ok(mut child) = child {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
    }
}

/// Jeton d'accès de Claude Code et son expiration (secondes Unix).
fn credentials() -> Option<(String, i64)> {
    let text = std::fs::read_to_string(home().join(".credentials.json")).ok()?;
    let v: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    let o = v.get("claudeAiOauth")?;
    let token = o.get("accessToken")?.as_str()?;
    // Le jeton part dans un fichier de configuration curl : on refuse tout caractère inattendu.
    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.~+/=".contains(&b)) {
        return None;
    }
    Some((token.to_string(), o.get("expiresAt")?.as_f64()? as i64 / 1000))
}

/// Interroge l'API d'usage. Le jeton passe par l'entrée standard de curl, pas par sa ligne de commande
/// (visible des autres programmes).
enum Fail {
    Unlimited,
    /// Code HTTP (0 : réseau ou réponse illisible).
    Http(u16),
}

fn fetch(token: &str) -> Result<(Windows, Option<Model>), Fail> {
    let v = request(token).map_err(Fail::Http)?;
    let window = |name: &str| {
        let w = v.get(name)?;
        let used = w.get("utilization").or_else(|| w.get("used_percentage"))?.as_f64()?;
        let reset = w.get("resets_at").and_then(|r| r.as_i64().or_else(|| iso(r.as_str()?)));
        Some((used, reset))
    };
    let reset = |w: &Value| w.get("resets_at").and_then(|r| r.as_i64().or_else(|| iso(r.as_str()?)));
    let model = v.get("limits").and_then(Value::as_array).and_then(|limits| {
        limits.iter().find_map(|l| {
            let name = l.get("scope")?.get("model")?.get("display_name")?.as_str()?;
            let used = l.get("percent_precise").or_else(|| l.get("percent"))?.as_f64()?;
            Some(Model { name: name.to_string(), used, resets_at: reset(l) })
        })
    });
    match (window("five_hour"), window("seven_day")) {
        (Some(five), Some(week)) => Ok(([five, week], model)),
        _ if v.get("five_hour").is_some_and(Value::is_null) && v.get("seven_day").is_some_and(Value::is_null) => {
            Err(Fail::Unlimited)
        }
        _ => Err(Fail::Http(0)),
    }
}

/// Corps JSON de la réponse, ou le code HTTP en cas d'échec (écrit par curl sur sa sortie d'erreur).
fn request(token: &str) -> Result<Value, u16> {
    let mut child = Command::new("curl.exe")
        .args(["-sS", "--ssl-revoke-best-effort", "--max-time", "10", "-w", "%{stderr}%{http_code}", "-K", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|_| 0u16)?;
    let config = format!(
        "url = \"{USAGE_URL}\"\nheader = \"Authorization: Bearer {token}\"\nheader = \"anthropic-beta: oauth-2025-04-20\"\n"
    );
    child.stdin.take().ok_or(0u16)?.write_all(config.as_bytes()).map_err(|_| 0u16)?;
    let out = child.wait_with_output().map_err(|_| 0u16)?;
    let err = String::from_utf8_lossy(&out.stderr);
    let code = err.trim().rsplit(|c: char| !c.is_ascii_digit()).next().and_then(|c| c.parse::<u16>().ok()).unwrap_or(0);
    if code != 200 {
        return Err(code);
    }
    serde_json::from_slice(&out.stdout).map_err(|_| 0u16)
}

fn last_file() -> PathBuf {
    std::env::var("APPDATA").map(PathBuf::from).unwrap_or_default().join("maxbar").join("claude-usage.json")
}

/// « 2026-12-05T23:00:00.123456+00:00 » -> secondes Unix.
fn iso(s: &str) -> Option<i64> {
    let n = |a: usize, b: usize| s.get(a..b)?.parse::<i64>().ok();
    let (y, m, d, h, min, sec) = (n(0, 4)?, n(5, 7)?, n(8, 10)?, n(11, 13)?, n(14, 16)?, n(17, 19)?);
    // Jours depuis 1970 (algorithme de Howard Hinnant).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    let mut t = days * 86_400 + h * 3600 + min * 60 + sec;
    let tail = s.get(19..).unwrap_or_default();
    if let Some(i) = tail.rfind(['+', '-']) {
        let sign = if tail[i..].starts_with('-') { -1 } else { 1 };
        let hours = tail.get(i + 1..i + 3)?.parse::<i64>().ok()?;
        let mins = tail.get(i + 4..i + 6).and_then(|x| x.parse::<i64>().ok()).unwrap_or(0);
        t -= sign * (hours * 3600 + mins * 60);
    }
    Some(t)
}

fn home() -> PathBuf {
    std::env::var("USERPROFILE").map(PathBuf::from).unwrap_or_default().join(".claude")
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

struct History {
    rows: Vec<(i64, f64, f64)>,
    file: PathBuf,
    appended: usize,
}

impl History {
    fn load() -> Self {
        let file = crate::config::path().with_file_name("claude-history.csv");
        let mut rows: Vec<(i64, f64, f64)> = std::fs::read_to_string(&file)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| {
                let mut it = l.split(',');
                Some((it.next()?.parse().ok()?, it.next()?.parse().ok()?, it.next()?.parse().ok()?))
            })
            .collect();
        // Historique de Claude Monitor, s'il existe : de quoi avoir des deltas dès le premier lancement.
        let monitor = std::fs::read_to_string(home().join("monitor").join("history.jsonl")).unwrap_or_default();
        rows.extend(monitor.lines().filter_map(|l| {
            let v: Value = serde_json::from_str(l).ok()?;
            Some((v.get("t")?.as_f64()? as i64, v.get("q5")?.as_f64()?, v.get("q7")?.as_f64()?))
        }));
        rows.sort_by_key(|r| r.0);
        rows.dedup_by_key(|r| r.0);
        let mut h = Self { rows, file, appended: 0 };
        h.compact();
        h
    }

    /// Sur 26 h : les changements, plus un point par 5 min. Avant : un point par demi-heure, sur 8 jours.
    /// Réécrit le fichier.
    fn compact(&mut self) {
        let (cutoff, fine) = (now() - KEEP_SECS, now() - FINE_SECS);
        let mut kept: Vec<(i64, f64, f64)> = Vec::with_capacity(self.rows.len());
        for &r in self.rows.iter().filter(|r| r.0 >= cutoff) {
            if let Some(&(t, a, b)) = kept.last() {
                let gap = r.0 - t;
                if (r.0 < fine && gap < COARSE_STEP_SECS) || (a == r.1 && b == r.2 && gap < IDLE_POINT_SECS) {
                    continue;
                }
            }
            kept.push(r);
        }
        self.rows = kept;
        let text: String = self.rows.iter().map(|(t, a, b)| format!("{t},{a},{b}\n")).collect();
        let _ = std::fs::write(&self.file, text);
        self.appended = 0;
    }

    fn push(&mut self, t: i64, q5: f64, q7: f64) {
        if let Some(&(lt, a, b)) = self.rows.last() {
            if t <= lt || (a == q5 && b == q7 && t - lt < IDLE_POINT_SECS) {
                return;
            }
        }
        self.rows.push((t, q5, q7));
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&self.file) {
            let _ = writeln!(f, "{t},{q5},{q7}");
        }
        self.appended += 1;
        if self.appended > 400 {
            self.compact();
        }
    }
}

pub fn start(app: AppHandle) {
    std::thread::spawn(move || {
        let mut history = History::load();
        let mut api = Api::load();
        loop {
            let mut snap = snapshot();
            api.poll();
            snap.auth = api.state;
            if let Some((t, [five, week], model)) = &api.last {
                let t = *t;
                snap.model = model.clone();
                if t > snap.updated.unwrap_or(0.0) {
                    snap.five_hour = Some(Window { used: five.0, resets_at: five.1 });
                    snap.seven_day = Some(Window { used: week.0, resets_at: week.1 });
                    snap.updated = Some(t);
                }
            }
            if let (Some(t), Some(f), Some(s)) = (snap.updated, &snap.five_hour, &snap.seven_day) {
                history.push(t as i64, f.used, s.used);
            }
            let cutoff = (now() - KEEP_SECS) as f64;
            snap.history = history.rows.iter().map(|&(t, a, b)| [t as f64, a, b]).filter(|r| r[0] >= cutoff).collect();
            publish(&app, "claude", &snap);
            std::thread::sleep(Duration::from_secs(10));
        }
    });
}

fn snapshot() -> Claude {
    let root = home();
    let quota: Option<Value> = std::fs::read_to_string(root.join("monitor").join("quota.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok());
    let window = |name: &str| {
        let w = quota.as_ref()?.get("rate_limits")?.get(name)?;
        Some(Window {
            used: w.get("used_percentage")?.as_f64()?,
            resets_at: w.get("resets_at").and_then(Value::as_i64),
        })
    };
    Claude {
        five_hour: window("five_hour"),
        seven_day: window("seven_day"),
        model: None,
        updated: quota.as_ref().and_then(|q| q.get("_ts")).and_then(Value::as_f64),
        sessions: sessions(&root.join("projects")),
        history: Vec::new(),
        auth: "",
    }
}

fn sessions(projects: &Path) -> Vec<Session> {
    let now = SystemTime::now();
    let mut out = Vec::new();
    let Ok(dirs) = std::fs::read_dir(projects) else { return out };
    for dir in dirs.flatten() {
        let Ok(files) = std::fs::read_dir(dir.path()) else { continue };
        for f in files.flatten() {
            let path = f.path();
            if path.extension().is_none_or(|e| e != "jsonl") {
                continue;
            }
            let Some(idle) = f
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|m| now.duration_since(m).ok())
                .map(|d| d.as_secs())
            else {
                continue;
            };
            if idle <= ACTIVE_SECS {
                let project = project_of(&path).unwrap_or_else(|| dir.file_name().to_string_lossy().to_string());
                out.push(Session { project, idle_s: idle });
            }
        }
    }
    out.sort_by_key(|s| s.idle_s);
    out
}

/// Nom du dossier de travail, lu dans le champ "cwd" de la fin du transcript.
fn project_of(path: &Path) -> Option<String> {
    let mut f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(16_384))).ok()?;
    let mut tail = Vec::new();
    f.read_to_end(&mut tail).ok()?;
    let text = String::from_utf8_lossy(&tail);
    let start = text.rfind("\"cwd\":\"")? + 7;
    let end = start + text[start..].find('"')?;
    let cwd = text[start..end].replace("\\\\", "\\");
    cwd.trim_end_matches(['\\', '/']).rsplit(['\\', '/']).next().map(str::to_string).filter(|s| !s.is_empty())
}
