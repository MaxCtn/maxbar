//! Configuration utilisateur : %APPDATA%\maxbar\config.json

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Ville choisie pour la météo, avec sa position (pas de nouvelle recherche à chaque fois).
#[derive(Serialize, Deserialize, Clone, PartialEq, Default)]
#[serde(default)]
pub struct Place {
    pub name: String,
    pub lat: f64,
    pub lon: f64,
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
#[serde(default)]
pub struct Config {
    /// "top" ou "bottom"
    pub edge: String,
    /// Hauteur réservée en pixels logiques (indépendants du DPI).
    pub height: u32,
    /// Apps épinglées : exe, raccourci .lnk ou URL.
    pub pinned: Vec<String>,
    pub show_music: bool,
    pub show_claude: bool,
    pub show_system: bool,
    pub show_weather: bool,
    pub clock_seconds: bool,
    /// Ville pour la météo, partout ; vide = position approximative via l'adresse IP.
    pub weather_city: String,
    /// Ville choisie par réseau (clé de `network::key` : Wi-Fi, domaine du réseau filaire…). La position IP
    /// est souvent fausse sur un réseau d'entreprise (sortie Internet ailleurs). Ailleurs, elle reste
    /// automatique.
    pub weather_places: BTreeMap<String, Place>,
    /// Opacité du fond de la barre (0 = transparente, 1 = opaque).
    pub opacity: f64,
    /// Icônes de la zone de notification relayées dans maxbar.
    pub tray: bool,
    /// Barre des tâches Windows complètement cachée (et non simplement en masquage auto).
    pub hide_windows_taskbar: bool,
    /// Les épingles de la barre Windows ont déjà été importées (une seule fois).
    pub windows_pins_imported: bool,
    /// Import complet fait (registre Taskband : apps du Store comprises, dans l'ordre de Windows).
    pub taskband_imported: bool,
    /// La touche Windows ouvre le lanceur de maxbar à la place du menu Démarrer.
    pub win_key: bool,
    /// Recherche web du lanceur : la requête est ajoutée à la fin de l'adresse.
    pub search_url: String,
    /// Éléments affichés dans la barre, dans l'ordre, entre la flèche des icônes cachées et le réseau :
    /// `clip`, `snip`, `weather`, `lang`, ou une icône de notification (`tray:<clé>`). Ce qui n'y est pas
    /// va dans les icônes cachées.
    pub bar_items: Vec<String>,
    /// Éléments masqués partout (doublons, icônes inutiles).
    pub hidden_items: Vec<String>,
    /// Icônes Windows déjà affichées par maxbar (volume, batterie, réseau) masquées une première fois.
    pub dupes_hidden: bool,
    /// Les notifications des applications passent par l'îlot ; les bannières de Windows sont coupées
    /// (rétablies à la fermeture de maxbar ou si l'option est retirée).
    pub island_notifications: bool,
    /// Ne pas déranger : les notifications arrivent sans s'afficher (elles attendent dans le volet de l'horloge).
    pub quiet: bool,
}

/// Icônes système de Windows qui doublonnent la barre (volume, alimentation, réseau).
const WINDOWS_DUPES: [&str; 3] = [
    "tray:g:7820ae73-23e3-4229-82c1-e41cb67d5b9c",
    "tray:g:7820ae74-23e3-4229-82c1-e41cb67d5b9c",
    "tray:g:7820ae76-23e3-4229-82c1-e41cb67d5b9c",
];

impl Default for Config {
    fn default() -> Self {
        Self {
            edge: "top".into(),
            height: 42,
            pinned: default_pins(),
            show_music: true,
            show_claude: true,
            show_system: true,
            show_weather: true,
            clock_seconds: false,
            weather_city: String::new(),
            weather_places: BTreeMap::new(),
            opacity: 0.72,
            tray: true,
            hide_windows_taskbar: true,
            windows_pins_imported: false,
            taskband_imported: false,
            win_key: true,
            search_url: "https://www.google.com/search?q=".into(),
            bar_items: ["clip", "snip", "weather", "lang"].map(String::from).to_vec(),
            hidden_items: Vec::new(),
            dupes_hidden: false,
            island_notifications: true,
            quiet: false,
        }
    }
}

impl Config {
    pub fn bottom(&self) -> bool {
        self.edge == "bottom"
    }
}

fn default_pins() -> Vec<String> {
    let env = |k: &str| std::env::var(k).unwrap_or_default();
    let candidates = [
        r"C:\Windows\explorer.exe".to_string(),
        format!(r"{}\Google\Chrome\Application\chrome.exe", env("ProgramFiles")),
        format!(r"{}\Microsoft\Edge\Application\msedge.exe", env("ProgramFiles(x86)")),
        format!(r"{}\Programs\Microsoft VS Code\Code.exe", env("LOCALAPPDATA")),
        format!(r"{}\Steam\steam.exe", env("ProgramFiles(x86)")),
    ];
    let mut pins: Vec<String> = candidates.into_iter().filter(|p| Path::new(p).exists()).collect();
    // Un seul navigateur par défaut.
    if pins.iter().any(|p| p.ends_with("chrome.exe")) {
        pins.retain(|p| !p.ends_with("msedge.exe"));
    }
    pins
}

pub fn path() -> PathBuf {
    let base = std::env::var("APPDATA").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from("."));
    base.join("maxbar").join("config.json")
}

pub fn load() -> Config {
    let p = path();
    let text = std::fs::read_to_string(&p).ok();
    // Certains éditeurs ajoutent un BOM UTF-8, que serde_json refuse.
    let parsed = text.as_deref().map(|s| serde_json::from_str::<Config>(s.trim_start_matches('\u{feff}')));
    let mut c = match parsed {
        Some(Ok(c)) => c,
        Some(Err(_)) => {
            // Fichier illisible : on le garde de côté plutôt que de l'écraser.
            let _ = std::fs::copy(&p, p.with_extension("json.bak"));
            Config::default()
        }
        None => Config::default(),
    };
    c.height = c.height.clamp(28, 96);
    if !c.dupes_hidden {
        for k in WINDOWS_DUPES {
            if !c.hidden_items.iter().any(|h| h == k) && !c.bar_items.iter().any(|b| b == k) {
                c.hidden_items.push(k.to_string());
            }
        }
        c.dupes_hidden = true;
    }
    c.opacity = c.opacity.clamp(0.0, 1.0);
    if !c.taskband_imported {
        // Premier lancement : les épingles par défaut sont remplacées. Sinon on garde celles ajoutées
        // depuis (ex. Spotify), à la suite de celles de Windows.
        let kept = if c.windows_pins_imported { c.pinned.clone() } else { Vec::new() };
        let pins = crate::pins::merge(&kept);
        if !pins.is_empty() {
            c.pinned = pins;
        }
        c.windows_pins_imported = true;
        c.taskband_imported = true;
    }
    save(&c);
    c
}

pub fn save(c: &Config) {
    let p = path();
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(s) = serde_json::to_string_pretty(c) {
        let _ = std::fs::write(p, s);
    }
}
