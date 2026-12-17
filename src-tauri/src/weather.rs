//! Météo via Open-Meteo (gratuit, sans clé). Position : ville de la config, sinon géolocalisation IP, corrigée
//! par la ville choisie pour ce réseau.
//!
//! La position IP est celle de la sortie Internet : juste à la maison, souvent fausse sur un réseau
//! d'entreprise (Aubagne au lieu d'Aix). La localisation Windows est coupée par l'entreprise sur ce PC. Quand
//! on choisit sa ville dans le panneau météo, elle remplace la ville donnée par l'adresse IP, seulement pour
//! cette ville-là : ailleurs, la position reste automatique.

use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use crate::config::Place as Saved;
use crate::{publish, ConfigState};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const EVERY: Duration = Duration::from_secs(15 * 60);
const RETRY: Duration = Duration::from_secs(2 * 60);

static TX: OnceLock<Sender<()>> = OnceLock::new();
/// Ville donnée par l'adresse IP au dernier relevé : clé des corrections par réseau.
static IP_CITY: Mutex<String> = Mutex::new(String::new());
/// Réseau du dernier relevé : (clé, nom lisible), voir `network::key`.
static NET: Mutex<Option<(String, String)>> = Mutex::new(None);

/// Ville donnée par l'adresse IP (vide si inconnue).
pub fn ip_city() -> String {
    IP_CITY.lock().unwrap().clone()
}

#[derive(Clone)]
struct Place {
    lat: f64,
    lon: f64,
    name: String,
}

/// Relance une mise à jour (ex. ville modifiée dans la config).
pub fn poke() {
    if let Some(tx) = TX.get() {
        let _ = tx.send(());
    }
}

pub fn start(app: AppHandle) {
    let (tx, rx) = mpsc::channel::<()>();
    let _ = TX.set(tx);
    std::thread::spawn(move || {
        let mut geocoded: HashMap<String, Place> = HashMap::new();
        let mut last: Option<Place> = None;
        loop {
            while crate::appbar::fullscreen_active() {
                std::thread::sleep(Duration::from_secs(5));
            }
            let state = app.state::<ConfigState>();
            let (city, saved) = {
                let cfg = state.0.lock().unwrap();
                (cfg.weather_city.trim().to_string(), cfg.weather_places.clone())
            };
            // Ville imposée partout, sinon ville retenue pour ce réseau, sinon position IP (relue à chaque
            // relevé : le portable change de réseau).
            let net = if city.is_empty() { crate::network::key() } else { None };
            *NET.lock().unwrap() = net.clone();
            let fixed = net.as_ref().and_then(|(k, _)| saved.get(k)).map(|s| Place { lat: s.lat, lon: s.lon, name: s.name.clone() });
            let ip = if city.is_empty() && fixed.is_none() { ip_locate() } else { None };
            if let Some(ip) = &ip {
                *IP_CITY.lock().unwrap() = ip.name.clone();
            }
            let place = if !city.is_empty() {
                if !geocoded.contains_key(&city) {
                    if let Some(p) = geocode(&city) {
                        geocoded.insert(city.clone(), p);
                    }
                }
                geocoded.get(&city).cloned()
            } else {
                fixed.clone().or(ip.clone())
            };
            // Position IP momentanément injoignable : on garde la dernière.
            let place = place.or_else(|| last.clone());
            let data = place.as_ref().and_then(|p| forecast(p).map(|d| (p.name.clone(), d)));
            let ok = data.is_some();
            if let Some((name, data)) = data {
                let mode = if !city.is_empty() { "city" } else if fixed.is_some() { "network" } else { "auto" };
                let ip_name = ip.as_ref().map(|p| p.name.clone()).unwrap_or_else(ip_city);
                let net_name = net.as_ref().map(|n| n.1.clone()).unwrap_or_default();
                publish(&app, "weather", &json!({ "city": name, "data": data, "mode": mode, "ip_city": ip_name, "network": net_name }));
                last = place;
            }
            match rx.recv_timeout(if ok { EVERY } else { RETRY }) {
                Ok(()) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    });
}

/// Villes qui correspondent à une recherche (champ « Ta ville » du panneau météo).
pub fn search(query: &str) -> Vec<Value> {
    let q = query.trim();
    if q.chars().count() < 2 {
        return Vec::new();
    }
    let Some(r) = get(&format!(
        "https://geocoding-api.open-meteo.com/v1/search?count=6&language=fr&format=json&name={}",
        encode(q)
    )) else {
        return Vec::new();
    };
    r.get("results")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|c| {
                    Some(json!({
                        "name": c.get("name")?.as_str()?,
                        "lat": num(c.get("latitude")?)?,
                        "lon": num(c.get("longitude")?)?,
                        "region": c.get("admin1").and_then(Value::as_str).unwrap_or_default(),
                        "country": c.get("country").and_then(Value::as_str).unwrap_or_default(),
                    }))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Ville choisie pour le réseau actuel (`None` : position automatique). Sans position IP connue, elle vaut
/// partout.
pub fn choose(cfg: &mut crate::config::Config, place: Option<Saved>) {
    // Relu ici : le dernier relevé n'en a pas si une ville était imposée partout.
    let net = crate::network::key().or_else(|| NET.lock().unwrap().clone()).map(|n| n.0);
    cfg.weather_city.clear();
    match (place, net) {
        (Some(p), Some(k)) => {
            cfg.weather_places.insert(k, p);
        }
        (Some(p), None) => cfg.weather_city = p.name,
        (None, Some(k)) => {
            cfg.weather_places.remove(&k);
        }
        (None, None) => {}
    }
}

/// Requête via curl.exe (fourni avec Windows) : le client HTTP WinRT échoue en TLS sur Open-Meteo.
/// `--ssl-no-revoke` : sur un réseau d'entreprise, la vérification de révocation de schannel peut rester bloquée
/// jusqu'au délai (serveur de révocation injoignable). Sans enjeu ici : données publiques, aucun jeton.
fn get(url: &str) -> Option<Value> {
    let out = Command::new("curl.exe")
        .args(["-sSL", "--ssl-no-revoke", "--max-time", "15", "-A", "maxbar/0.2", url])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    match out {
        Ok(o) if o.status.success() => serde_json::from_slice(&o.stdout).ok(),
        other => {
            let why = match other {
                Ok(o) => String::from_utf8_lossy(&o.stderr).to_string(),
                Err(e) => e.to_string(),
            };
            let _ = std::fs::write(crate::config::path().with_file_name("weather.log"), format!("{url}\n{why}\n"));
            None
        }
    }
}

fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn num(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str()?.parse().ok())
}

fn geocode(city: &str) -> Option<Place> {
    let r = get(&format!(
        "https://geocoding-api.open-meteo.com/v1/search?count=1&language=fr&format=json&name={}",
        encode(city)
    ))?;
    let first = r.get("results")?.get(0)?;
    Some(Place {
        lat: num(first.get("latitude")?)?,
        lon: num(first.get("longitude")?)?,
        name: first.get("name").and_then(Value::as_str).unwrap_or(city).to_string(),
    })
}

/// Position approximative d'après l'adresse IP publique.
fn ip_locate() -> Option<Place> {
    let ip = |url: &str, lat: &str, lon: &str| -> Option<Place> {
        let r = get(url)?;
        Some(Place {
            lat: num(r.get(lat)?)?,
            lon: num(r.get(lon)?)?,
            name: r.get("city").and_then(Value::as_str).unwrap_or_default().to_string(),
        })
    };
    ip("https://get.geojs.io/v1/ip/geo.json", "latitude", "longitude")
        .or_else(|| ip("http://ip-api.com/json/?fields=lat,lon,city", "lat", "lon"))
}

fn forecast(p: &Place) -> Option<Value> {
    let url = format!(
        "https://api.open-meteo.com/v1/forecast?latitude={:.3}&longitude={:.3}&timezone=auto&forecast_days=6&forecast_hours=25\
         &current=temperature_2m,apparent_temperature,relative_humidity_2m,weather_code,is_day,wind_speed_10m\
         &hourly=temperature_2m,weather_code,precipitation_probability,is_day\
         &daily=weather_code,temperature_2m_max,temperature_2m_min,precipitation_probability_max,sunrise,sunset",
        p.lat, p.lon
    );
    get(&url).filter(|v| v.get("current").is_some())
}
