'use strict';

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const TOPICS = ['config', 'geometry', 'pins', 'tasks', 'apps', 'media', 'art', 'stats', 'claude', 'weather', 'volume', 'keyboard', 'tray', 'clipboard', 'call', 'notifications', 'privacy', 'timer'];
const EMPTY = {
  pins: [], tasks: { windows: [], active: 0 }, apps: {}, tray: [], clipboard: { items: [] },
  notifications: { items: [], apps: {} }, privacy: { mic: [], cam: [] },
};
const S = {
  config: null, geometry: null, pins: [], tasks: EMPTY.tasks, apps: {}, media: null, art: null,
  stats: null, claude: null, weather: null, volume: null, keyboard: null, tray: [], clipboard: EMPTY.clipboard, call: null,
  notifications: EMPTY.notifications, privacy: EMPTY.privacy, timer: null,
};
const $ = (id) => document.getElementById(id);
/** Étiquette de cette fenêtre : `bar` sur l'écran principal, `bar-1`, `bar-2`… sur les autres écrans. */
const LABEL = (() => {
  try { return window.__TAURI__.window.getCurrentWindow().label; } catch { /* API absente */ }
  return window.__TAURI_INTERNALS__?.metadata?.currentWindow?.label || 'bar';
})();
const root = $('root');
const HISTORY = 90; // 3 min d'historique à 2 s
const hist = { cpu: [], ram: [], gpu: [] };
/** Marge de région autour des surfaces flottantes, pour leur ombre (fenêtre transparente). */
// Marge des zones visibles autour d'un élément flottant : son ombre (--shadow, 28 px de flou décalés de
// 10 px vers le bas) y tient en entier. Plus serrée, la fenêtre la coupait net en un rectangle gris.
const PAD = { x: 30, top: 20, bottom: 40 };
const MOTION = !matchMedia('(prefers-reduced-motion: reduce)').matches;
const EASE_OUT = 'cubic-bezier(0.23, 1, 0.32, 1)';
const clamp = (v, a, b) => Math.max(a, Math.min(b, v));

// ================================================================= utilitaires
function h(tag, props, ...children) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(props || {})) {
    if (v == null || v === false) continue;
    if (k === 'class') el.className = v;
    else if (k === 'style') el.style.cssText = v;
    else if (k.startsWith('on')) el.addEventListener(k.slice(2), v);
    else el.setAttribute(k, v === true ? '' : v);
  }
  for (const c of children.flat()) if (c != null && c !== false) el.append(c.nodeType ? c : String(c));
  return el;
}
const svg = (tag, attrs) => {
  const el = document.createElementNS('http://www.w3.org/2000/svg', tag);
  for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v);
  return el;
};
/** Icône à partir d'un balisage SVG constant (jamais de données externes). */
function icon(markup) {
  const t = document.createElement('template');
  t.innerHTML = markup.trim();
  return t.content.firstChild;
}
function setIcon(el, markup) {
  if (el._markup === markup) return;
  el._markup = markup;
  el.replaceChildren(icon(markup));
}
/** N'écrit dans le DOM que si le texte change (évite des redessins inutiles). */
function setText(id, text) {
  const el = typeof id === 'string' ? $(id) : id;
  if (el.textContent !== text) el.textContent = text;
}
/** Au plus un appel tous les `ms`, le dernier étant toujours envoyé (glissement d'un curseur). */
function throttle(fn, ms) {
  let last = 0;
  let timer = 0;
  let args = null;
  return (...a) => {
    args = a;
    const wait = last + ms - Date.now();
    if (wait <= 0) {
      last = Date.now();
      fn(...args);
    } else if (!timer) {
      timer = setTimeout(() => { timer = 0; last = Date.now(); fn(...args); }, wait);
    }
  };
}
const level = (p) => (p >= 85 ? 'crit' : p >= 60 ? 'warn' : '');
const pct = (p) => `${Math.round(p)} %`;
const signed = (v) => `+${v < 10 && v % 1 ? v.toFixed(1).replace('.', ',') : Math.round(v)} %`;

function bytes(n) {
  if (n < 1024) return `${n} o/s`;
  if (n < 1048576) return `${(n / 1024).toFixed(n < 10240 ? 1 : 0)} Ko/s`;
  return `${(n / 1048576).toFixed(n < 10485760 ? 1 : 0)} Mo/s`;
}
function duration(sec) {
  sec = Math.max(0, Math.round(sec));
  const d = Math.floor(sec / 86400), hh = Math.floor((sec % 86400) / 3600), m = Math.floor((sec % 3600) / 60);
  if (d) return `${d} j ${hh} h`;
  if (hh) return `${hh} h ${String(m).padStart(2, '0')}`;
  if (m) return `${m} min`;
  return `${sec} s`;
}
function mmss(ms) {
  const s = Math.max(0, Math.floor(ms / 1000));
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, '0')}`;
}
function hue(str) {
  let x = 0;
  for (const c of str) x = (x * 31 + c.charCodeAt(0)) | 0;
  return Math.abs(x) % 360;
}

// ====================================================================== icônes
const I = {
  speaker: (v) => {
    const base = '<path d="M3.5 7.6h2.9l4.1-3.4v11.6l-4.1-3.4H3.5z"/>';
    if (!v || v.muted) return `<svg viewBox="0 0 20 20">${base}<path d="m13.6 8 4 4m0-4-4 4"/></svg>`;
    const w1 = v.level > 0 ? '<path d="M13.4 7.9a3 3 0 0 1 0 4.2"/>' : '';
    const w2 = v.level > 40 ? '<path d="M15.6 5.7a6.1 6.1 0 0 1 0 8.6"/>' : '';
    return `<svg viewBox="0 0 20 20">${base}${w1}${w2}</svg>`;
  },
  wifi: '<svg viewBox="0 0 20 20"><path d="M2.6 7.7a10.6 10.6 0 0 1 14.8 0M5.2 10.4a6.8 6.8 0 0 1 9.6 0M7.9 13.1a3 3 0 0 1 4.2 0"/><circle cx="10" cy="15.7" r="0.6"/></svg>',
  ethernet: '<svg viewBox="0 0 20 20"><rect x="3" y="3.8" width="14" height="9.4" rx="1.6"/><path d="M7 16.4h6M10 13.2v3.2"/></svg>',
  offline: '<svg viewBox="0 0 20 20"><circle cx="10" cy="10" r="7"/><path d="m4.5 4.5 11 11"/></svg>',
  chevL: '<svg viewBox="0 0 20 20" class="stroke"><path d="m12 5-5 5 5 5"/></svg>',
  chevR: '<svg viewBox="0 0 20 20" class="stroke"><path d="m8 5 5 5-5 5"/></svg>',
  bell: '<svg viewBox="0 0 20 20"><path d="M5.2 13.6V9a4.8 4.8 0 0 1 9.6 0v4.6l1.4 1.6H3.8z"/><path d="M8.3 17.2a1.9 1.9 0 0 0 3.4 0"/></svg>',
  toggles: '<svg viewBox="0 0 20 20"><rect x="2.8" y="4" width="14.4" height="5.2" rx="2.6"/><circle cx="14.6" cy="6.6" r="1.3"/><rect x="2.8" y="10.8" width="14.4" height="5.2" rx="2.6"/><circle cx="5.4" cy="13.4" r="1.3"/></svg>',
  gear: '<svg viewBox="0 0 20 20"><circle cx="10" cy="10" r="2.6"/><path d="M10 2.6v2M10 15.4v2M17.4 10h-2M4.6 10h-2M15.2 4.8l-1.4 1.4M6.2 13.8l-1.4 1.4M15.2 15.2l-1.4-1.4M6.2 6.2 4.8 4.8"/></svg>',
  pulse: '<svg viewBox="0 0 20 20"><path d="M2.5 10.5h3.2l2-5 3.6 9 2-4h4.2"/></svg>',
  claude: '<svg viewBox="0 0 20 20"><path d="M10 3v14M3 10h14M5 5l10 10M15 5 5 15"/></svg>',
  snip: '<svg viewBox="0 0 20 20" class="stroke"><path d="M3 7V4.5C3 3.7 3.7 3 4.5 3H7M13 3h2.5c.8 0 1.5.7 1.5 1.5V7M17 13v2.5c0 .8-.7 1.5-1.5 1.5H13M7 17H4.5C3.7 17 3 16.3 3 15.5V13"/><circle cx="10" cy="10" r="2.6"/></svg>',
  clip: '<svg viewBox="0 0 20 20" class="stroke"><rect x="4.5" y="4" width="11" height="13.5" rx="2"/><path d="M7.5 4v-.8c0-.6.4-1 1-1h3c.6 0 1 .4 1 1V4M7.5 9h5M7.5 12h3.5"/></svg>',
  globe: '<svg viewBox="0 0 20 20" class="stroke"><circle cx="10" cy="10" r="7"/><path d="M3 10h14M10 3c2 2.2 2.8 4.5 2.8 7s-.8 4.8-2.8 7c-2-2.2-2.8-4.5-2.8-7S8 5.2 10 3z"/></svg>',
  pin: '<svg viewBox="0 0 20 20" class="stroke"><path d="M10 17.4s5.4-4.9 5.4-9.2a5.4 5.4 0 0 0-10.8 0c0 4.3 5.4 9.2 5.4 9.2z"/><circle cx="10" cy="8.2" r="1.9"/></svg>',
  timer: '<svg viewBox="0 0 20 20"><circle cx="10" cy="11" r="6.2"/><path d="M10 7.6V11l2.2 1.6M7.8 2.6h4.4"/></svg>',
  mic: '<svg viewBox="0 0 20 20"><rect x="7.4" y="2.6" width="5.2" height="9.4" rx="2.6"/><path d="M4.6 9.6a5.4 5.4 0 0 0 10.8 0M10 15v2.4"/></svg>',
  cam: '<svg viewBox="0 0 20 20"><rect x="2.6" y="5.4" width="10.6" height="9.2" rx="2"/><path d="m13.2 8.6 4.2-2.4v7.6l-4.2-2.4"/></svg>',
  caps: '<svg viewBox="0 0 20 20"><path d="M10 3.2 3.6 10h3.6v3.2h5.6V10h3.6z"/><path d="M7.2 16.4h5.6"/></svg>',
  moon: '<svg viewBox="0 0 20 20"><path d="M15.8 12.6A6.6 6.6 0 0 1 7.4 4.2a6.6 6.6 0 1 0 8.4 8.4z"/></svg>',
  keyboard: '<svg viewBox="0 0 20 20"><rect x="2.4" y="5" width="15.2" height="10" rx="2"/><path d="M5.6 8.2h.01M8.6 8.2h.01M11.4 8.2h.01M14.4 8.2h.01M6.8 11.8h6.4"/></svg>',
  pause: '<svg viewBox="0 0 20 20"><path d="M6.6 4.8v10.4M13.4 4.8v10.4"/></svg>',
  play: '<svg viewBox="0 0 20 20"><path d="M6.6 4.6v10.8L15.4 10z"/></svg>',
  stop: '<svg viewBox="0 0 20 20"><rect x="5.4" y="5.4" width="9.2" height="9.2" rx="1.6"/></svg>',
  close: '<svg viewBox="0 0 20 20"><path d="M5.5 5.5l9 9M14.5 5.5l-9 9"/></svg>',
  prev: '<svg viewBox="0 0 20 20"><path d="M5 4.5v11M15.5 4.8 7.6 10l7.9 5.2z"/></svg>',
  next: '<svg viewBox="0 0 20 20"><path d="M15 4.5v11M4.5 4.8 12.4 10l-7.9 5.2z"/></svg>',
  minimize: '<svg viewBox="0 0 20 20" class="stroke"><path d="M5 13.5h10"/></svg>',
  restore: '<svg viewBox="0 0 20 20" class="stroke"><rect x="3.6" y="6.4" width="10" height="10" rx="2"/><path d="M6.6 6.4V5.2c0-.9.7-1.6 1.6-1.6h6.6c.9 0 1.6.7 1.6 1.6v6.6c0 .9-.7 1.6-1.6 1.6h-1.2"/></svg>',
  window: '<svg viewBox="0 0 20 20" class="stroke"><rect x="2.8" y="4" width="14.4" height="12" rx="2"/><path d="M2.8 7.6h14.4"/></svg>',
  newWin: '<svg viewBox="0 0 20 20" class="stroke"><rect x="2.8" y="4" width="14.4" height="12" rx="2"/><path d="M10 7.4v5.2M7.4 10h5.2"/></svg>',
  incognito: '<svg viewBox="0 0 20 20" class="stroke"><path d="M2.8 9.4h14.4M5.4 9.4l1.4-4.2c.2-.6.8-.9 1.4-.7L10 5l1.8-.5c.6-.2 1.2.1 1.4.7l1.4 4.2"/><circle cx="6.6" cy="13.4" r="2.3"/><circle cx="13.4" cy="13.4" r="2.3"/><path d="M8.9 13.1a1.8 1.8 0 0 1 2.2 0"/></svg>',
  folder: '<svg viewBox="0 0 20 20" class="stroke"><path d="M2.8 6.2c0-.9.7-1.6 1.6-1.6h3.4l1.6 1.8h6.2c.9 0 1.6.7 1.6 1.6v6.6c0 .9-.7 1.6-1.6 1.6H4.4c-.9 0-1.6-.7-1.6-1.6z"/></svg>',
  here: '<svg viewBox="0 0 20 20" class="stroke"><rect x="2.6" y="3.6" width="14.8" height="10" rx="1.8"/><path d="M7 17h6M6.6 8.6h5.8M10.4 6.4l2.2 2.2-2.2 2.2"/></svg>',
  unpin: '<svg viewBox="0 0 20 20" class="stroke"><path d="M10 17.4s5.4-4.9 5.4-9.2a5.4 5.4 0 0 0-10.8 0c0 4.3 5.4 9.2 5.4 9.2z"/><path d="m3.6 3.6 12.8 12.8"/></svg>',
  kill: '<svg viewBox="0 0 20 20" class="stroke"><circle cx="10" cy="10" r="7"/><path d="m7.6 7.6 4.8 4.8m0-4.8-4.8 4.8"/></svg>',
  power: '<svg viewBox="0 0 20 20" class="stroke"><path d="M10 3v6.4"/><path d="M6.2 5.4a6 6 0 1 0 7.6 0"/></svg>',
  lock: '<svg viewBox="0 0 20 20" class="stroke"><rect x="4.4" y="8.8" width="11.2" height="8.2" rx="2"/><path d="M7 8.8V6.6a3 3 0 0 1 6 0v2.2"/></svg>',
  logout: '<svg viewBox="0 0 20 20" class="stroke"><path d="M8 3.8H5.4c-.9 0-1.6.7-1.6 1.6v9.2c0 .9.7 1.6 1.6 1.6H8M12.4 6.4 16 10l-3.6 3.6M16 10H7.8"/></svg>',
  restart: '<svg viewBox="0 0 20 20" class="stroke"><path d="M16 10a6 6 0 1 1-1.8-4.3M16.2 3.4v3.4h-3.4"/></svg>',
  terminal: '<svg viewBox="0 0 20 20" class="stroke"><rect x="2.8" y="3.8" width="14.4" height="12.4" rx="2"/><path d="m6 8 2.4 2L6 12M10.2 12.4h3.8"/></svg>',
  apps: '<svg viewBox="0 0 20 20" class="stroke"><rect x="3.4" y="3.4" width="5.2" height="5.2" rx="1.3"/><rect x="11.4" y="3.4" width="5.2" height="5.2" rx="1.3"/><rect x="3.4" y="11.4" width="5.2" height="5.2" rx="1.3"/><rect x="11.4" y="11.4" width="5.2" height="5.2" rx="1.3"/></svg>',
  run: '<svg viewBox="0 0 20 20" class="stroke"><path d="M3.6 10h11.2M10.8 5.8 15 10l-4.2 4.2"/></svg>',
  search: '<svg viewBox="0 0 20 20" class="stroke"><circle cx="8.6" cy="8.6" r="5.2"/><path d="m12.6 12.6 4 4"/></svg>',
  desktop: '<svg viewBox="0 0 20 20" class="stroke"><rect x="2.6" y="3.6" width="14.8" height="10" rx="1.8"/><path d="M7 17h6M10 13.6V17"/></svg>',
  chip: '<svg viewBox="0 0 20 20" class="stroke"><rect x="5" y="5" width="10" height="10" rx="1.6"/><path d="M8 2.6V5M12 2.6V5M8 15v2.4M12 15v2.4M2.6 8H5M2.6 12H5M15 8h2.4M15 12h2.4"/></svg>',
  battery: '<svg viewBox="0 0 20 20" class="stroke"><rect x="2.6" y="6" width="13" height="8" rx="2"/><path d="M17.4 8.6v2.8M5.4 8.8v2.4M8 8.8v2.4"/></svg>',
  info: '<svg viewBox="0 0 20 20" class="stroke"><circle cx="10" cy="10" r="7"/><path d="M10 9v4.6M10 6.4v.1"/></svg>',
};

/** Niveau de batterie : vert, orange sous 50 %, rouge sous 20 %. Branchée : vert, avec l'éclair dessiné. */
function batteryLevel(b) {
  if (b.charging) return 'ok';
  return b.percent <= 20 ? 'low' : b.percent <= 50 ? 'mid' : 'ok';
}
function batterySvg(b) {
  const p = clamp(b.percent, 0, 100) / 100;
  const w = Math.max(p > 0 ? 1.6 : 0, 15.2 * p).toFixed(1);
  const bolt = b.charging ? '<path class="bolt" d="M11.7 2.2 7.6 7.6h3.1l-1.4 4.2 4.3-5.6h-3.1z"/>' : '';
  return `<svg viewBox="0 0 24 14" aria-hidden="true"><rect class="shell" x="0.75" y="0.75" width="19.5" height="12.5" rx="3.2"/><rect class="tip" x="21.4" y="4.4" width="2" height="5.2" rx="1"/>${
    w > 0 ? `<rect class="fill" x="2.9" y="2.9" width="${w}" height="8.2" rx="1.6"/>` : ''}${bolt}</svg>`;
}

/** Codes météo WMO -> libellé et famille d'icône. */
const WMO = {
  0: ['Ciel dégagé', 'clear'], 1: ['Plutôt dégagé', 'partly'], 2: ['Partiellement nuageux', 'partly'], 3: ['Couvert', 'cloud'],
  45: ['Brouillard', 'fog'], 48: ['Brouillard givrant', 'fog'],
  51: ['Bruine légère', 'drizzle'], 53: ['Bruine', 'drizzle'], 55: ['Bruine dense', 'drizzle'], 56: ['Bruine verglaçante', 'drizzle'], 57: ['Bruine verglaçante', 'drizzle'],
  61: ['Pluie faible', 'rain'], 63: ['Pluie', 'rain'], 65: ['Forte pluie', 'rain'], 66: ['Pluie verglaçante', 'rain'], 67: ['Pluie verglaçante', 'rain'],
  71: ['Neige faible', 'snow'], 73: ['Neige', 'snow'], 75: ['Forte neige', 'snow'], 77: ['Grains de neige', 'snow'],
  80: ['Averses', 'rain'], 81: ['Averses', 'rain'], 82: ['Fortes averses', 'rain'], 85: ['Averses de neige', 'snow'], 86: ['Averses de neige', 'snow'],
  95: ['Orage', 'storm'], 96: ['Orage et grêle', 'storm'], 99: ['Orage et grêle', 'storm'],
};
const wmo = (code) => WMO[code] || ['—', 'cloud'];

function sunSvg(cx, cy, r) {
  const rays = [0, 45, 90, 135, 180, 225, 270, 315].map((a) => {
    const t = (a * Math.PI) / 180;
    const p = (k) => `${(cx + Math.cos(t) * k).toFixed(2)}`;
    const q = (k) => `${(cy + Math.sin(t) * k).toFixed(2)}`;
    return `<line x1="${p(r + 2)}" y1="${q(r + 2)}" x2="${p(r + 3.7)}" y2="${q(r + 3.7)}"/>`;
  }).join('');
  return `<circle cx="${cx}" cy="${cy}" r="${r}" fill="#f7c24d"/><g stroke="#f7c24d" stroke-width="1.5" stroke-linecap="round">${rays}</g>`;
}
const moonSvg = (t = '') => `<path transform="${t}" d="M15.4 3.4a8.6 8.6 0 1 0 5.2 14.2A7.4 7.4 0 0 1 15.4 3.4z" fill="#cfc9ff"/>`;
const cloudSvg = (t = '', fill = '#e1e4ee') => `<path transform="${t}" d="M6.6 19.2h11.1a4.5 4.5 0 0 0 .5-8.97A6.1 6.1 0 0 0 6.5 9.3a4.95 4.95 0 0 0 .1 9.9z" fill="${fill}"/>`;

function weatherSvg(code, day = true) {
  const kind = wmo(code)[1];
  const drops = (n, color = '#6cb2ff') => `<g stroke="${color}" stroke-width="1.7" stroke-linecap="round">${
    [8, 12, 16].slice(0, n).map((x) => `<line x1="${x}" y1="17.6" x2="${x - 1.1}" y2="21"/>`).join('')}</g>`;
  let body;
  switch (kind) {
    case 'clear': body = day ? sunSvg(12, 12, 4.6) : moonSvg(); break;
    case 'partly': body = (day ? sunSvg(8.6, 8.4, 3.3) : moonSvg('translate(-2.5 -2.5) scale(0.62)')) + cloudSvg('translate(3.2 3.2) scale(0.84)'); break;
    case 'fog': body = `${cloudSvg('translate(0 -4)', '#c9ccd8')}<g stroke="#b9bccb" stroke-width="1.6" stroke-linecap="round"><line x1="4" y1="17.6" x2="20" y2="17.6"/><line x1="6.5" y1="21" x2="17.5" y2="21"/></g>`; break;
    case 'drizzle': body = cloudSvg('translate(0 -4)') + drops(2); break;
    case 'rain': body = cloudSvg('translate(0 -4)', '#cdd1de') + drops(3); break;
    case 'snow': body = `${cloudSvg('translate(0 -4)')}<g fill="#ffffff"><circle cx="8" cy="19" r="1.2"/><circle cx="12" cy="21" r="1.2"/><circle cx="16" cy="19" r="1.2"/></g>`; break;
    case 'storm': body = `${cloudSvg('translate(0 -4)', '#a9adbd')}<path d="M12.6 14.4 9.7 18.8h3l-1.5 3.6 4.2-5.4h-3l1.6-2.6z" fill="#f7c24d"/>`; break;
    default: body = cloudSvg('translate(0 -1)');
  }
  return `<svg viewBox="0 0 24 24">${body}</svg>`;
}

// =================================================================== géométrie
function geom() {
  // Une entrée par barre : sa place dans la fenêtre et l'écran qu'elle couvre.
  return S.geometry?.[LABEL]
    || { bar_top: 0, bar_height: S.config?.height || 42, bottom: S.config?.edge === 'bottom', mon: '', main: LABEL === 'bar' };
}

function applyGeometry() {
  const g = geom();
  const st = document.documentElement.style;
  st.setProperty('--bar-top', `${g.bar_top}px`);
  st.setProperty('--bar-h', `${g.bar_height}px`);
  root.classList.toggle('edge-bottom', !!g.bottom);
  root.classList.toggle('edge-top', !g.bottom);
  layoutIsland();
  if (pop.name) placePop();
}

// Régions : la fenêtre couvre l'écran, seules ces zones (et la barre) sont visibles et cliquables.
const shapes = new Map();
let shapesKey = '';
function padded(x, y, w, hh) {
  return { x: x - PAD.x, y: y - PAD.top, w: w + PAD.x * 2, h: hh + PAD.top + PAD.bottom, r: 0 };
}
function rectOf(el) {
  return padded(el.offsetLeft, el.offsetTop, el.offsetWidth, el.offsetHeight);
}
function setShape(name, rect) {
  if (rect) shapes.set(name, rect);
  else shapes.delete(name);
  const list = [...shapes.values()].map((s) => ({ x: Math.round(s.x), y: Math.round(s.y), w: Math.round(s.w), h: Math.round(s.h), r: s.r || 0 }));
  const key = JSON.stringify(list);
  if (key === shapesKey) return Promise.resolve();
  shapesKey = key;
  return invoke('set_shapes', { shapes: list }).catch(() => {});
}

// ======================================================================== dock
const dockEls = new Map();
const seenOrder = [];
let dockReady = false;

function dockModel() {
  const groups = new Map();
  // Barre principale : toutes les fenêtres. Autres écrans : les épingles et les fenêtres de cet écran.
  const g = geom();
  for (const w of S.tasks.windows) {
    if (!g.main && g.mon && w.mon !== g.mon) continue;
    if (!groups.has(w.key)) groups.set(w.key, []);
    groups.get(w.key).push(w);
  }
  for (const k of groups.keys()) if (!seenOrder.includes(k)) seenOrder.push(k);
  for (let i = seenOrder.length - 1; i >= 0; i--) if (!groups.has(seenOrder[i])) seenOrder.splice(i, 1);
  const pinned = new Set();
  const head = [];
  for (const p of S.pins || []) {
    if (pinned.has(p.key)) continue;
    pinned.add(p.key);
    head.push({ key: p.key, path: p.path, wins: groups.get(p.key) || [] });
  }
  const tail = seenOrder.filter((k) => !pinned.has(k)).map((k) => ({ key: k, path: S.apps[k]?.path || '', wins: groups.get(k) }));
  return { head, tail };
}

function appButton(item) {
  let el = dockEls.get(item.key);
  if (!el) {
    el = h('button', { class: 'app', 'data-key': item.key },
      h('img', { alt: '', draggable: 'false' }),
      h('span', { class: 'letter' }),
      h('i', { class: 'dot' }),
      h('i', { class: 'count' }));
    el.addEventListener('click', () => { hidePeek(); onAppClick(el._item, el); });
    el.addEventListener('mouseenter', () => peekEnter(el));
    el.addEventListener('mouseleave', peekLeave);
    el.addEventListener('auxclick', (e) => { if (e.button === 1 && el._item.path) launch(el._item, el); });
    el.addEventListener('contextmenu', (e) => {
      e.preventDefault();
      hidePeek();
      // Touche Menu ou Maj+F10 sur l'icône (Win+T) : le menu se parcourt au clavier.
      openAppMenu(el._item, el, e.button !== 2);
    });
    // Dock parcouru au clavier (Win+T) : les aperçus suivent l'icône sélectionnée.
    el.addEventListener('focus', () => { if (el.matches(':focus-visible')) peekEnter(el); });
    el.addEventListener('blur', peekLeave);
    if (dockReady) {
      el.classList.add('enter');
      setTimeout(() => el.classList.remove('enter'), 500);
    }
    dockEls.set(item.key, el);
  }
  el._item = item;
  const info = S.apps[item.key] || {};
  const name = info.name || item.path.split(/[\\/]/).pop() || 'Application';
  const img = el.querySelector('img');
  const letter = el.querySelector('.letter');
  if (info.icon) {
    if (img.getAttribute('src') !== info.icon) img.setAttribute('src', info.icon);
    img.hidden = false;
    letter.hidden = true;
  } else {
    img.hidden = true;
    letter.hidden = false;
    letter.textContent = name.trim().charAt(0).toUpperCase();
    letter.style.background = `hsl(${hue(item.key)} 45% 42%)`;
  }
  // Le chiffre compte les fenêtres de cet écran (la barre principale montre aussi les apps ouvertes
  // ailleurs : un simple trait, sans chiffre). Un clic ne parcourt que celles-là.
  const g = geom();
  const all = item.wins.length;
  const n = item.wins.filter((w) => !g.mon || w.mon === g.mon).length;
  if (all > 0) el.classList.remove('launching');
  el.classList.toggle('running', all > 0);
  el.classList.toggle('multi', n > 1);
  el.classList.toggle('active', item.wins.some((w) => w.hwnd === S.tasks.active));
  el.classList.toggle('minimized', all > 0 && item.wins.every((w) => w.minimized));
  el.classList.toggle('elsewhere', all > 0 && n === 0);
  el.querySelector('.dot').hidden = !(all > 0 && n === 0);
  const count = el.querySelector('.count');
  count.hidden = n < 1;
  const txt = n > 9 ? '9+' : String(n);
  if (count.textContent !== txt) {
    const was = count.textContent;
    count.textContent = txt;
    if (MOTION && was && n > 0) {
      count.animate([{ transform: 'translateX(-50%) scale(1.45)' }, { transform: 'translateX(-50%) scale(1)' }], { duration: 340, easing: EASE_OUT });
    }
  }
  const label = all === 0 ? name
    : n === 0 ? `${name} — ouverte sur un autre écran`
    : n === 1 ? `${name} — ${item.wins.find((w) => !g.mon || w.mon === g.mon).title}` : `${name} — ${n} fenêtres`;
  // Une app ouverte montre ses aperçus au survol : pas de bulle d'aide par-dessus.
  el.title = all === 0 ? label : '';
  el.setAttribute('aria-label', label);
  return el;
}

function renderDock() {
  const { head, tail } = dockModel();
  const dock = $('dock');
  const nodes = [...head.map(appButton)];
  if (head.length && tail.length) nodes.push(dock.querySelector('.sep:not(.leaving)') || h('span', { class: 'sep' }));
  nodes.push(...tail.map(appButton));
  const keep = new Set(nodes);
  const live = () => [...dock.children].filter((c) => !c._leaving);
  // Place visible de chaque icône avant le changement (animation en cours comprise).
  const animate = MOTION && dockReady;
  const before = new Map();
  if (animate) for (const c of live()) before.set(c, c.getBoundingClientRect().left);
  for (const [k, el] of dockEls) if (!keep.has(el)) dockEls.delete(k);
  for (const c of live()) if (!keep.has(c)) leaveDock(c, animate);
  nodes.forEach((node, i) => { const cur = live(); if (cur[i] !== node) dock.insertBefore(node, cur[i] || null); });
  if (animate) {
    for (const c of nodes) c._slide?.cancel();
    for (const c of nodes) {
      const x0 = before.get(c);
      if (x0 == null) continue;
      const dx = x0 - c.getBoundingClientRect().left;
      if (Math.abs(dx) < 0.5) continue;
      c._slide = c.animate([{ transform: `translateX(${dx}px)` }, { transform: 'none' }], { duration: 380, easing: EASE_OUT });
    }
  }
  dockReady = true;
  reportDock();
}

/** Icône qui quitte le dock : sortie du flux à sa place, elle se replie pendant que les autres glissent. */
function leaveDock(el, animate) {
  el._slide?.cancel();
  if (!animate) return el.remove();
  const dock = $('dock');
  const r = el.getBoundingClientRect();
  const d = dock.getBoundingClientRect();
  el._leaving = true;
  el.classList.remove('enter', 'open');
  el.classList.add('leaving');
  el.style.left = `${r.left - d.left + dock.scrollLeft - dock.clientLeft}px`;
  el.style.top = `${r.top - d.top - dock.clientTop}px`;
  el.animate([{ opacity: 1, transform: 'scale(1)' }, { opacity: 0, transform: 'scale(0.55)' }], { duration: 220, easing: EASE_OUT, fill: 'forwards' })
    .finished.then(() => el.remove(), () => el.remove());
}

// Position des boutons, envoyée au système : les fenêtres se réduisent vers leur icône et en ressortent.
let dockSent = '';
function sendDock() {
  const buttons = [...dockEls].map(([key, el]) => {
    const r = el.getBoundingClientRect();
    return { key, x: r.x, y: r.y, w: r.width, h: r.height };
  }).filter((b) => b.w > 0);
  const sig = JSON.stringify(buttons);
  if (sig === dockSent) return;
  dockSent = sig;
  invoke('set_dock_rects', { buttons }).catch(() => {});
}
function reportDock() {
  requestAnimationFrame(sendDock);
  // Une fois l'animation d'entrée d'un nouveau bouton terminée.
  setTimeout(sendDock, 650);
}

function launch(item, el) {
  invoke('launch', { path: item.path });
  el.classList.remove('launching');
  void el.offsetWidth; // relance l'animation
  el.classList.add('launching');
  setTimeout(() => el.classList.remove('launching'), 1900);
}

function onAppClick(item, el) {
  // Les fenêtres de l'app sur l'écran de cette barre. Ouverte seulement sur un autre écran : sa fenêtre
  // (l'active, sinon la plus récente) vient ici plutôt que d'en ouvrir une nouvelle.
  const g = geom();
  const wins = item.wins.filter((w) => !g.mon || w.mon === g.mon);
  if (!wins.length) {
    const away = (S.tasks?.windows || []).filter((w) => w.key === item.key);
    if (away.length) return invoke('bring_here', { hwnd: (away.find((w) => w.hwnd === S.tasks.active) || away[0]).hwnd });
    return item.path && launch(item, el);
  }
  if (wins.length === 1) return invoke('activate', { hwnd: wins[0].hwnd });
  const i = wins.findIndex((w) => w.hwnd === S.tasks.active);
  invoke('activate', { hwnd: (i < 0 ? wins[0] : wins[(i + 1) % wins.length]).hwnd });
}

/** Win+Ctrl+chiffre : la fenêtre suivante de l'app, sans jamais la réduire (comme Windows). */
function cycleApp(item, el) {
  const wins = (S.tasks?.windows || []).filter((w) => w.key === item.key);
  if (!wins.length) return item.path && launch(item, el);
  const i = wins.findIndex((w) => w.hwnd === S.tasks.active);
  invoke('window_show', { hwnd: wins[(i + 1) % wins.length].hwnd, minimize: false });
}

/** Win+T : le dock se parcourt au clavier (flèches, Entrée, Menu ou flèche haut pour le menu de l'app, Échap). */
function dockNav() {
  closeAll();
  const els = [...$('dock').querySelectorAll('.app')];
  if (!els.length) return;
  const i = els.indexOf(document.activeElement);
  els[(i + 1) % els.length].focus({ preventScroll: true });
}

function onDockKey(e) {
  const els = [...$('dock').querySelectorAll('.app')];
  const i = els.indexOf(document.activeElement);
  if (i < 0) return;
  const n = els.length;
  const k = e.key;
  if (k === 'ArrowRight' || k === 'ArrowLeft' || k === 'Home' || k === 'End' || k === 'Tab') {
    e.preventDefault();
    const back = k === 'ArrowLeft' || (k === 'Tab' && e.shiftKey);
    const j = k === 'Home' ? 0 : k === 'End' ? n - 1 : (i + (back ? -1 : 1) + n) % n;
    els[j].focus({ preventScroll: true });
  } else if (k === 'ArrowUp' || k === 'ArrowDown') {
    e.preventDefault();
    hidePeek();
    openAppMenu(els[i]._item, els[i], true);
  }
}

// ================================================= une fenêtre se réduit
// Windows l'anime déjà jusqu'à son icône (minrect.rs). L'icône l'accueille : elle s'enfonce puis rebondit, et
// une pastille « Réduite » s'affiche un instant au-dessus : on sait où la fenêtre est passée.
const minSeen = new Map();
const minTip = { timer: 0, hide: 0 };

/** Fenêtres réduites depuis la dernière liste (passées de visibles à réduites). */
function newlyMinimized() {
  const list = S.tasks?.windows || [];
  const fresh = list.filter((w) => w.minimized && minSeen.get(w.hwnd) === false);
  minSeen.clear();
  for (const w of list) minSeen.set(w.hwnd, w.minimized);
  return fresh;
}

function greetMinimized(wins) {
  const here = wins.filter((w) => onMyScreen(w.mon) && dockEls.get(w.key)?.isConnected);
  if (!here.length) return;
  for (const w of here.slice(0, 6)) {
    const el = dockEls.get(w.key);
    el.classList.remove('got-min');
    void el.offsetWidth; // relance l'animation
    el.classList.add('got-min');
    clearTimeout(el._minTimer);
    el._minTimer = setTimeout(() => el.classList.remove('got-min'), 800);
  }
  showMinTip(here[0], here.length);
}

async function showMinTip(w, count) {
  if (pop.name || drawer.open || drag.active) return;
  const el = $('mintip');
  const anchor = dockEls.get(w.key);
  const name = S.apps?.[w.key]?.name || '';
  el.replaceChildren(icon(I.minimize),
    h('span', {}, count > 1 ? `${count} fenêtres réduites` : 'Réduite'),
    count === 1 && name && h('b', {}, name));
  clearTimeout(minTip.timer);
  clearTimeout(minTip.hide);
  el.hidden = false;
  el.classList.remove('show');
  const a = anchor.getBoundingClientRect();
  const g = geom();
  const left = Math.round(clamp(a.left + a.width / 2 - el.offsetWidth / 2, 6, innerWidth - el.offsetWidth - 6));
  el.style.left = `${left}px`;
  el.style.top = `${g.bottom ? g.bar_top - el.offsetHeight - 6 : g.bar_top + g.bar_height + 6}px`;
  await setShape('mintip', rectOf(el));
  requestAnimationFrame(() => el.classList.add('show'));
  minTip.timer = setTimeout(hideMinTip, 1600);
}

function hideMinTip() {
  const el = $('mintip');
  if (el.hidden) return;
  el.classList.remove('show');
  clearTimeout(minTip.hide);
  minTip.hide = setTimeout(() => { el.hidden = true; setShape('mintip', null); }, 220);
}

// ============================================================ aperçus du dock
// Au survol d'une app ouverte : une carte par fenêtre, avec son aperçu en direct (miniature du compositeur
// que Rust pose sur la fenêtre de la barre, à l'emplacement de la carte), son titre et un bouton pour la
// fermer. Clic sur une carte : sa fenêtre passe devant. D'une icône à l'autre, les aperçus suivent aussitôt.
const peek = { key: null, anchor: null, open: false, showTimer: 0, hideTimer: 0, job: 0 };

function peekEnter(el) {
  clearTimeout(peek.hideTimer);
  clearTimeout(peek.showTimer);
  const wins = el._item?.wins || [];
  if (!wins.length || drag.active || pop.name || drawer.open) {
    if (peek.open) hidePeek();
    return;
  }
  if (peek.open) {
    if (peek.key !== el._item.key) showPeek(el);
    return;
  }
  peek.showTimer = setTimeout(() => showPeek(el), 380);
}

function peekLeave() {
  clearTimeout(peek.showTimer);
  clearTimeout(peek.hideTimer);
  peek.hideTimer = setTimeout(hidePeek, 260);
}

function renderPeek(item) {
  const box = $('wpeek');
  const info = S.apps[item.key] || {};
  const name = info.name || 'Application';
  const n = item.wins.length;
  // Cartes plus petites quand il y a beaucoup de fenêtres, pour tenir sur l'écran.
  const tw = Math.round(clamp((innerWidth - 40) / n - 14, 116, 220));
  box.style.setProperty('--tw', `${tw}px`);
  box.style.setProperty('--th', `${Math.round(tw * 0.6)}px`);
  const ico = (cls) => (info.icon
    ? h('img', { class: cls, src: info.icon, alt: '', draggable: 'false' })
    : h('span', { class: `${cls} pk-letter`, style: `background: hsl(${hue(item.key)} 45% 42%)` }, name.charAt(0).toUpperCase()));
  const cards = item.wins.map((w) => h('div', {
    class: `pk-card${w.hwnd === S.tasks.active ? ' active' : ''}${w.minimized ? ' minimized' : ''}`,
    role: 'button', tabindex: '0', 'data-hwnd': String(w.hwnd),
    'aria-label': `${w.title || name}${w.minimized ? ' (réduite)' : ''}`,
    onclick: () => { hidePeek(); invoke('activate', { hwnd: w.hwnd }); },
    onkeydown: (e) => { if (e.key === 'Enter') { hidePeek(); invoke('activate', { hwnd: w.hwnd }); } },
    // Clic molette : ferme la fenêtre, comme dans la barre des tâches de Windows.
    onauxclick: (e) => { if (e.button === 1) invoke('close_window', { hwnd: w.hwnd }); },
  },
  h('div', { class: 'pk-head' },
    ico('pk-app'),
    h('span', { class: 'pk-title' }, w.title || name),
    h('button', {
      class: 'pk-close', 'aria-label': 'Fermer la fenêtre', title: 'Fermer',
      onclick: (e) => { e.stopPropagation(); invoke('close_window', { hwnd: w.hwnd }); },
    }, icon(I.close))),
  h('div', { class: 'pk-thumb' }, ico('pk-ico'))));
  box.replaceChildren(...cards);
}

function placePeek() {
  const box = $('wpeek');
  const a = peek.anchor.getBoundingClientRect();
  const g = geom();
  const w = box.offsetWidth;
  box.style.left = `${Math.round(clamp(a.left + a.width / 2 - w / 2, 8, innerWidth - w - 8))}px`;
  box.style.top = `${g.bottom ? g.bar_top - 6 - box.offsetHeight : g.bar_top + g.bar_height + 6}px`;
}

async function showPeek(el) {
  const item = el._item;
  if (!item?.wins.length) return hidePeek();
  const job = ++peek.job;
  const box = $('wpeek');
  const already = peek.open;
  peek.key = item.key;
  peek.anchor = el;
  peek.open = true;
  box.hidden = false;
  renderPeek(item);
  placePeek();
  await setShape('wpeek', rectOf(box));
  if (job !== peek.job) return;
  box.classList.add('open');
  // Les miniatures ne s'animent pas : posées une fois la carte en place.
  setTimeout(() => { if (job === peek.job) placeThumbs(); }, already ? 0 : 120);
}

async function placeThumbs() {
  const box = $('wpeek');
  const slots = [...box.querySelectorAll('.pk-card')].map((c) => {
    const r = c.querySelector('.pk-thumb').getBoundingClientRect();
    return { hwnd: Number(c.dataset.hwnd), x: r.x + 3, y: r.y + 3, w: r.width - 6, h: r.height - 6 };
  });
  const shown = await invoke('thumbs_show', { slots }).catch(() => []);
  // Refermé entre-temps : les miniatures tout juste posées s'en vont aussi.
  if (!peek.open) return invoke('thumbs_hide').catch(() => {});
  for (const t of shown) box.querySelector(`.pk-card[data-hwnd="${t.hwnd}"]`)?.classList.toggle('no-thumb', !t.ok);
}

/** Liste des fenêtres changée (fermée, renommée, active) : les cartes suivent. */
async function refreshPeek() {
  if (!peek.open) return;
  const el = dockEls.get(peek.key);
  if (!el || !el.isConnected || !el._item.wins.length) return hidePeek();
  const job = ++peek.job;
  peek.anchor = el;
  renderPeek(el._item);
  placePeek();
  await setShape('wpeek', rectOf($('wpeek')));
  if (job === peek.job) placeThumbs();
}

function hidePeek() {
  clearTimeout(peek.showTimer);
  clearTimeout(peek.hideTimer);
  if (!peek.open) return;
  peek.open = false;
  peek.key = null;
  peek.anchor = null;
  peek.job++;
  invoke('thumbs_hide').catch(() => {});
  const box = $('wpeek');
  box.classList.remove('open');
  setTimeout(() => {
    if (peek.open) return;
    box.hidden = true;
    box.replaceChildren();
    setShape('wpeek', null);
  }, 140);
}

// =============================================================== écrans étroits
// La barre se resserre par paliers plutôt que de passer sous l'îlot ou de couper l'horloge : d'abord les
// détails (débits réseau, lieu de la météo, GPU…), jamais l'heure ni le quota. Les icônes du dock
// rapetissent avant d'être coupées.
const FIT = ['fit-place', 'fit-tray', 'fit-util', 'fit-date', 'fit-weather', 'fit-lang'];
const DOCK_FIT = ['dock-s', 'dock-xs'];
let fitFrame = 0;
const islandMax = () => Math.min(420, Math.round(innerWidth * 0.22));
function scheduleFit() {
  if (!fitFrame) fitFrame = requestAnimationFrame(() => { fitFrame = 0; fitBar(); });
}
function fitBar() {
  // Place réservée au centre : l'îlot replié (pas déployé, qui passe par-dessus le temps de l'écoute).
  // Les alertes et les appels passent par-dessus le temps de leur affichage : rien de réservé pour eux.
  const persistent = mediaVisible() || liveVisible();
  const slot = persistent ? island.slot || 150 : island.mode === 'toast' ? island.toastW || 280 : 0;
  const side = Math.max(160, Math.floor(innerWidth / 2 - (slot ? slot / 2 + 12 : 8)));
  document.documentElement.style.setProperty('--side-max', `${side}px`);
  const fits = (el) => el.scrollWidth <= el.clientWidth + 1;
  const right = document.querySelector('.zone.right');
  root.classList.remove(...FIT);
  for (const c of FIT) {
    if (fits(right)) break;
    root.classList.add(c);
  }
  const dock = $('dock');
  root.classList.remove(...DOCK_FIT);
  for (const c of DOCK_FIT) {
    if (fits(dock)) break;
    root.classList.add(c);
  }
}

// ======================================================================== îlot
const island = {
  mode: 'hidden', expanded: false, peek: false, peekTimer: 0, toast: null, toastTimer: 0, toastW: 280, shapeTimer: 0,
  callAcked: 0, callBusy: false, timerDone: 0, liveTimer: 0,
};
/** Notifications : déjà vues (`known`, null avant la première liste), non lues, file de l'îlot. */
const notes = { known: null, unread: 0, queue: [], cur: null, timer: 0, hover: false, local: 0, shown: new Map() };
/** Au-delà, une notification ne surgit plus : elle attend dans le volet. */
const FRESH_MS = 60_000;
/** Windows peut redonner le numéro d'une notification retirée : l'heure d'arrivée les distingue. */
const noteId = (i) => `${i.id}:${i.time}`;
const isFresh = (i) => i.local || Date.now() - i.time < FRESH_MS;
let lastTrack = null;
let lastRatio = 0;

// Chaque écran a son îlot : ce qui concerne une app s'affiche sur l'écran où elle a sa fenêtre (Spotify à
// droite, Teams à gauche). Sans fenêtre connue : l'écran de la fenêtre active pour une notification, la
// barre principale pour le reste. Toutes les barres font le même calcul : une seule affiche chaque chose.

/** Identifiant d'app sans les préfixes des clés du dock (« aumid: », « shell:appsfolder\\ »). */
const appNorm = (id) => id.toLowerCase().replace(/^aumid:/, '').replace(/^shell:appsfolder\\/, '');

/** Nom court d'une app : famille du paquet sans l'éditeur, ou exe sans extension. */
function appStem(id) {
  const s = appNorm(id);
  if (s.includes('\\') || s.endsWith('.exe')) return s.split('\\').pop().replace(/\.exe$/, '');
  return s.split('!')[0].split('_')[0];
}

/** Écran de la fenêtre de l'app `id` (identifiant d'app, famille de paquet ou chemin d'exe), ou null. */
function appMon(id) {
  if (!id) return null;
  const low = appNorm(id);
  const stem = appStem(id);
  let best = null;
  let score = 0;
  for (const w of S.tasks?.windows || []) {
    const key = appNorm(w.key);
    const ws = appStem(w.key);
    const sc = key === low ? 3 : ws === stem ? 2 : stem.length >= 4 && ws.length >= 4 && (ws.startsWith(stem) || stem.startsWith(ws)) ? 1 : 0;
    if (!sc) continue;
    // À score égal : la fenêtre active, puis une fenêtre non réduite (la liste va du premier plan au fond).
    const rank = sc * 4 + (w.hwnd === S.tasks.active ? 2 : 0) + (w.minimized ? 0 : 1);
    if (rank > score) { score = rank; best = w; }
  }
  return best?.mon || null;
}

const activeMon = () => (S.tasks?.windows || []).find((w) => w.hwnd === S.tasks.active)?.mon || null;

/** Vrai sur la barre de l'écran `mon` ; écran inconnu ou sans barre : la barre principale. */
function onMyScreen(mon) {
  const g = geom();
  const bars = Object.values(S.geometry || {});
  if (!mon || !g.mon || !bars.some((b) => b.mon === mon)) return !!g.main;
  return g.mon === mon;
}

const mediaOn = () => !!(S.media && (S.media.title || S.media.artist)) && S.config?.show_music !== false;
/** La musique, sur l'écran du lecteur. */
const mediaVisible = () => mediaOn() && onMyScreen(appMon(S.media.app));

/** Un appel Teams sonne sur l'écran de Teams (une seule paire de boutons). */
const callHere = () => S.call && onMyScreen(appMon('msteams_8wekyb3d8bbwe!msteams'));

/** Micro et caméra utilisés par une app de cet écran. */
function privHere() {
  const mine = (list) => (list || []).filter((r) => onMyScreen(appMon(r.id)));
  return { mic: mine(S.privacy?.mic), cam: mine(S.privacy?.cam) };
}

/** Une fenêtre a changé d'écran ou d'app active : chaque îlot reprend ce qui le concerne. */
const route = { media: null, call: null, priv: '' };
function reroute() {
  const media = mediaVisible();
  const call = !!callHere();
  const priv = JSON.stringify(privHere());
  if (media !== route.media) {
    route.media = media;
    // Même morceau, autre écran : pas l'ouverture en grand d'un nouveau morceau.
    if (media) lastTrack = `${S.media.title}\u0001${S.media.artist}`;
    renderMedia(); renderArt(); renderLive();
  }
  if (call !== route.call) { route.call = call; renderCall(); }
  if (priv !== route.priv) { route.priv = priv; tickLive(); }
}
// Priorités : appel, indicateur rapide (volume, Verr. Maj…), notification, musique, activité en continu.
function islandMode() {
  if (callHere()) return 'call';
  if (island.toast) return 'toast';
  if (notes.cur) return 'alert';
  if (mediaVisible()) return island.expanded ? 'full' : 'compact';
  if (liveVisible()) return 'live';
  return 'hidden';
}

function layoutIsland() {
  const el = $('island');
  const mode = islandMode();
  const g = geom();
  const ch = Math.max(24, g.bar_height - 10);
  el.style.setProperty('--ih', `${ch}px`);
  let w = 150;
  let hh = ch;
  if (mode === 'full') { w = 392; hh = $('iv-full').offsetHeight; }
  else if (mode === 'call') { w = 380; hh = 60; }
  else if (mode === 'alert') { w = el.classList.contains('discreet') ? 330 : 384; hh = Math.max(ch, $('iv-alert').offsetHeight); }
  else if (mode === 'toast') w = island.toastW;
  else if (mode === 'compact') w = clamp($('iv-compact').offsetWidth, 140, islandMax());
  else if (mode === 'live') w = clamp($('iv-live').offsetWidth, 120, 380);
  if (mode === 'compact' || mode === 'live') island.slot = w;
  const left = Math.round((innerWidth - w) / 2);
  const top = g.bottom ? g.bar_top + g.bar_height - 5 - hh : g.bar_top + 5;
  if (island.mode !== mode) scheduleFit();
  island.mode = mode;
  el.dataset.mode = mode;
  el.style.width = `${w}px`;
  el.style.height = `${hh}px`;
  el.style.left = `${left}px`;
  el.style.top = `${top}px`;
  el.style.borderRadius = `${mode === 'full' ? 30 : mode === 'alert' && hh > ch + 8 ? 24 : hh / 2}px`;
  clearTimeout(island.shapeTimer);
  if (mode === 'full' || mode === 'call' || mode === 'alert') {
    const grow = setShape('island', padded(left, top, w, hh + 12));
    if (mode === 'full') tickMedia();
    // Teams ne range sa propre fenêtre qu'une fois l'appel réellement affiché ici.
    if (mode === 'call' && S.call && island.callAcked !== S.call.id) {
      const id = S.call.id;
      island.callAcked = id;
      grow.then(() => requestAnimationFrame(() => invoke('call_shown', { id }).catch(() => {})));
    }
  } else {
    island.shapeTimer = setTimeout(() => setShape('island', null), 560);
  }
}

function expandIsland() {
  if (!mediaVisible()) return;
  closePop();
  closeDrawer();
  island.expanded = true;
  island.peek = false;
  clearTimeout(island.peekTimer);
  layoutIsland();
}

function collapseIsland() {
  if (!island.expanded) return;
  island.expanded = false;
  island.peek = false;
  clearTimeout(island.peekTimer);
  layoutIsland();
}

/** Changement de morceau : l'îlot s'ouvre quelques secondes, comme une notification. */
function peekIsland() {
  if (pop.name || drawer.open) return;
  // Ouvert à la main : on n'y touche pas. Déjà en aperçu : on le prolonge.
  if (island.expanded && !island.peek) return;
  island.expanded = true;
  island.peek = true;
  layoutIsland();
  clearTimeout(island.peekTimer);
  island.peekTimer = setTimeout(() => { if (island.peek) collapseIsland(); }, 4200);
}

function showToast(t, ms = 1500) {
  const el = $('island');
  island.toast = t;
  el.classList.toggle('toast-claude', t.kind === 'claude');
  el.classList.toggle('crit', !!t.crit);
  // Sans valeur : simple pastille (Verr. Maj, réseau…), à la largeur du texte.
  el.classList.toggle('toast-plain', t.value == null);
  setIcon($('t-icon'), t.icon);
  setText('t-label', t.label);
  $('t-bar').style.transform = `scaleX(${clamp((t.value || 0) / 100, 0, 1)})`;
  setText('t-val', t.text || '');
  island.toastW = t.value == null ? clamp($('iv-toast').offsetWidth, 150, 340) : 280;
  layoutIsland();
  clearTimeout(island.toastTimer);
  island.toastTimer = setTimeout(() => {
    island.toast = null;
    el.classList.remove('toast-claude', 'crit', 'toast-plain');
    layoutIsland();
  }, ms);
}

// ===================================================== îlot : notifications
// Toutes les notifications des applications (notifs.rs) passent par l'îlot de la barre principale : photo
// ou icône, application, titre, texte. Clic : ouvre ; croix : retire. Pendant une réunion (micro actif),
// elles se font discrètes (titre seul, moins longtemps) ; « Ne pas déranger » les garde pour le volet.
/** Une notification s'affiche sur l'écran de son app, sinon sur celui où l'on travaille. */
const alertHere = (it) => onMyScreen(appMon(it.app) || activeMon());
const inMeeting = () => (S.privacy?.mic || []).length > 0;

function ago(ms) {
  const d = (Date.now() - ms) / 1000;
  if (d < 50) return "à l'instant";
  if (d < 3600) return `il y a ${Math.max(1, Math.round(d / 60))} min`;
  const t = new Date(ms);
  const hm = t.toLocaleTimeString('fr-FR', { hour: '2-digit', minute: '2-digit' });
  const today = new Date();
  if (t.toDateString() === today.toDateString()) return hm;
  const y = new Date(today);
  y.setDate(today.getDate() - 1);
  return t.toDateString() === y.toDateString() ? `hier ${hm}` : t.toLocaleDateString('fr-FR', { day: 'numeric', month: 'short' });
}

function onNotifications() {
  const items = S.notifications?.items || [];
  const listed = new Map(items.map((i) => [noteId(i), i]));
  const known = notes.known;
  const arrived = items.filter((i) => !known?.has(noteId(i)));
  notes.known = new Set([...(known && known.size < 500 ? known : []), ...listed.keys()]);
  // Premier passage : ce qui attend déjà dans Windows ne surgit pas.
  if (!known) {
    renderNotifBadge();
    return;
  }
  // Retirées ailleurs (centre de notifications, volet, autre barre) : elles quittent la file.
  notes.queue = notes.queue.map((a) => (a.local ? a : listed.get(noteId(a)))).filter(Boolean);
  if (notes.cur && !notes.cur.local) {
    const now = listed.get(noteId(notes.cur));
    if (!now) endAlert();
    else if (now.image !== notes.cur.image) { notes.cur = now; renderAlert(); }
  }
  // Seules celles qui viennent d'arriver surgissent : une ancienne qui réapparaît dans la liste (base de
  // Windows relue après un échec, notification rendue par Windows) reste dans le volet.
  const fresh = arrived.filter(isFresh).sort((a, b) => a.time - b.time);
  if (fresh.length) {
    notes.unread += fresh.length;
    // Une appli qui répète la même notification (Dolby, mises à jour...) ne surgit qu'une fois par quart
    // d'heure. Pas les messages Teams (numéros négatifs, teams.rs) : deux « ok » sont deux messages.
    const now = Date.now();
    const loud = fresh.filter((i) => {
      const k = noteKey(i);
      const last = notes.shown.get(k);
      notes.shown.set(k, now);
      return i.id < 0 || !last || now - last > 15 * 60_000;
    });
    // `native` : Windows affiche sa propre bannière (antivirus, gestion du PC).
    const mine = loud.filter((i) => !i.native && alertHere(i));
    if (mine.length && !S.config?.quiet && S.config?.island_notifications !== false) {
      notes.queue.push(...mine);
      // Un rappel resté ouvert laisse passer les messages, puis revient.
      if (notes.cur?.sticky && !notes.hover && mine.some((i) => !i.sticky)) {
        notes.queue.push(notes.cur);
        notes.cur = null;
      }
      nextAlert();
    }
  }
  renderNotifBadge();
}

/** Alerte de maxbar elle-même (minuteur terminé…), même présentation qu'une notification. */
function localAlert(a) {
  if (!onMyScreen(activeMon())) return;
  notes.queue.push({ ...a, local: true, id: `l${++notes.local}` });
  nextAlert();
}

function nextAlert() {
  // Restée trop longtemps dans la file (souris sur une autre, rafale) : elle attend dans le volet.
  notes.queue = notes.queue.filter((a) => a.sticky || isFresh(a));
  if (notes.cur || !notes.queue.length) return renderAlertCount();
  const i = Math.max(0, notes.queue.findIndex((a) => !a.sticky));
  [notes.cur] = notes.queue.splice(i, 1);
  renderAlert();
  layoutIsland();
  armAlert();
}

function armAlert() {
  clearTimeout(notes.timer);
  const a = notes.cur;
  if (!a || a.sticky || notes.hover) return;
  const ms = $('island').classList.contains('discreet') ? 3500 : a.body ? 7000 : 5000;
  notes.timer = setTimeout(endAlert, ms);
}

function endAlert() {
  clearTimeout(notes.timer);
  notes.cur = null;
  notes.hover = false;
  // Petit temps entre deux : l'îlot se replie puis repart, on voit qu'il s'agit d'une autre.
  if (notes.queue.length) setTimeout(nextAlert, 260);
  layoutIsland();
}

function alertApp(a) {
  if (a.local) return { name: a.app || 'maxbar', icon: null };
  return S.notifications?.apps?.[a.app] || { name: a.attribution || '' };
}

function renderAlert() {
  const a = notes.cur;
  if (!a) return;
  const app = alertApp(a);
  const discreet = inMeeting() && !a.local;
  $('island').classList.toggle('discreet', discreet);
  const pic = $('a-pic');
  const kids = [];
  const photo = a.image || a.thumb;
  if (photo) kids.push(h('img', { class: 'a-img', src: photo, alt: '', draggable: 'false' }));
  else if (app.icon) kids.push(h('img', { class: 'a-img', src: app.icon, alt: '', draggable: 'false' }));
  else kids.push(icon(a.icon || I.bell));
  if (photo && app.icon) kids.push(h('img', { class: 'a-badge', src: app.icon, alt: '', draggable: 'false' }));
  pic.className = `a-pic${photo ? ' photo' : app.icon ? ' app' : ' glyph'}`;
  pic.style.setProperty('--hue', String(hue(app.name || a.title || '?')));
  pic.replaceChildren(...kids);
  setText('a-app', app.name || '');
  setText('a-time', a.local ? '' : ago(a.time));
  setText('a-title', a.title || app.name || 'Notification');
  setText('a-text', discreet ? '' : a.body || '');
  const buttons = a.local
    ? (a.buttons || []).map((b) => h('button', { class: 'a-btn', onclick: (e) => { e.stopPropagation(); b.run(); endAlert(); } }, b.label))
    : (a.actions || []).map((label, index) => h('button', {
      class: 'a-btn', onclick: (e) => { e.stopPropagation(); invoke('notif_action', { id: a.id, index }); endAlert(); },
    }, label));
  $('a-actions').replaceChildren(...(discreet ? [] : buttons));
  $('a-actions').hidden = discreet || !buttons.length;
  renderAlertCount();
}

function renderAlertCount() {
  setText('a-more', notes.queue.length ? `+${notes.queue.length}` : '');
}

function openAlert() {
  const a = notes.cur;
  if (!a) return;
  if (a.local) a.open?.();
  else invoke('notif_open', { id: a.id });
  notes.unread = Math.max(0, notes.unread - 1);
  renderNotifBadge();
  endAlert();
}

function closeAlert() {
  const a = notes.cur;
  if (!a) return;
  if (!a.local) invoke('notif_dismiss', { ids: [a.id] });
  notes.unread = Math.max(0, notes.unread - 1);
  renderNotifBadge();
  endAlert();
}

/** Pastille sur l'horloge : notifications arrivées depuis la dernière ouverture du volet. */
function renderNotifBadge() {
  let b = $('n-badge');
  if (!b) {
    b = h('span', { id: 'n-badge', class: 'n-badge', 'aria-hidden': 'true' });
    $('clock').append(b);
  }
  const n = Math.min(notes.unread, (S.notifications?.items || []).length);
  b.hidden = n <= 0;
  setText(b, n > 9 ? '9+' : String(n));
  b.classList.toggle('quiet', !!S.config?.quiet);
  $('clock').title = n > 0
    ? `${n} notification${n > 1 ? 's' : ''} · agenda, météo et réglages (Win + N)`
    : 'Notifications, agenda, météo, Claude et réglages (Win + N)';
}

// Volet de l'horloge : les notifications encore dans Windows, plus récentes d'abord.
const noteKey = (i) => `${i.app}\u0001${i.title}\u0001${i.body}`;

/** Notifications identiques (même appli, même texte) réunies : la plus récente, avec toutes les ids. */
function groupNotes(items) {
  const groups = new Map();
  for (const it of items) {
    const k = noteKey(it);
    const g = groups.get(k);
    if (g) g.ids.push(it.id);
    else groups.set(k, { ...it, ids: [it.id] });
  }
  return [...groups.values()];
}

function notifCard() {
  const items = S.notifications?.items || [];
  const apps = S.notifications?.apps || {};
  const quiet = !!S.config?.quiet;
  const viaIsland = S.config?.island_notifications !== false;
  const head = h('div', { class: 'p-head' },
    h('span', { class: 'p-title' }, 'Notifications'),
    h('span', { class: 'n-tools' },
      h('button', {
        class: `n-quiet${quiet ? ' on' : ''}`, 'aria-pressed': String(quiet),
        title: quiet ? 'Ne pas déranger est activé : rien ne surgit, tout attend ici' : 'Ne pas déranger : les notifications arrivent ici sans s’afficher',
        onclick: () => invoke('notif_settings', { quiet: !quiet }),
      }, icon(I.moon), 'Ne pas déranger'),
      items.length > 0 && h('button', {
        class: 'p-sub link', onclick: () => invoke('notif_dismiss', { ids: items.map((i) => i.id) }),
      }, 'Tout effacer')));
  const foot = h('button', {
    class: 'p-sub link n-mode',
    title: viaIsland ? 'Les bannières de Windows sont coupées tant que maxbar tourne' : 'Les notifications passeront par l’îlot',
    onclick: () => invoke('notif_settings', { island: !viaIsland }),
  }, viaIsland ? 'Les notifications passent par l’îlot · revenir aux bannières de Windows' : 'Bannières de Windows · tout faire passer par l’îlot');
  if (!items.length) {
    return [head, h('div', { class: 'p-empty' }, quiet ? 'Ne pas déranger : les notifications arriveront ici sans s’afficher.' : 'Aucune notification.'), foot];
  }
  const row = (it) => {
    const app = apps[it.app] || { name: it.attribution };
    return h('div', {
      class: 'n-item', role: 'button', tabindex: '0', title: 'Ouvrir',
      onclick: () => invoke('notif_open', { id: it.id }),
      onkeydown: (e) => { if (e.key === 'Enter') invoke('notif_open', { id: it.id }); },
    },
    h('span', { class: `n-pic${it.image ? ' photo' : ''}` },
      it.image ? h('img', { src: it.image, alt: '' }) : app.icon ? h('img', { src: app.icon, alt: '' }) : icon(I.bell),
      it.image && app.icon && h('img', { class: 'n-badge-app', src: app.icon, alt: '' })),
    h('div', { class: 'n-body' },
      h('div', { class: 'n-head' },
        h('span', null, app.name || '', it.ids.length > 1 && h('em', { class: 'n-count' }, ` ×${it.ids.length}`)),
        h('span', null, ago(it.time))),
      h('b', null, it.title),
      it.body && h('span', { class: 'n-text' }, it.body)),
    h('button', {
      class: 'n-del', 'aria-label': 'Retirer', title: 'Retirer',
      onclick: (e) => { e.stopPropagation(); invoke('notif_dismiss', { ids: it.ids }); },
    }, icon(I.close)));
  };
  return [head, h('div', { class: 'n-list' }, groupNotes(items).slice(0, 15).map(row)), foot];
}

// ===================================================== îlot : activités en continu
// Minuteur (partagé par tous les écrans) et micro ou caméra en cours d'utilisation (réunion) : pastille
// au centre quand rien ne joue, petites puces à côté de la musique sinon.
function timerLeft(t) {
  if (!t) return 0;
  return t.ends_at ? Math.max(0, t.ends_at - Date.now()) : Math.max(0, t.left || 0);
}
function clockText(ms) {
  const s = Math.ceil(ms / 1000);
  const hh = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const ss = String(s % 60).padStart(2, '0');
  return hh ? `${hh}:${String(m).padStart(2, '0')}:${ss}` : `${m}:${ss}`;
}
const liveTimer = () => (S.timer && (S.timer.ends_at || S.timer.left) ? S.timer : null);
const liveVisible = () => { const p = privHere(); return !!(liveTimer() || p.mic.length || p.cam.length); };

function ringSvg(frac) {
  const c = 2 * Math.PI * 7;
  return `<svg viewBox="0 0 20 20" class="ring-t"><circle cx="10" cy="10" r="7" class="bg"/><circle cx="10" cy="10" r="7" class="fg" stroke-dasharray="${(c * clamp(frac, 0, 1)).toFixed(2)} ${c.toFixed(2)}"/></svg>`;
}

function chip(cls, markup, text, title) {
  return h('span', { class: `chip ${cls}`, title }, icon(markup), text && h('b', null, text));
}

function renderLive() {
  const t = liveTimer();
  const { mic, cam } = privHere();
  const rec = cam.length ? cam : mic;
  const since = rec.length ? Math.min(...rec.map((r) => r.since)) : 0;
  const recText = rec.length ? clockText(Math.max(0, Date.now() - since)) : '';
  const recApps = [...new Set([...cam, ...mic].map((r) => r.app))].join(', ');
  const recTitle = `${cam.length ? 'Caméra' : 'Micro'} utilisé par ${recApps} depuis ${recText}`;
  const left = timerLeft(t);
  const isl = $('island');
  isl.classList.toggle('live-rec', !t && rec.length > 0);
  isl.classList.toggle('live-timer', !!t);
  isl.classList.toggle('timer-paused', !!(t && !t.ends_at));

  // Pastille sans musique.
  if (t) {
    setIcon($('l-icon'), ringSvg(t.total ? left / t.total : 0));
    setText('l-main', clockText(left));
    setText('l-sub', t.ends_at ? t.label || 'Minuteur' : 'En pause');
    const ctl = $('l-ctl');
    if (!ctl._built) {
      ctl._built = true;
      ctl.append(
        h('button', { class: 'l-btn', 'data-k': 'pause', 'aria-label': 'Pause', onclick: (e) => { e.stopPropagation(); toggleTimer(); } }),
        h('button', { class: 'l-btn', 'aria-label': 'Arrêter le minuteur', title: 'Arrêter', onclick: (e) => { e.stopPropagation(); invoke('timer_set', { seconds: 0 }); } }, icon(I.stop)),
      );
    }
    const pb = ctl.firstChild;
    setIcon(pb, t.ends_at ? I.pause : I.play);
    pb.title = t.ends_at ? 'Pause' : 'Reprendre';
    ctl.hidden = false;
  } else if (rec.length) {
    setIcon($('l-icon'), cam.length ? I.cam : I.mic);
    setText('l-main', recApps);
    setText('l-sub', recText);
    $('l-ctl').hidden = true;
  }
  $('iv-live').title = t ? `Minuteur${t.label ? ` « ${t.label} »` : ''} : ${clockText(left)}` : rec.length ? recTitle : '';
  // Puces : à côté de la musique, ou du minuteur pour le micro.
  const chips = [];
  if (t && mediaVisible()) chips.push(chip('c-timer', I.timer, clockText(left), 'Minuteur'));
  if (rec.length && (t || mediaVisible())) chips.push(chip('c-rec', cam.length ? I.cam : I.mic, '', recTitle));
  $('i-chips').replaceChildren(...(mediaVisible() ? chips : []));
  $('l-chips').replaceChildren(...(t ? chips.filter((c) => c.classList.contains('c-rec')) : []));
  checkTimerDone(t, left);
}

function toggleTimer() {
  const t = liveTimer();
  if (t) invoke('timer_pause', { paused: !!t.ends_at, left: timerLeft(t) });
}

/** Fin du minuteur : alerte qui reste jusqu'à ce qu'on la retire, avec un son. */
function checkTimerDone(t, left) {
  if (!t || !t.ends_at || left > 0 || island.timerDone === t.id) return;
  island.timerDone = t.id;
  // Le son et l'arrêt une seule fois (barre principale) ; l'alerte sur l'écran où l'on travaille.
  const main = !!geom().main;
  if (main) invoke('chime').catch(() => {});
  const label = t.label;
  localAlert({
    app: 'Minuteur', icon: I.timer, sticky: true,
    title: label ? `« ${label} » : c'est l'heure` : 'Minuteur terminé',
    body: `${clockText(t.total)} écoulées`,
    buttons: [
      { label: '+5 min', run: () => invoke('timer_set', { seconds: 300, label }) },
      { label: 'Relancer', run: () => invoke('timer_set', { seconds: t.total / 1000, label }) },
    ],
  });
  if (main) invoke('timer_set', { seconds: 0 });
}

/** Rafraîchit chaque seconde tant qu'une activité tourne. */
function tickLive() {
  clearTimeout(island.liveTimer);
  renderLive();
  const before = island.mode;
  layoutIsland();
  if (before !== island.mode) scheduleFit();
  if (liveVisible()) island.liveTimer = setTimeout(tickLive, 1000 - (Date.now() % 1000) + 15);
}

// ===================================================== îlot : indicateurs rapides
// Batterie branchée ou faible, réseau, Verr. Maj, disposition du clavier : une pastille brève.
const was = { charging: null, percent: null, net: null };
function statusToasts(s) {
  const b = s.battery;
  if (b && was.charging !== null && b.charging !== was.charging) {
    showToast({ icon: batterySvg(b), label: b.charging ? 'Branchée' : 'Sur batterie', value: b.percent, text: `${b.percent} %` }, 2200);
  } else if (b && !b.charging && was.percent !== null) {
    for (const seuil of [20, 10, 5]) {
      if (was.percent > seuil && b.percent <= seuil) {
        showToast({ icon: batterySvg(b), label: 'Batterie faible', value: b.percent, text: `${b.percent} %`, crit: true }, 5000);
      }
    }
  }
  if (was.net !== null && s.net !== was.net) {
    const label = s.net === 'wifi' ? 'Wi-Fi connecté' : s.net === 'ethernet' ? 'Ethernet connecté' : 'Hors ligne';
    showToast({ icon: s.net === 'wifi' ? I.wifi : s.net === 'ethernet' ? I.ethernet : I.offline, label, crit: s.net === 'none' }, 2200);
  }
  if (b) Object.assign(was, { charging: b.charging, percent: b.percent });
  was.net = s.net;
}

// ================================================================ appel Teams
// Appel entrant (teams.rs) : photo, nom, refuser et décrocher. Prioritaire sur la musique et les toasts.
function initials(name) {
  const parts = (name || '').replace(/\(.*?\)/g, '').trim().split(/\s+/).filter(Boolean);
  return ((parts[0]?.[0] || '') + (parts.length > 1 ? parts[parts.length - 1][0] : '')).toUpperCase() || '?';
}

function renderCall() {
  const c = S.call;
  const el = $('island');
  el.classList.remove('call-busy');
  island.callBusy = false;
  if (c && callHere()) {
    setText('c-name', c.caller || 'Appel entrant');
    setText('c-sub', c.video ? 'Appel vidéo Teams' : 'Appel Teams');
    const av = $('c-avatar');
    let img = av.querySelector('img');
    if (c.avatar) {
      if (!img) { img = h('img', { alt: '', draggable: 'false' }); av.prepend(img); }
      if (img.getAttribute('src') !== c.avatar) img.setAttribute('src', c.avatar);
    } else {
      img?.remove();
    }
    setText('c-initials', initials(c.caller));
    $('c-initials').hidden = !!c.avatar;
    av.style.setProperty('--hue', String(hue(c.caller || '?')));
    // Un appel ferme ce qui était ouvert : l'îlot passe devant.
    closeAll();
  } else {
    island.callAcked = 0;
  }
  layoutIsland();
}

function callAction(action) {
  if (!S.call || island.callBusy) return;
  island.callBusy = true;
  $('island').classList.add('call-busy');
  setText('c-sub', action === 'accept' ? 'Connexion…' : 'Appel refusé');
  invoke('call_action', { id: S.call.id, action }).catch(() => {});
}

// ======================================================================= média
/** Windows demande moins d'animations : les changements se font alors sans mouvement. */
const reduceMotion = matchMedia('(prefers-reduced-motion: reduce)');
const SOFT = 'cubic-bezier(0.22, 1, 0.36, 1)';
/** Lecture/pause demandée depuis l'îlot, affichée sans attendre la confirmation du lecteur. */
const wanted = { playing: null, until: 0, timer: 0 };
/** Pochette affichée, et délai de grâce quand le nouveau morceau n'a pas encore la sienne. */
const shownArt = { src: null, job: 0, dropTimer: 0 };

function mediaPosition() {
  const m = S.media;
  if (!m) return 0;
  let pos = m.position_ms;
  if (m.playing && m.updated_ms > 0) pos += Date.now() - m.updated_ms;
  return m.duration_ms > 0 ? Math.min(pos, m.duration_ms) : pos;
}

function isPlaying() {
  const real = !!(mediaVisible() && S.media.playing);
  if (wanted.playing === null) return real;
  if (wanted.playing === real || Date.now() > wanted.until) {
    wanted.playing = null;
    return real;
  }
  return wanted.playing;
}

function renderPlayState() {
  const on = isPlaying();
  $('island').classList.toggle('playing', on);
  const src = mediaVisible() ? S.media.source : '';
  setText('i-src', src ? `${on ? 'En lecture' : 'En pause'} · ${src}` : '');
}

function mediaAction(action) {
  if (action === 'toggle' && mediaVisible()) {
    // Sans confirmation du lecteur (1,5 s), l'état réel reprend le dessus.
    wanted.playing = !isPlaying();
    wanted.until = Date.now() + 1500;
    clearTimeout(wanted.timer);
    wanted.timer = setTimeout(renderPlayState, 1550);
    renderPlayState();
  }
  invoke('media_control', { action });
}

/** Changement de morceau : une copie de l'ancien texte s'efface vers le haut, à sa place exacte. */
function swapOut(node) {
  const ghost = node.cloneNode(true);
  ghost.removeAttribute('id');
  for (const n of ghost.querySelectorAll('[id]')) n.removeAttribute('id');
  ghost.classList.add('ghost');
  ghost.setAttribute('aria-hidden', 'true');
  ghost.style.cssText = `left:${node.offsetLeft}px;top:${node.offsetTop}px;width:${node.offsetWidth}px`;
  node.before(ghost);
  const drop = () => ghost.remove();
  // L'opacité tombe vite pour que l'ancien et le nouveau texte se croisent sans se superposer.
  ghost.animate(
    [{ opacity: 1, transform: 'none' }, { opacity: 0.2, offset: 0.4 }, { opacity: 0, transform: 'translateY(-10px)' }],
    { duration: 240, easing: 'cubic-bezier(0.4, 0, 0.8, 0.5)', fill: 'forwards' },
  ).finished.then(drop, drop);
}

/** ... pendant que le nouveau arrive par le bas, juste derrière. */
function swapIn(node, delay = 0) {
  node.animate(
    [{ opacity: 0, transform: 'translateY(10px)' }, { opacity: 1, transform: 'none' }],
    { duration: 320, delay: delay + 70, easing: SOFT, fill: 'backwards' },
  );
}

function pulseIsland(el, scale) {
  el.animate([
    { scale: '1', easing: 'cubic-bezier(0.3, 0, 0.3, 1)' },
    { scale: String(scale), offset: 0.32, easing: 'cubic-bezier(0.4, 0, 0.2, 1)' },
    { scale: '1' },
  ], { duration: 480 });
}

function renderMedia() {
  const m = S.media;
  const el = $('island');
  const vis = mediaVisible();
  const key = vis ? `${m.title}\u0001${m.artist}` : '';
  const changed = lastTrack !== null && key !== '' && key !== lastTrack;
  // Seule la vue à l'écran anime son ancien contenu (rien à animer si l'îlot était caché).
  const before = island.mode;
  const swap = changed && !!lastTrack && !reduceMotion.matches;
  if (swap && before === 'compact') swapOut($('i-line'));
  if (swap && before === 'full') swapOut($('i-lines'));
  if (vis) {
    const title = m.title || 'Lecture en cours';
    const artist = m.artist || m.source || '';
    setText('i-title', title);
    setText('i-artist', artist);
    $('i-artist').hidden = !artist;
    setText('i-title-l', title);
    setText('i-artist-l', [m.artist, m.album].filter(Boolean).join(' — '));
    setText('i-dur', m.duration_ms > 0 ? mmss(m.duration_ms) : '');
    el.querySelector('[data-media="prev"]').disabled = !m.can_prev;
    el.querySelector('[data-media="next"]').disabled = !m.can_next;
    el.title = [m.title, m.artist, m.source && `via ${m.source}`].filter(Boolean).join(' — ');
  }
  renderPlayState();
  lastTrack = key;
  if (changed && !island.toast && performance.now() > 4000) peekIsland();
  renderArt();
  layoutIsland();
  if (swap) {
    if (island.mode === 'compact') swapIn($('i-line'));
    // Îlot qui s'ouvre pour l'aperçu : le texte monte pendant qu'il s'agrandit.
    if (island.mode === 'full') swapIn($('i-lines'), before === 'full' ? 0 : 90);
    if (island.mode === before) pulseIsland(el, before === 'full' ? 1.015 : 1.04);
  }
}

/**
 * Pochette du morceau en cours (`S.media.art` désigne `S.art.id`). Tant que celle du nouveau
 * morceau n'est pas arrivée, l'ancienne reste affichée au plus 1,2 s plutôt que de faire clignoter la note.
 */
function renderArt() {
  if (!mediaVisible()) {
    clearTimeout(shownArt.dropTimer);
    shownArt.dropTimer = 0;
    showArt(null, false);
    return;
  }
  const a = S.art;
  if (S.media.art != null && a?.id === S.media.art) {
    clearTimeout(shownArt.dropTimer);
    shownArt.dropTimer = 0;
    showArt(a.src, true);
  } else if (shownArt.src && !shownArt.dropTimer) {
    shownArt.dropTimer = setTimeout(() => { shownArt.dropTimer = 0; showArt(null, true); }, 1200);
  }
}

function showArt(src, animate) {
  if (src === shownArt.src) return;
  shownArt.src = src;
  const job = ++shownArt.job;
  const fade = animate && !reduceMotion.matches && island.mode !== 'hidden';
  // Décodée avant l'échange : jamais de cadre vide le temps du décodage.
  const ready = src ? decodeImage(src) : Promise.resolve();
  ready.then(() => { if (job === shownArt.job) swapArt(src, fade); });
}

function decodeImage(src) {
  const img = new Image();
  img.src = src;
  return img.decode().catch(() => {});
}

/** Fondu enchaîné sur deux calques : la nouvelle image se pose sur l'ancienne, qui part ensuite. */
function swapArt(src, fade) {
  for (const [box, blur] of [[$('i-art'), 4], [$('i-cover'), 10]]) {
    const old = [...box.querySelectorAll('img.cur')];
    for (const o of old) o.classList.remove('cur');
    const drop = () => { for (const o of old) o.remove(); };
    box.classList.toggle('has-art', !!src);
    if (!src) {
      if (!fade) { drop(); continue; }
      for (const o of old) {
        const done = () => o.remove();
        o.animate([{ opacity: 1 }, { opacity: 0, transform: 'scale(0.92)' }],
          { duration: 300, easing: 'ease-out', fill: 'forwards' }).finished.then(done, done);
      }
      continue;
    }
    const img = h('img', { class: 'cur', alt: '', draggable: 'false', src });
    box.append(img);
    if (!fade) { drop(); continue; }
    img.animate([
      { opacity: 0, transform: 'scale(1.16)', filter: `blur(${blur}px)` },
      { opacity: 1, transform: 'none', filter: 'blur(0px)' },
    ], { duration: 420, easing: SOFT }).finished.then(drop, drop);
  }
}

function tickMedia() {
  if (island.mode !== 'full') return;
  const m = S.media;
  const ratio = m && m.duration_ms > 0 ? clamp(mediaPosition() / m.duration_ms, 0, 1) : 0;
  const bar = $('i-bar');
  // Progression continue (transition linéaire d'1 s entre deux mises à jour), sans saut arrière animé.
  bar.style.transition = ratio < lastRatio || !m?.playing ? 'none' : '';
  bar.style.transform = `scaleX(${ratio})`;
  lastRatio = ratio;
  setText('i-pos', mmss(mediaPosition()));
}

// ====================================================================== claude
function claudeCalc() {
  const c = S.claude;
  if (!c) return null;
  const rows = c.history || [];
  const now = Date.now() / 1000;
  // Conso = somme des hausses (une baisse = remise à zéro de la fenêtre, ignorée).
  const consumed = (idx, since) => {
    let sum = 0;
    let prev = null;
    for (const r of rows) {
      if (r[0] <= since) { prev = r[idx]; continue; }
      if (prev != null && r[idx] > prev) sum += r[idx] - prev;
      prev = r[idx];
    }
    return sum;
  };
  const five = c.five_hour;
  const week = c.seven_day;
  // La conso 5 h ne compte que la fenêtre en cours (avant la remise à zéro, c'est une autre fenêtre).
  const start = five?.resets_at ? five.resets_at - 5 * 3600 : 0;
  const d15 = consumed(1, Math.max(start, now - 900));
  const d30 = consumed(1, Math.max(start, now - 1800));
  const d1h = consumed(1, Math.max(start, now - 3600));
  const rate = d30 > 0 ? d30 * 2 : d1h; // % par heure
  const midnight = new Date();
  midnight.setHours(0, 0, 0, 0);
  // Comme pour les 5 h : la conso 7 j ne compte que la fenêtre hebdomadaire en cours.
  const weekStart = week?.resets_at ? week.resets_at - 7 * 86400 : 0;
  const today7 = consumed(2, Math.max(weekStart, midnight.getTime() / 1000));
  const day7 = consumed(2, Math.max(weekStart, now - 86400));
  const weekLeft = week?.resets_at ? week.resets_at - now : null;
  // Rythme de la semaine en % par jour, et où il mène à la réinitialisation.
  const weekDays = weekStart ? (now - weekStart) / 86400 : 0;
  const weekRate = week && weekDays > 0.25 && weekLeft > 0 ? week.used / weekDays : 0;
  const weekProj = weekRate > 0 ? week.used + (weekRate * weekLeft) / 86400 : null;
  const resetIn = five?.resets_at ? five.resets_at - now : null;
  const eta = five && rate > 0.3 ? ((100 - five.used) / rate) * 3600 : null;
  return { c, rows, now, five, week, d15, d1h, rate, today7, day7, weekRate, weekProj, weekLeft, resetIn, eta };
}

let lastFive = null;
/** Quota Claude : rien dans la barre, seulement l'alerte dans l'îlot au franchissement de 80 % puis 95 %. */
function renderClaude() {
  const five = claudeCalc()?.five;
  if (five && lastFive != null) {
    for (const seuil of [80, 95]) {
      if (lastFive < seuil && five.used >= seuil) {
        showToast({ kind: 'claude', crit: seuil >= 95, icon: I.claude, label: 'Claude 5 h', value: five.used, text: pct(five.used) }, 4000);
      }
    }
  }
  if (five) lastFive = five.used;
}

// Où tu devrais être avec une conso régulière (100 % pile à la réinitialisation), et l'écart.
// Au-dessus de ce point, la conso ne tient pas jusqu'à la remise à zéro.
function gap(w, span, now) {
  if (!w?.resets_at) return null;
  const expected = clamp((now - (w.resets_at - span)) / span, 0, 1) * 100;
  const delta = w.used - expected;
  const n = Math.round(delta);
  const cls = n >= 5 ? 'plus' : n >= 1 ? 'hot' : n <= -1 ? 'minus' : '';
  const label = n >= 1 ? 'de trop' : n <= -1 ? 'de marge' : 'pile dans le rythme';
  return { expected, delta, n, cls, label, short: n >= 1 ? `+${n}` : n <= -1 ? `−${-n}` : '0' };
}

function bar(value, cls) {
  return h('div', { class: 'p-bar' }, h('b', { class: cls || level(value), style: `width:${clamp(value, 0, 100)}%` }));
}

/** Volet de l'horloge : trois chiffres, session 5 h, semaine, et l'écart de la semaine avec un rythme régulier. */
function claudeCard() {
  const k = claudeCalc();
  const stale = !k?.five || k.now - (k.c.updated || 0) > 6 * 3600;
  const head = h('div', { class: 'p-head' }, h('span', { class: 'p-title' }, 'Claude'),
    h('span', { class: 'p-sub' }, k?.resetIn > 0 ? `5 h : retour à zéro dans ${duration(k.resetIn)}` : ''));
  if (!k) return [head, h('div', { class: 'p-empty' }, 'Aucune donnée Claude pour le moment.')];
  const g7 = gap(k.week, 7 * 86400, k.now);
  const stat = (value, label, w, title) => h('div', { class: `cl-stat ${level(value ?? 0)}`, title },
    h('b', null, w ? pct(value) : '–'),
    h('span', null, label),
    w && bar(value));
  return [
    head,
    h('div', { class: `cl-stats${stale ? ' stale' : ''}` },
      stat(k.five?.used, 'Session 5 h', k.five,
        k.five?.resets_at ? `Session de 5 h : ${pct(k.five.used)}, retour à zéro dans ${duration(k.resetIn)}` : ''),
      stat(k.week?.used, 'Semaine', k.week,
        k.week?.resets_at ? `Semaine : ${pct(k.week.used)}, retour à zéro dans ${duration(k.weekLeft)}` : ''),
      h('div', {
        class: `cl-stat delta-stat ${g7?.cls || ''}`,
        title: g7 ? `Avec une conso régulière, tu serais à ${pct(g7.expected)} de la semaine. Tu es à ${pct(k.week.used)}.` : '',
      },
      h('b', null, g7 ? g7.short : '–'),
      h('span', null, g7 ? `${g7.label} cette semaine` : 'Écart au rythme'))),
    stale && h('div', { class: 'p-hint' },
      k.c.auth === 'expired' || k.c.auth === 'none'
        ? 'Connexion Claude Code expirée : ouvre un terminal, lance « claude », puis tape /login. Le quota reviendra tout seul.'
        : k.c.auth === 'unlimited'
          ? 'Le compte Claude connecté sur ce PC n’a ni limite de session ni limite de semaine à afficher.'
          : 'Quota indisponible pour le moment (API d\'usage injoignable).'),
  ];
}

// ===================================================================== système
// Processeur, mémoire, carte graphique : dans le panneau du réseau (quick.js), plus dans la barre.
function renderStats() {
  const s = S.stats;
  if (!s) return;
  statusToasts(s);
  for (const k of ['cpu', 'ram', 'gpu']) {
    if (s[k] == null) continue;
    hist[k].push(s[k]);
    if (hist[k].length > HISTORY) hist[k].shift();
  }
  const net = $('net-icon');
  setIcon(net, s.net === 'wifi' ? I.wifi : s.net === 'ethernet' ? I.ethernet : I.offline);
  net.classList.toggle('off', s.net === 'none');
  net.title = s.net === 'wifi' ? 'Wi-Fi' : s.net === 'ethernet' ? 'Ethernet' : 'Pas de connexion';
  const b = $('bat');
  b.hidden = !s.battery;
  if (s.battery) {
    const ico = $('bat-ico');
    setIcon(ico, batterySvg(s.battery));
    ico.dataset.level = batteryLevel(s.battery);
    setText('bat-pct', `${s.battery.percent} %`);
    b.title = `Batterie ${s.battery.percent} %${s.battery.charging ? ', branchée' : ''}`;
  }
}

function spark(values, color) {
  const s = svg('svg', { class: 'spark', viewBox: `0 0 ${HISTORY - 1} 100`, preserveAspectRatio: 'none' });
  if (values.length > 1) {
    const off = HISTORY - values.length;
    const pts = values.map((v, i) => `${off + i},${100 - clamp(v, 0, 100)}`).join(' ');
    s.append(svg('polygon', { points: `${off},100 ${pts} ${HISTORY - 1},100`, fill: color }));
    s.append(svg('polyline', { points: pts, stroke: color }));
  }
  return s;
}

// ====================================================================== volume
let lastVol = null;
let volTouched = 0;

function renderVolume() {
  const v = S.volume;
  const el = $('vol-icon');
  setIcon(el, I.speaker(v));
  el.classList.toggle('off', !v || v.muted);
  $('vol-btn').title = v ? `${v.muted ? 'Son coupé' : `Volume ${v.level} %`} — molette : volume` : 'Aucune sortie audio';
  const changed = lastVol && v && (v.level !== lastVol.level || v.muted !== lastVol.muted);
  // Toast seulement pour un changement venu d'ailleurs (touches multimédia, autre app).
  if (changed && Date.now() - volTouched > 900 && island.mode !== 'full' && pop.name !== 'sound') {
    showToast({ icon: I.speaker(v), label: v.muted ? 'Son coupé' : 'Volume', value: v.muted ? 0 : v.level, text: v.muted ? '' : String(v.level) }, 1400);
  }
  lastVol = v;
  updateMasterRows();
}

/** Curseur 0-100 qui ne se laisse pas écraser par les mises à jour pendant qu'on le fait glisser. */
function slider(label, onInput) {
  const r = h('input', { type: 'range', min: '0', max: '100', step: '1', 'aria-label': label });
  r.addEventListener('input', () => {
    r._touched = Date.now();
    r.style.setProperty('--v', `${r.value}%`);
    onInput(Number(r.value));
  });
  return r;
}

function setSlider(r, value, muted) {
  r.classList.toggle('muted', !!muted);
  if (Date.now() - (r._touched || 0) < 700) return;
  r.value = String(value);
  r.style.setProperty('--v', `${value}%`);
}

// Curseurs du volume général (volet et popup son).
const masterRows = new Set();

function masterRow() {
  const value = h('span', { class: 'p-value' });
  const mute = h('button', {
    class: 'icon-btn', 'aria-label': 'Couper le son',
    onclick: () => { volTouched = Date.now(); invoke('volume', { action: 'mute' }); },
  });
  const range = slider('Volume', (v) => {
    volTouched = Date.now();
    setText(value, `${v} %`);
    invoke('volume', { action: 'set', value: v / 100 });
  });
  const row = h('div', { class: 'vol-row' }, mute, range, value);
  row._parts = { mute, range, value };
  masterRows.add(row);
  updateMasterRow(row);
  return row;
}

function updateMasterRow(row) {
  const v = S.volume;
  const { mute, range, value } = row._parts;
  setIcon(mute, I.speaker(v));
  range.disabled = !v;
  if (!v) return;
  setSlider(range, v.level, v.muted);
  if (Date.now() - (range._touched || 0) > 700) setText(value, v.muted ? 'muet' : `${v.level} %`);
}

function updateMasterRows() {
  for (const row of masterRows) {
    if (row.isConnected) updateMasterRow(row);
    else masterRows.delete(row);
  }
}

// ------------------------------------------------------------------- popup son
const mixer = { data: null, key: '', timer: 0 };
const sendAppVolume = throttle((key, level) => invoke('app_volume', { key, level }), 60);

function mixerKey(d) {
  return d ? JSON.stringify([d.devices.map((x) => [x.id, x.default]), d.apps.map((a) => a.key)]) : '';
}

async function refreshMixer() {
  let data;
  try { data = await invoke('audio_mixer'); } catch { return; }
  mixer.data = data;
  if (pop.name !== 'sound') return;
  const key = mixerKey(data);
  if (key === mixer.key) return updateAppRows();
  mixer.key = key;
  renderPop();
  setShape('pop', rectOf($('panel')));
}

function startMixer() {
  clearInterval(mixer.timer);
  refreshMixer();
  mixer.timer = setInterval(refreshMixer, 1500);
}

function stopMixer() {
  clearInterval(mixer.timer);
}

function selectOutput(dev) {
  if (dev.default) return;
  for (const d of mixer.data.devices) d.default = d === dev;
  mixer.key = mixerKey(mixer.data);
  document.querySelectorAll('#panel .dev').forEach((b, i) => b.classList.toggle('on', mixer.data.devices[i] === dev));
  invoke('audio_output', { id: dev.id }).then(refreshMixer);
}

function appRow(a, i) {
  const value = h('span', { class: 'p-value' });
  const ico = h('button', {
    class: 'app-ico', title: 'Couper / rétablir',
    onclick: () => invoke('app_volume', { key: a.key, mute: true }).then(refreshMixer),
  }, a.icon ? h('img', { src: a.icon, alt: '' }) : icon(I.speaker({ level: 60 })));
  const range = slider(`Volume de ${a.name}`, (v) => {
    setText(value, `${v} %`);
    sendAppVolume(a.key, v / 100);
  });
  const row = h('div', { class: 'mix-row', 'data-key': a.key, style: `--i:${i}` },
    ico, h('div', { class: 'mix-main' }, h('span', { class: 'mix-name' }, a.name), range), value);
  row._parts = { range, value };
  updateAppRow(row, a);
  return row;
}

function updateAppRow(row, a) {
  const { range, value } = row._parts;
  row.classList.toggle('muted', a.muted);
  setSlider(range, a.level, a.muted);
  if (Date.now() - (range._touched || 0) > 700) setText(value, a.muted ? 'muet' : `${a.level} %`);
}

function updateAppRows() {
  for (const a of mixer.data?.apps || []) {
    const row = document.querySelector(`.mix-row[data-key="${CSS.escape(a.key)}"]`);
    if (row) updateAppRow(row, a);
  }
}

function soundPanel() {
  const d = mixer.data;
  const link = (label, name) => h('button', { class: 'p-sub link', onclick: () => { closeAll(); invoke('shortcut', { name }); } }, label);
  return [
    h('div', { class: 'p-head' }, h('span', { class: 'p-title' }, 'Son'), link('Paramètres ›', 'sound')),
    masterRow(),
    d && d.devices.length > 0 && [
      h('div', { class: 'p-section' }, 'Sortie'),
      h('div', { class: 'dev-list' }, d.devices.map((dev, i) => h('button', {
        class: `dev${dev.default ? ' on' : ''}`, style: `--i:${i}`, onclick: () => selectOutput(dev),
      }, h('i', { class: 'radio' }), h('span', { class: 'dev-name' }, dev.name)))),
    ],
    d && d.apps.length > 0 && [
      h('div', { class: 'p-section' }, 'Applications'),
      h('div', { class: 'mix-list' }, d.apps.map(appRow)),
    ],
    !d && h('div', { class: 'p-empty' }, 'Lecture des périphériques audio…'),
    h('button', { class: 'p-foot', onclick: () => { closeAll(); invoke('shortcut', { name: 'mixer' }); } }, 'Mélangeur de volume Windows ›'),
  ];
}

// ===================================================================== clavier
function renderKeyboard() {
  const k = S.keyboard;
  const el = $('lang');
  const cur = k?.layouts.find((l) => l.id === k.current);
  el.hidden = !cur;
  if (!cur) return;
  const code = $('lang-code');
  if (code.textContent !== cur.code) {
    // Changement de clavier (souvent un Alt+Maj par mégarde) : visible même si l'indicateur est rangé.
    if (code.textContent) showToast({ icon: I.keyboard, label: `Clavier ${cur.name || cur.code}`, text: cur.code }, 1800);
    code.textContent = cur.code;
    code.classList.remove('bump');
    void code.offsetWidth; // relance l'animation
    code.classList.add('bump');
  }
  el.title = `${cur.name}${cur.detail ? ` — clavier ${cur.detail}` : ''}`;
}

function langPanel() {
  const k = S.keyboard;
  if (!k) return [];
  return [
    h('div', { class: 'p-head' }, h('span', { class: 'p-title' }, 'Clavier'), h('span', { class: 'p-sub' }, 'Win + Espace')),
    h('div', { class: 'kb-list' }, k.layouts.map((l, i) => h('button', {
      class: `kb${l.id === k.current ? ' on' : ''}`, style: `--i:${i}`,
      onclick: () => { invoke('keyboard_layout', { id: l.id }); closePop(); },
    }, h('span', { class: 'code' }, l.code), h('span', { class: 'txt' }, h('b', {}, l.name || l.code), l.detail && h('span', {}, l.detail))))),
    h('button', { class: 'p-foot', onclick: () => { closeAll(); invoke('shortcut', { name: 'keyboard' }); } }, 'Langues et claviers ›'),
  ];
}

// ======================================================================= météo
function weatherNow() {
  const d = S.weather?.data;
  return d?.current ? d : null;
}

function renderWeather() {
  const d = weatherNow();
  const el = $('weather');
  el.hidden = !d || S.config?.show_weather === false;
  if (!d) return;
  const c = d.current;
  setIcon($('w-icon'), weatherSvg(c.weather_code, c.is_day !== 0));
  setText('w-temp', `${Math.round(c.temperature_2m)}°`);
  setText('w-label', S.weather.city || wmo(c.weather_code)[0]);
  el.title = `${S.weather.city ? `${S.weather.city} — ` : ''}${wmo(c.weather_code)[0]}, ${Math.round(c.temperature_2m)}° (ressenti ${Math.round(c.apparent_temperature)}°)`;
}

// Ville de la météo : la position vient de l'adresse IP, fausse sur un réseau d'entreprise (sortie Internet
// ailleurs). La ville choisie ici vaut pour ce réseau ; ailleurs, la position reste automatique (weather.rs).
const wEdit = { open: false, node: null, input: null, list: null, note: null, auto: null, timer: 0, results: [] };

function cityEditor() {
  if (!wEdit.node) {
    wEdit.input = h('input', {
      class: 'w-input', type: 'text', spellcheck: 'false', placeholder: 'Ta ville, par exemple Aix-en-Provence',
      'aria-label': 'Ville pour la météo', oninput: onCityInput,
      onkeydown: (e) => {
        if (e.key === 'Enter' && wEdit.results[0]) chooseCity(wEdit.results[0]);
        if (e.key === 'Escape') { e.stopPropagation(); toggleCityEdit(false); }
      },
    });
    wEdit.list = h('div', { class: 'w-sugg', role: 'listbox' });
    wEdit.note = h('div', { class: 'w-note' });
    wEdit.auto = h('button', { class: 'p-sub link w-auto', onclick: () => chooseCity(null) }, 'Revenir à la position automatique');
    wEdit.node = h('div', { class: 'w-edit' }, wEdit.input, wEdit.list, wEdit.note, wEdit.auto);
  }
  const w = S.weather || {};
  setText(wEdit.note, w.ip_city && w.mode !== 'city'
    ? `Retenue pour ce réseau, où l'adresse IP te place à ${w.ip_city}. Ailleurs, la position reste automatique.`
    : 'La ville choisie servira partout.');
  wEdit.auto.hidden = !w.mode || w.mode === 'auto';
  return wEdit.node;
}

function onCityInput() {
  clearTimeout(wEdit.timer);
  const q = wEdit.input.value.trim();
  if (q.length < 2) return showCities([]);
  wEdit.timer = setTimeout(async () => {
    let list = [];
    try { list = await invoke('weather_search', { query: q }); } catch { /* hors ligne */ }
    if (wEdit.input.value.trim() === q) showCities(list);
  }, 250);
}

function showCities(list) {
  wEdit.results = list;
  wEdit.list.replaceChildren(...list.map((c) => h('button', { class: 'w-opt', role: 'option', onclick: () => chooseCity(c) },
    h('b', null, c.name), h('span', null, [c.region, c.country].filter(Boolean).join(', ')))));
  if (drawer.open) setShape('drawer', rectOf($('drawer')));
}

function chooseCity(c) {
  invoke('weather_choose', { place: c ? { name: c.name, lat: c.lat, lon: c.lon } : null }).catch(() => {});
  wEdit.input.value = '';
  showCities([]);
  toggleCityEdit(false);
}

function toggleCityEdit(on) {
  wEdit.open = on ?? !wEdit.open;
  refreshDrawer('weather');
  if (wEdit.open) requestAnimationFrame(() => wEdit.input.focus());
}

function cityButton(name) {
  return h('button', { class: 'p-title w-city', title: 'Changer de ville', 'aria-expanded': String(wEdit.open), onclick: () => toggleCityEdit() },
    icon(I.pin), name);
}

function weatherCard() {
  const d = weatherNow();
  if (!d) {
    return [
      h('div', { class: 'p-head' }, cityButton('Météo')),
      wEdit.open && cityEditor(),
      h('div', { class: 'p-empty' }, 'Météo indisponible pour le moment.'),
    ];
  }
  const c = d.current;
  const hourFmt = (iso) => `${Number(iso.slice(11, 13))} h`;
  const H = d.hourly || {};
  const hours = [];
  for (let i = 0; i < 13 && i < (H.time || []).length; i += 2) {
    hours.push(h('div', { class: 'w-h' },
      h('span', { class: 'k' }, i === 0 ? 'Maint.' : hourFmt(H.time[i])),
      h('span', { class: 'wi' }, icon(weatherSvg(H.weather_code[i], H.is_day?.[i] !== 0))),
      h('span', { class: 'v' }, `${Math.round(H.temperature_2m[i])}°`),
      h('span', { class: 'pp' }, H.precipitation_probability?.[i] >= 20 ? `${H.precipitation_probability[i]} %` : '')));
  }
  const D = d.daily || {};
  const n = D.temperature_2m_min && D.temperature_2m_max ? Math.min(6, (D.time || []).length) : 0;
  const lo = n ? Math.min(...D.temperature_2m_min.slice(0, n)) : 0;
  const hi = n ? Math.max(...D.temperature_2m_max.slice(0, n)) : 0;
  const span = Math.max(1, hi - lo);
  const dayFmt = new Intl.DateTimeFormat('fr-FR', { weekday: 'long' });
  const days = [];
  for (let i = 0; i < n; i++) {
    const a = D.temperature_2m_min[i];
    const b = D.temperature_2m_max[i];
    const name = i === 0 ? "Aujourd'hui" : dayFmt.format(new Date(`${D.time[i]}T12:00`));
    days.push(h('div', { class: 'w-d' },
      h('span', { class: 'k' }, name.charAt(0).toUpperCase() + name.slice(1)),
      h('span', { class: 'wi' }, icon(weatherSvg(D.weather_code[i]))),
      h('span', { class: 'lo' }, `${Math.round(a)}°`),
      h('div', { class: 'range' }, h('b', { style: `left:${((a - lo) / span) * 100}%;right:${100 - ((b - lo) / span) * 100}%` })),
      h('span', { class: 'hi' }, `${Math.round(b)}°`)));
  }
  return [
    h('div', { class: 'p-head' },
      cityButton(S.weather.city || 'Météo'),
      h('span', { class: 'p-sub' }, D.sunrise ? `Lever ${D.sunrise[0].slice(11)} · coucher ${D.sunset[0].slice(11)}` : '')),
    wEdit.open && cityEditor(),
    h('div', { class: 'w-now' },
      h('span', { class: 'wi' }, icon(weatherSvg(c.weather_code, c.is_day !== 0))),
      h('span', { class: 'w-temp' }, `${Math.round(c.temperature_2m)}°`),
      h('div', { class: 'w-desc' },
        h('b', {}, wmo(c.weather_code)[0]),
        h('span', {}, `Ressenti ${Math.round(c.apparent_temperature)}° · Humidité ${c.relative_humidity_2m} %`),
        h('span', {}, `Vent ${Math.round(c.wind_speed_10m)} km/h`))),
    h('div', { class: 'w-hours' }, hours),
    h('div', { class: 'w-days' }, days),
  ];
}

// ======================================================== barre modulable
// Éléments rangeables : ceux de maxbar (presse-papiers, capture, météo, clavier) et les icônes de notification
// des applications. Chacun est dans la barre (ordre de `config.bar_items`), dans les icônes cachées (la flèche)
// ou masqué (`config.hidden_items`, pour les doublons). On les déplace à la souris : de la barre vers la flèche
// ou le panneau, du panneau vers la barre ou la zone « Masqués », et d'une place à l'autre dans la barre.
const BUILTINS = {
  clip: { el: $('clip-btn'), label: 'Presse-papiers', svg: () => I.clip, run: (a) => openPop('clip', a) },
  snip: { el: $('snip-btn'), label: "Capture d'écran", svg: () => I.snip, run: () => snip() },
  weather: {
    el: $('weather'), label: 'Météo', run: () => openDrawer(),
    svg: () => { const d = weatherNow(); return d ? weatherSvg(d.current.weather_code, d.current.is_day !== 0) : I.globe; },
  },
  lang: {
    el: $('lang'), label: 'Clavier', run: (a) => openPop('lang', a),
    text: () => S.keyboard?.layouts.find((l) => l.id === S.keyboard.current)?.code || '',
  },
};
const DEFAULT_BAR = ['clip', 'snip', 'weather', 'lang'];
const trayKey = (t) => `tray:${t.key}`;
/** Les éléments de maxbar rangés ailleurs que dans la barre attendent ici, avec leurs écouteurs. */
const parking = document.createElement('div');
const barTray = new Map();
const panelTray = new Map();

function layoutOf() {
  return { bar: S.config?.bar_items || DEFAULT_BAR, hidden: S.config?.hidden_items || [] };
}
function placeOf(key) {
  const l = layoutOf();
  return l.hidden.includes(key) ? 'hidden' : l.bar.includes(key) ? 'bar' : 'menu';
}
/** Bouton d'où ouvrir un panneau : l'élément s'il est dans la barre, sinon la flèche des icônes cachées. */
function slotAnchor(key) {
  const el = BUILTINS[key]?.el;
  return el && $('slots').contains(el) && !el.hidden ? el : $('tray-btn');
}

function trayButton(t, map) {
  const key = trayKey(t);
  let b = map.get(key);
  if (!b) {
    b = h('button', { class: 'tray-ico', 'data-slot': key }, h('img', { alt: '', draggable: 'false' }));
    const send = (button) => { if (!drag.justDropped) invoke('tray_click', { id: b._id, button }); };
    b.addEventListener('click', (e) => { if (e.detail <= 1) send('left'); });
    b.addEventListener('dblclick', () => send('double'));
    b.addEventListener('auxclick', (e) => { if (e.button === 1) send('middle'); });
    b.addEventListener('contextmenu', (e) => { e.preventDefault(); send('right'); });
    map.set(key, b);
  }
  b._id = t.id;
  const img = b.firstChild;
  if (img.getAttribute('src') !== t.icon) img.setAttribute('src', t.icon);
  b.title = t.tip || t.app;
  b.setAttribute('aria-label', b.title);
  return b;
}

/** Élément de maxbar affiché dans le panneau (icônes cachées ou masquées). */
const builtinEls = new Map();
function builtinButton(key) {
  const item = BUILTINS[key];
  let b = builtinEls.get(key);
  if (!b) {
    b = h('button', { class: 'tray-ico builtin', 'data-slot': key, title: item.label, 'aria-label': item.label });
    b.addEventListener('click', () => { if (!drag.justDropped) item.run($('tray-btn')); });
    builtinEls.set(key, b);
  }
  if (item.text) setText(b, item.text() || item.label.slice(0, 3));
  else setIcon(b, item.svg());
  return b;
}

/** Tous les éléments rangeables présents en ce moment. */
function slotKeys() {
  const keys = Object.keys(BUILTINS).filter((k) => k !== 'weather' || weatherNow()).filter((k) => k !== 'lang' || S.keyboard?.layouts?.length);
  for (const t of S.tray || []) if (!keys.includes(trayKey(t))) keys.push(trayKey(t));
  return keys;
}

function reorderChildren(parent, nodes) {
  nodes.forEach((n, i) => { if (parent.children[i] !== n) parent.insertBefore(n, parent.children[i] || null); });
  while (parent.children.length > nodes.length) parent.lastChild.remove();
}

/** Barre : les éléments de `bar_items`, dans l'ordre ; les autres vont au parking. */
function renderSlots() {
  if (drag.active) { drag.dirty = true; return; }
  const { bar } = layoutOf();
  const trays = new Map((S.tray || []).map((t) => [trayKey(t), t]));
  const nodes = [];
  for (const key of bar) {
    if (BUILTINS[key]) nodes.push(BUILTINS[key].el);
    else if (trays.has(key)) nodes.push(trayButton(trays.get(key), barTray));
  }
  for (const [key, item] of Object.entries(BUILTINS)) if (!bar.includes(key)) parking.append(item.el);
  for (const [key, b] of barTray) if (!nodes.includes(b)) barTray.delete(key);
  reorderChildren($('slots'), nodes);
  scheduleFit();
  reportDock();
}

const trayUi = {
  grid: h('div', { class: 'tray-grid', 'data-drop': 'menu' }),
  hiddenGrid: h('div', { class: 'tray-grid masked' }),
  hiddenWrap: null,
  toggle: h('button', { class: 'p-sub link tray-masked-btn' }),
  empty: h('div', { class: 'tray-empty' }),
  showHidden: false,
};
trayUi.hiddenWrap = h('div', { class: 'tray-hidden', 'data-drop': 'hidden' },
  h('div', { class: 'tray-hidden-k' }, 'Masqués : ni dans la barre, ni ici'), trayUi.hiddenGrid);
trayUi.toggle.addEventListener('click', () => { trayUi.showHidden = !trayUi.showHidden; renderPop(); popResized(); });

function trayPanel() {
  const keys = slotKeys();
  const trays = new Map((S.tray || []).map((t) => [trayKey(t), t]));
  const button = (k) => (BUILTINS[k] ? builtinButton(k) : trayButton(trays.get(k), panelTray));
  const menu = keys.filter((k) => placeOf(k) === 'menu').map(button);
  const masked = keys.filter((k) => placeOf(k) === 'hidden').map(button);
  for (const [key, b] of panelTray) if (!menu.includes(b) && !masked.includes(b)) panelTray.delete(key);
  const cols = clamp(Math.ceil(Math.sqrt(Math.max(menu.length, 1) * 1.4)), 4, 7);
  trayUi.grid.style.setProperty('--cols', String(cols));
  trayUi.hiddenGrid.style.setProperty('--cols', String(cols));
  menu.forEach((n, i) => n.style.setProperty('--i', String(i)));
  // Mise à jour sur place : réinsérer un élément relancerait son animation d'entrée.
  reorderChildren(trayUi.grid, menu);
  reorderChildren(trayUi.hiddenGrid, masked);
  setText(trayUi.empty, S.config?.tray === false
    ? 'Zone de notification désactivée (option "tray" de la config).'
    : 'Rien ici. Glisse une icône de la barre jusqu’à cette zone pour la ranger.');
  trayUi.empty.hidden = menu.length > 0;
  trayUi.toggle.hidden = masked.length === 0;
  setText(trayUi.toggle, `${trayUi.showHidden ? 'Cacher' : 'Voir'} les masqués (${masked.length})`);
  trayUi.hiddenWrap.hidden = !(trayUi.showHidden && masked.length) && !drag.active;
  return [
    h('div', { class: 'tray-menu', 'data-drop': 'menu' }, trayUi.grid, trayUi.empty),
    h('div', { class: 'tray-foot' },
      h('span', { class: 'tray-hint' }, 'Glisse une icône vers la barre pour la garder en vue.'),
      trayUi.toggle),
    trayUi.hiddenWrap,
  ];
}

// ------------------------------------------------------- glisser-déposer
const drag = { src: null, key: '', active: false, ghost: null, marker: null, x0: 0, y0: 0, pid: 0, target: null, justDropped: false, dirty: false };

function wireDrag() {
  document.addEventListener('pointerdown', (e) => {
    if (e.button !== 0 || drag.src) return;
    const el = e.target.closest?.('#slots > [data-slot], #panel [data-slot]');
    if (!el) return;
    Object.assign(drag, { src: el, key: el.dataset.slot, x0: e.clientX, y0: e.clientY, pid: e.pointerId });
    window.addEventListener('pointermove', dragMove, true);
    window.addEventListener('pointerup', dragUp, true);
    window.addEventListener('pointercancel', dragCancel, true);
  }, true);
}

function dragMove(e) {
  if (!drag.active) {
    if (Math.hypot(e.clientX - drag.x0, e.clientY - drag.y0) < 6) return;
    dragStart();
  }
  const g = drag.ghost;
  g.style.transform = `translate(${e.clientX - g._w / 2}px, ${e.clientY - g._h / 2}px) scale(1.08)`;
  showTarget(dropTarget(e.clientX, e.clientY));
}

function dragStart() {
  drag.active = true;
  try { drag.src.setPointerCapture(drag.pid); } catch { /* déjà relâché */ }
  const r = drag.src.getBoundingClientRect();
  const g = drag.src.cloneNode(true);
  g.removeAttribute('id');
  for (const n of g.querySelectorAll('[id]')) n.removeAttribute('id');
  g.classList.add('drag-ghost');
  g.style.width = `${r.width}px`;
  g.style.height = `${r.height}px`;
  g._w = r.width;
  g._h = r.height;
  root.append(g);
  drag.ghost = g;
  drag.marker = h('i', { class: 'slot-marker' });
  drag.src.classList.add('drag-src');
  root.classList.add('dragging');
  // Le panneau montre la zone « Masqués » le temps du déplacement.
  if (pop.name === 'tray' && trayUi.hiddenWrap.hidden) {
    trayUi.hiddenWrap.hidden = false;
    popResized();
  }
}

/** Où lâcher : la barre (avec la position), les icônes cachées (flèche ou panneau), ou la zone « Masqués ». */
function dropTarget(x, y) {
  const t = document.elementFromPoint(x, y);
  if (!t) return null;
  if (t.closest('#tray-btn')) return { place: 'menu', zone: $('tray-btn') };
  if (pop.name === 'tray' && $('panel').contains(t)) {
    const hiddenZone = t.closest('[data-drop="hidden"]');
    return hiddenZone ? { place: 'hidden', zone: hiddenZone } : { place: 'menu', zone: $('panel') };
  }
  if (!t.closest('.zone.right')) return null;
  const kids = [...$('slots').children].filter((c) => c !== drag.src && c !== drag.marker);
  const before = kids.find((c) => { const r = c.getBoundingClientRect(); return x < r.left + r.width / 2; }) || null;
  return { place: 'bar', before };
}

function showTarget(target) {
  for (const z of document.querySelectorAll('.drop-on')) z.classList.remove('drop-on');
  drag.target = target;
  if (target?.place === 'bar') {
    const slots = $('slots');
    if (drag.marker.nextSibling !== target.before || drag.marker.parentNode !== slots) slots.insertBefore(drag.marker, target.before);
  } else {
    drag.marker.remove();
    target?.zone.classList.add('drop-on');
  }
}

function dragUp() {
  const target = drag.active ? drag.target : null;
  const { key, active } = drag;
  dragEnd();
  if (!active) return;
  // Le clic qui suit le relâchement ne doit pas ouvrir l'élément déplacé.
  drag.justDropped = true;
  setTimeout(() => { drag.justDropped = false; }, 80);
  if (target) moveSlot(key, target);
  else { renderSlots(); if (pop.name === 'tray') { renderPop(); popResized(); } }
}

function dragCancel() {
  const active = drag.active;
  dragEnd();
  if (active) { renderSlots(); if (pop.name === 'tray') { renderPop(); popResized(); } }
}

function dragEnd() {
  window.removeEventListener('pointermove', dragMove, true);
  window.removeEventListener('pointerup', dragUp, true);
  window.removeEventListener('pointercancel', dragCancel, true);
  drag.ghost?.remove();
  drag.marker?.remove();
  drag.src?.classList.remove('drag-src');
  for (const z of document.querySelectorAll('.drop-on')) z.classList.remove('drop-on');
  root.classList.remove('dragging');
  Object.assign(drag, { src: null, key: '', active: false, ghost: null, marker: null, target: null, dirty: false });
}

function moveSlot(key, target) {
  const l = layoutOf();
  const bar = l.bar.filter((k) => k !== key);
  const hidden = l.hidden.filter((k) => k !== key);
  if (target.place === 'bar') {
    const at = target.before ? bar.indexOf(target.before.dataset.slot) : -1;
    bar.splice(at < 0 ? bar.length : at, 0, key);
  } else if (target.place === 'hidden') {
    hidden.push(key);
  }
  S.config = { ...S.config, bar_items: bar, hidden_items: hidden };
  renderSlots();
  if (pop.name === 'tray') { renderPop(); popResized(); }
  invoke('set_layout', { bar, hidden }).catch(() => {});
}

// ============================================================= presse-papiers
const clip = { input: null, copied: 0 };

/** Champ gardé d'un rendu à l'autre, pour ne pas perdre ce qui est en train d'être tapé. */
function clipInput() {
  if (clip.input) return clip.input;
  const input = h('input', {
    class: 'clip-add', type: 'text', spellcheck: 'false', placeholder: 'Ajouter un texte, puis Entrée',
    'aria-label': 'Ajouter un texte au presse-papiers',
    onkeydown: (e) => {
      if (e.key !== 'Enter' || !input.value.trim()) return;
      const text = input.value;
      input.value = '';
      invoke('clip_add', { text }).catch(() => { input.value = text; });
    },
  });
  clip.input = input;
  return input;
}

function clipCopy(it) {
  clip.copied = it.id;
  if (pop.name === 'clip') renderPop();
  invoke('clip_copy', { id: it.id }).then(
    // Le temps de voir « Copié », puis le clavier revient à l'app d'avant : Ctrl + V colle directement.
    () => setTimeout(() => { clip.copied = 0; if (pop.name === 'clip') closePop(); invoke('restore_focus').catch(() => {}); }, 450),
    () => { clip.copied = 0; if (pop.name === 'clip') renderPop(); });
}

function snip() {
  closeAll();
  // Laisser le panneau se refermer : la capture fige l'écran tel qu'il est au moment de l'appel.
  setTimeout(() => invoke('quick_shortcut', { name: 'snip' }), 260);
}

function clipPanel() {
  const items = S.clipboard?.items || [];
  const now = Date.now() / 1000;
  const when = (it, i) => {
    if (clip.copied === it.id) return 'Copié';
    if (i === 0) return 'Dans le presse-papiers';
    return now - it.time < 45 ? "À l'instant" : `Il y a ${duration(now - it.time)}`;
  };
  const row = (it, i) => h('div', {
    class: `clip-item${i === 0 ? ' current' : ''}${clip.copied === it.id ? ' copied' : ''}`,
    role: 'button', tabindex: '0', title: i === 0 ? 'Déjà dans le presse-papiers' : 'Cliquer pour copier',
    onclick: () => clipCopy(it),
    onkeydown: (e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); clipCopy(it); } },
  },
  it.thumb && h('img', { class: 'clip-thumb', src: it.thumb, alt: '' }),
  h('div', { class: 'clip-body' },
    it.kind !== 'image' && h('div', { class: `clip-text${it.kind === 'files' ? ' files' : ''}` }, it.text),
    h('div', { class: 'clip-meta' }, [when(it, i), it.meta].filter(Boolean).join(' · '))),
  h('button', {
    class: 'clip-del', 'aria-label': "Supprimer de l'historique", title: "Supprimer de l'historique",
    onclick: (e) => { e.stopPropagation(); invoke('clip_delete', { id: it.id }); },
  }, '×'));
  return [
    h('div', { class: 'p-head' },
      h('span', { class: 'p-title' }, 'Presse-papiers'),
      h('span', { class: 'p-sub' }, items.length ? `${items.length} élément${items.length > 1 ? 's' : ''}` : '')),
    h('div', { class: 'clip-tools' },
      clipInput(),
      h('button', { class: 'clip-snip', title: "Capture d'écran (Win + Maj + S)", onclick: snip }, icon(I.snip), 'Capture')),
    items.length
      ? h('div', { class: 'clip-list' }, items.map(row))
      : h('div', { class: 'p-empty clip-empty' }, 'Rien de copié pour l’instant. Copie un texte, une image ou des fichiers (Ctrl + C) : ils apparaîtront ici.'),
    items.length > 1 && h('button', { class: 'clip-clear', onclick: () => invoke('clip_clear') }, "Effacer l'historique"),
    h('div', { class: 'clip-note' }, 'Gardé en mémoire jusqu’à la fermeture de maxbar. Les mots de passe copiés depuis un gestionnaire ne sont pas gardés.'),
  ];
}

// ======================================================================= menus
// Menus maxbar, à la place des anciens de Windows : clic droit d'une app du dock (et Win+Alt+chiffre),
// Win+X (et clic droit sur Démarrer), Win+P. Tous se parcourent au clavier (flèches, Entrée, Échap).

/** Ligne de menu : icône, libellé, raccourci éventuel. */
function mnRow(ico, label, onclick, kbd = '', cls = '') {
  return h('button', { class: `mn-row${cls ? ` ${cls}` : ''}`, onclick },
    icon(ico), h('span', { class: 'lbl' }, label), kbd && h('span', { class: 'kbd' }, kbd));
}
const mnSep = () => h('div', { class: 'mn-sep' });
/** Un groupe de lignes, précédé d'un séparateur s'il n'est pas vide. */
const mnGroup = (rows) => (rows.filter(Boolean).length ? [mnSep(), ...rows.filter(Boolean)] : []);

/** Action à confirmer d'un second clic (arrêt, redémarrage...) : le premier arme la ligne et dit quoi faire. */
function armed(b, label, confirmText, act) {
  b.addEventListener('click', () => {
    if (!b.classList.contains('armed')) {
      document.querySelectorAll('#panel .armed').forEach((x) => { x.classList.remove('armed'); setText(x.querySelector('.lbl'), x._label); });
      b._label = label;
      b.classList.add('armed');
      setText(b.querySelector('.lbl'), confirmText);
      return;
    }
    act();
  });
  return b;
}

/** Ouvert au clavier : la première ligne prend le focus, une fois le menu visible (masqué, rien n'est focusable). */
function focusMenu() {
  requestAnimationFrame(() => requestAnimationFrame(() => {
    $('panel').querySelector('.mn-row, .pj.on, .pj, .mn-pw')?.focus({ preventScroll: true });
  }));
}

function onMenuKey(e) {
  if (!['app', 'sys', 'project'].includes(pop.name)) return;
  const k = e.key;
  if (k !== 'ArrowDown' && k !== 'ArrowUp' && k !== 'Home' && k !== 'End') return;
  const items = [...$('panel').querySelectorAll('button:not([disabled])')].filter((b) => b.offsetParent && !b.closest('.mn-vol'));
  if (!items.length) return;
  e.preventDefault();
  const i = items.indexOf(document.activeElement);
  const n = items.length;
  const j = k === 'Home' ? 0 : k === 'End' ? n - 1 : i < 0 ? 0 : (i + (k === 'ArrowDown' ? 1 : -1) + n) % n;
  items[j].focus({ preventScroll: true });
}

// --------------------------------------------------- clic droit d'une app du dock
// Ses fenêtres (toutes, même sur l'autre écran), sa musique et son volume si elle en joue, puis ce qu'on fait
// d'habitude avec : nouvelle fenêtre (privée pour un navigateur), dossiers courants pour l'Explorateur, la
// ramener sur cet écran, réduire ou rouvrir, épingler, ouvrir son dossier, fermer, forcer l'arrêt.
const appMenu = { item: null, extra: null, job: 0, key: '', nodes: null };
const appWins = (item) => (S.tasks?.windows || []).filter((w) => w.key === item.key);
const sameApp = (a, b) => !!a && !!b && (appNorm(a) === appNorm(b) || appStem(a) === appStem(b));
const exeOf = (item) => (/^[a-z]:\\/i.test(item.path || '') ? item.path.split('\\').pop().toLowerCase() : '');
const isExplorer = (item) => exeOf(item) === 'explorer.exe' || item.key.includes('microsoft.windows.explorer');
const isPinned = (item) => !!item.path && (S.config?.pinned || []).some((p) => p.toLowerCase() === item.path.toLowerCase());
const PRIVATE = {
  'chrome.exe': ['--incognito', 'Nouvelle fenêtre de navigation privée'],
  'msedge.exe': ['--inprivate', 'Nouvelle fenêtre InPrivate'],
  'brave.exe': ['--incognito', 'Nouvelle fenêtre privée'],
  'vivaldi.exe': ['--incognito', 'Nouvelle fenêtre privée'],
  'opera.exe': ['--private', 'Nouvelle fenêtre privée'],
  'firefox.exe': ['-private-window', 'Nouvelle fenêtre de navigation privée'],
};
const PLACES = [['Téléchargements', 'shell:Downloads'], ['Documents', 'shell:Personal'], ['Bureau', 'shell:Desktop']];

function openAppMenu(item, el, viaKey = false) {
  if (pop.name === 'app' && pop.anchor === el) return closePop();
  // D'une icône à l'autre : le menu suit, sans se refermer.
  if (pop.name === 'app') { pop.anchor.classList.remove('open'); pop.name = null; }
  appMenu.item = item;
  appMenu.extra = null;
  appMenu.key = '';
  const job = ++appMenu.job;
  const hwnds = appWins(item).map((w) => w.hwnd);
  if (hwnds.length) {
    invoke('app_extra', { hwnds }).then((x) => {
      if (job !== appMenu.job || pop.name !== 'app') return;
      appMenu.extra = x;
      const focused = [...$('panel').querySelectorAll('button')].indexOf(document.activeElement);
      renderPop();
      popResized();
      if (focused >= 0) [...$('panel').querySelectorAll('button')][focused + (x.audio ? 1 : 0)]?.focus({ preventScroll: true });
    }, () => {});
  }
  openPop('app', el).then(() => { if (viaKey && pop.name === 'app') focusMenu(); });
}

function appVolume(a, name) {
  const value = h('span', { class: 'mn-vval' });
  const show = () => {
    setText(value, a.muted ? 'muet' : `${a.level} %`);
    setIcon(mute, I.speaker({ level: a.level, muted: a.muted }));
    mute.classList.toggle('on', a.muted);
    mute.title = a.muted ? 'Rétablir le son' : 'Couper le son';
  };
  const mute = h('button', {
    class: 'mn-mute', 'aria-label': `Couper ou rétablir le son de ${name}`,
    onclick: () => { a.muted = !a.muted; invoke('app_volume', { key: a.key, mute: true }); setSlider(range, a.level, a.muted); show(); },
  });
  const range = slider(`Volume de ${name}`, (v) => { a.level = v; setText(value, `${v} %`); sendAppVolume(a.key, v / 100); });
  setSlider(range, a.level, a.muted);
  show();
  return h('div', { class: 'mn-vol' }, mute, range, value);
}

function appPanel() {
  const item = appMenu.item;
  if (!item) return [];
  const g = geom();
  const wins = appWins(item);
  const media = S.media && (S.media.title || S.media.artist) && sameApp(S.media.app, item.key) ? S.media : null;
  const x = appMenu.extra;
  const key = JSON.stringify([item.key, S.tasks.active, wins.map((w) => [w.hwnd, w.title, w.minimized, w.mon]),
    media && [media.title, media.artist, media.playing], x && [x.killable, !!x.audio], isPinned(item), g.mon]);
  if (key === appMenu.key && appMenu.nodes) return appMenu.nodes;
  appMenu.key = key;

  const info = S.apps?.[item.key] || {};
  const name = info.name || (item.path || '').split(/[\\/]/).pop().replace(/\.(exe|lnk)$/i, '') || 'Application';
  const multi = new Set(Object.values(S.geometry || {}).map((b) => b.mon)).size > 1;
  const minimized = wins.filter((w) => w.minimized);
  const shown = wins.filter((w) => !w.minimized);
  const away = multi && g.mon ? wins.filter((w) => w.mon !== g.mon) : [];
  const anchor = pop.anchor;
  const act = (fn) => () => { closeAll(); fn(); };

  const sub = wins.length
    ? `${wins.length} fenêtre${wins.length > 1 ? 's' : ''}${minimized.length ? ` · ${minimized.length} réduite${minimized.length > 1 ? 's' : ''}` : ''}`
    : 'Épinglée, pas ouverte';
  const head = h('div', { class: 'mn-head' },
    info.icon ? h('img', { src: info.icon, alt: '' }) : h('span', { class: 'mn-letter', style: `background:hsl(${hue(item.key)} 45% 42%)` }, name.charAt(0).toUpperCase()),
    h('div', { class: 'mn-txt' }, h('b', {}, name), h('span', {}, sub)));

  const player = media && h('div', { class: 'mn-media' },
    h('div', { class: 'mn-mtxt' }, h('b', {}, media.title || media.artist), media.title && media.artist && h('span', {}, media.artist)),
    h('button', { class: 'mn-mb', 'aria-label': 'Précédent', onclick: () => mediaAction('prev') }, icon(I.prev)),
    h('button', { class: 'mn-mb play', 'aria-label': media.playing ? 'Pause' : 'Lecture', onclick: () => mediaAction('toggle') }, icon(media.playing ? I.pause : I.play)),
    h('button', { class: 'mn-mb', 'aria-label': 'Suivant', onclick: () => mediaAction('next') }, icon(I.next)));

  const list = wins.slice(0, 8).map((w) => h('div', { class: `mn-win${w.hwnd === S.tasks.active ? ' cur' : ''}${w.minimized ? ' min' : ''}` },
    h('button', { class: 'mn-row', title: w.title, onclick: act(() => invoke('window_show', { hwnd: w.hwnd, minimize: false })) },
      icon(w.minimized ? I.minimize : I.window),
      h('span', { class: 'lbl' }, w.title || name),
      w.minimized && h('span', { class: 'tag' }, 'réduite'),
      away.includes(w) && h('span', { class: 'tag' }, 'autre écran')),
    h('button', { class: 'mn-x', title: 'Fermer cette fenêtre', 'aria-label': `Fermer ${w.title || name}`, onclick: () => invoke('close_window', { hwnd: w.hwnd }) }, icon(I.close))));

  const priv = PRIVATE[exeOf(item)];
  const open = [
    item.path && mnRow(I.newWin, wins.length ? 'Nouvelle fenêtre' : `Ouvrir ${name}`, act(() => launch(item, anchor)), wins.length ? 'Clic molette' : ''),
    priv && mnRow(I.incognito, priv[1], act(() => invoke('run_command', { cmd: `"${item.path}" ${priv[0]}` }).catch(() => {}))),
    ...(isExplorer(item) ? PLACES.map(([label, target]) => mnRow(I.folder, label, act(() => invoke('run_command', { cmd: target }).catch(() => {})))) : []),
  ];
  const manage = [
    away.length && mnRow(I.here, away.length > 1 ? 'Amener ses fenêtres sur cet écran' : 'Amener sur cet écran',
      act(() => away.forEach((w) => invoke('bring_here', { hwnd: w.hwnd })))),
    shown.length && mnRow(I.minimize, shown.length > 1 ? 'Réduire ses fenêtres' : 'Réduire la fenêtre',
      act(() => shown.forEach((w) => invoke('window_show', { hwnd: w.hwnd, minimize: true })))),
    minimized.length && mnRow(I.restore, minimized.length > 1 ? 'Rouvrir les fenêtres réduites' : 'Rouvrir la fenêtre réduite',
      act(() => minimized.forEach((w) => invoke('window_show', { hwnd: w.hwnd, minimize: false })))),
  ];
  const keep = [
    item.path && (isPinned(item)
      ? mnRow(I.unpin, 'Désépingler de la barre', act(() => invoke('toggle_pin', { path: item.path })))
      : mnRow(I.pin, 'Épingler à la barre', act(() => invoke('toggle_pin', { path: item.path })))),
    /^[a-z]:\\/i.test(item.path || '') && mnRow(I.folder, "Ouvrir l'emplacement du fichier", act(() => invoke('launcher_reveal', { id: item.path }).catch(() => {}))),
  ];
  const end = [
    wins.length && mnRow(I.close, wins.length > 1 ? `Fermer les ${wins.length} fenêtres` : 'Fermer la fenêtre',
      act(() => wins.forEach((w) => invoke('close_window', { hwnd: w.hwnd }))), '', 'danger'),
    wins.length && x?.killable && armed(mnRow(I.kill, `Forcer l'arrêt de ${name}`, null, '', 'danger'),
      `Forcer l'arrêt de ${name}`, 'Cliquer encore pour forcer l’arrêt',
      act(() => invoke('kill_app', { hwnds: wins.map((w) => w.hwnd) }).catch(() => showToast({ icon: I.kill, label: "Impossible de forcer l'arrêt" }, 1800)))),
  ];
  const nodes = [
    head,
    player,
    x?.audio && appVolume(x.audio, name),
    list.length && h('div', { class: 'mn-wins' }, list),
    ...mnGroup(open),
    ...mnGroup(manage),
    ...mnGroup(keep),
    ...mnGroup(end),
  ].filter(Boolean);
  appMenu.nodes = nodes;
  return nodes;
}

// ------------------------------------------------------------- Win+X : menu système
function sysPanel() {
  const run = (cmd) => () => { closeAll(); invoke('run_command', { cmd }).catch(() => {}); };
  const sc = (name) => () => { closeAll(); invoke('shortcut', { name }); };
  const launcherMode = (mode) => () => { closePop(); setTimeout(() => window.openLauncher?.(mode), 0); };
  const power = (action, label, ico, guarded) => {
    const b = h('button', { class: `mn-pw${guarded ? ' guarded' : ''}`, title: label, 'aria-label': label }, icon(ico), h('span', { class: 'lbl' }, label));
    const go = () => { closeAll(); invoke('power_action', { action }).catch(() => {}); };
    if (!guarded) b.addEventListener('click', go);
    else armed(b, label, 'Encore ?', go);
    return b;
  };
  return [
    mnRow(I.apps, 'Applications installées', run('ms-settings:appsfeatures')),
    mnRow(I.pulse, 'Gestionnaire des tâches', sc('taskmgr'), 'Ctrl+Maj+Échap'),
    mnRow(I.gear, 'Paramètres', run('ms-settings:'), 'Win+I'),
    mnRow(I.folder, 'Explorateur de fichiers', run('explorer.exe'), 'Win+E'),
    mnRow(I.terminal, 'Terminal', run('wt.exe')),
    mnRow(I.ethernet, 'Réseau et Internet', run('ms-settings:network')),
    mnRow(I.chip, 'Gestionnaire de périphériques', run('devmgmt.msc')),
    mnRow(I.battery, 'Alimentation et batterie', run('ms-settings:powersleep')),
    mnRow(I.info, 'Système', run('ms-settings:about')),
    mnSep(),
    mnRow(I.search, 'Rechercher', launcherMode('search'), 'Win+S'),
    mnRow(I.run, 'Exécuter', launcherMode('run'), 'Win+R'),
    mnRow(I.desktop, 'Afficher le bureau', sc('desktop'), 'Win+D'),
    mnSep(),
    h('div', { class: 'mn-power' },
      power('lock', 'Verrouiller', I.lock, false),
      power('sleep', 'Veille', I.moon, false),
      power('logoff', 'Déconnexion', I.logout, true),
      power('restart', 'Redémarrer', I.restart, true),
      power('shutdown', 'Arrêter', I.power, true)),
  ];
}

// ------------------------------------------------------------------- Win+P : projeter
const project = { mode: null };
const PROJECT_MODES = [['internal', "Écran du PC uniquement"], ['clone', 'Dupliquer'], ['extend', 'Étendre'], ['external', 'Deuxième écran uniquement']];

async function openProject() {
  if (pop.name === 'project') return closePop();
  project.mode = await invoke('display_mode').catch(() => null);
  await openPop('project', $('net-btn'));
  focusMenu();
}

function projectPanel() {
  return [
    h('div', { class: 'p-head' }, h('span', { class: 'p-title' }, 'Projeter'), h('span', { class: 'p-sub' }, 'Win + P')),
    h('div', { class: 'pj-list' }, PROJECT_MODES.map(([mode, label], i) => h('button', {
      class: `pj pj-${mode}${mode === project.mode ? ' on' : ''}`, style: `--i:${i}`,
      onclick: () => {
        closeAll();
        if (mode !== project.mode) invoke('set_display_mode', { mode }).catch(() => showToast({ icon: I.desktop, label: "Affichage inchangé : écran introuvable" }, 2000));
      },
    }, h('span', { class: 'pj-art' }, h('i', {}, mode === 'external' ? '' : '1'), h('i', {}, mode === 'extend' ? '2' : mode === 'clone' ? '1' : mode === 'external' ? '1' : '')),
    h('span', { class: 'pj-name' }, label)))),
    h('button', { class: 'p-foot', onclick: () => { closeAll(); invoke('run_command', { cmd: 'ms-settings:display' }).catch(() => {}); } }, "Paramètres d'affichage ›"),
  ];
}

// ====================================================================== popups
const pop = { name: null, anchor: null, timer: 0, enterTimer: 0 };
const POPS = { tray: trayPanel, sound: soundPanel, lang: langPanel, clip: clipPanel, app: appPanel, sys: sysPanel, project: projectPanel };
// Sujets qui redessinent chaque popup (le popup son se met à jour sur place, voir refreshMixer).
const POP_DEPS = { tray: ['tray', 'config', 'weather', 'keyboard'], sound: [], lang: ['keyboard'], clip: ['clipboard'], app: ['tasks', 'media', 'config', 'apps'], sys: [], project: [] };
/**
 * Popups qui gèrent leur propre état : `prepare` avant le premier rendu, `open` une fois affiché,
 * `close` à la fermeture (y compris quand un autre popup prend sa place).
 */
const POP_HOOKS = {
  sound: { prepare: () => { mixer.key = mixerKey(mixer.data); }, open: startMixer, close: stopMixer },
};

/** À appeler quand le contenu d'un popup change de taille (liste qui s'allonge, section dépliée). */
function popResized() {
  if (!pop.name) return Promise.resolve();
  placePop();
  return setShape('pop', rectOf($('panel')));
}

function renderPop() {
  const el = $('panel');
  const nodes = POPS[pop.name]().flat().filter(Boolean);
  const same = nodes.length === el.children.length && nodes.every((n, i) => el.children[i] === n);
  if (!same) el.replaceChildren(...nodes);
  placePop();
}

function placePop() {
  const el = $('panel');
  const a = pop.anchor.getBoundingClientRect();
  const g = geom();
  const w = el.offsetWidth;
  const left = Math.round(clamp(a.left + a.width / 2 - w / 2, 8, innerWidth - w - 8));
  const top = g.bottom ? g.bar_top - 8 - el.offsetHeight : g.bar_top + g.bar_height + 8;
  el.style.left = `${left}px`;
  el.style.top = `${top}px`;
  el.style.transformOrigin = `${Math.round(a.left + a.width / 2 - left)}px ${g.bottom ? '100%' : '0'}`;
}

async function openPop(name, anchor) {
  hidePeek();
  if (pop.name === name) return closePop();
  if (pop.name) POP_HOOKS[pop.name]?.close?.();
  closeDrawer();
  collapseIsland();
  const el = $('panel');
  if (pop.anchor) pop.anchor.classList.remove('open');
  clearTimeout(pop.timer);
  if (el.classList.contains('open') || el.inert) {
    el.classList.add('instant');
    el.classList.remove('open', 'entering');
    void el.offsetWidth;
  }
  pop.name = name;
  pop.anchor = anchor;
  anchor.classList.add('open');
  el.classList.remove('open');
  el.className = `pop pop-${name}`;
  void el.offsetWidth;
  el.inert = false;
  POP_HOOKS[name]?.prepare?.();
  renderPop();
  await setShape('pop', rectOf(el));
  if (pop.name === name) {
    // Animation des éléments à l'ouverture uniquement, pas à chaque mise à jour.
    requestAnimationFrame(() => el.classList.add('open', 'entering'));
    clearTimeout(pop.enterTimer);
    pop.enterTimer = setTimeout(() => el.classList.remove('entering'), 700);
    POP_HOOKS[name]?.open?.();
  }
}

function closePop() {
  if (!pop.name) return;
  POP_HOOKS[pop.name]?.close?.();
  const el = $('panel');
  pop.anchor.classList.remove('open');
  pop.name = null;
  pop.anchor = null;
  el.classList.remove('open');
  // Encore visible le temps de l'animation : plus aucun clic (un double-clic lancerait l'app deux fois).
  el.inert = true;
  clearTimeout(pop.timer);
  pop.timer = setTimeout(() => {
    if (pop.name) return;
    el.replaceChildren();
    setShape('pop', null);
  }, 230);
}

async function refreshPop(topic) {
  if (!pop.name || !POP_DEPS[pop.name].includes(topic) || drag.active) return;
  renderPop();
  await setShape('pop', rectOf($('panel')));
}

// ======================================================================= volet
const drawer = { open: false, timer: 0, month: null, tick: 0 };
const fmtLong = new Intl.DateTimeFormat('fr-FR', { weekday: 'long', day: 'numeric', month: 'long', year: 'numeric' });
const fmtMonth = new Intl.DateTimeFormat('fr-FR', { month: 'long', year: 'numeric' });

function isoWeek(d) {
  const t = new Date(Date.UTC(d.getFullYear(), d.getMonth(), d.getDate()));
  const day = t.getUTCDay() || 7;
  t.setUTCDate(t.getUTCDate() + 4 - day);
  const y0 = new Date(Date.UTC(t.getUTCFullYear(), 0, 1));
  return Math.ceil(((t - y0) / 86400000 + 1) / 7);
}

function section(id, i, cls) {
  return h('section', { id, class: `d-sec ${cls || 'd-card'}`, style: `--i:${i}` });
}

function headSection() {
  const now = new Date();
  const hm = now.toLocaleTimeString('fr-FR', { hour: '2-digit', minute: '2-digit' });
  const ss = String(now.getSeconds()).padStart(2, '0');
  const date = fmtLong.format(now);
  return [
    h('div', { class: 'd-time' }, h('b', {}, hm), h('span', {}, ss)),
    h('div', { class: 'd-date' }, h('b', {}, date.charAt(0).toUpperCase() + date.slice(1)), ` · semaine ${isoWeek(now)}`),
  ];
}

function calendarCard() {
  const m = drawer.month;
  const first = new Date(m.getFullYear(), m.getMonth(), 1);
  const offset = (first.getDay() + 6) % 7;
  const days = new Date(m.getFullYear(), m.getMonth() + 1, 0).getDate();
  const weeks = Math.ceil((offset + days) / 7);
  const today = new Date();
  const cells = ['lun', 'mar', 'mer', 'jeu', 'ven', 'sam', 'dim'].map((d) => h('span', { class: 'dn' }, d));
  for (let i = 0; i < weeks * 7; i++) {
    const d = new Date(m.getFullYear(), m.getMonth(), 1 - offset + i);
    const cls = ['d'];
    if (d.getMonth() !== m.getMonth()) cls.push('out');
    if (i % 7 >= 5) cls.push('we');
    if (d.toDateString() === today.toDateString()) cls.push('today');
    cells.push(h('span', { class: cls.join(' ') }, String(d.getDate())));
  }
  const nav = (delta) => () => {
    drawer.month = delta ? new Date(m.getFullYear(), m.getMonth() + delta, 1) : new Date(today.getFullYear(), today.getMonth(), 1);
    $('d-cal').replaceChildren(...calendarCard());
  };
  const title = fmtMonth.format(m);
  return [
    h('div', { class: 'p-head' },
      h('button', { class: 'p-title', onclick: nav(0), title: "Revenir à aujourd'hui" }, title.charAt(0).toUpperCase() + title.slice(1)),
      h('div', { class: 'cal-nav' },
        h('button', { class: 'icon-btn', 'aria-label': 'Mois précédent', onclick: nav(-1) }, icon(I.chevL)),
        h('button', { class: 'icon-btn', 'aria-label': 'Mois suivant', onclick: nav(1) }, icon(I.chevR)))),
    h('div', { class: 'cal' }, cells),
  ];
}

function soundCard() {
  return [
    h('div', { class: 'p-head' },
      h('span', { class: 'p-title' }, 'Son'),
      h('button', { class: 'p-sub link', onclick: () => openPop('sound', $('vol-btn')) }, 'Sortie et applications ›')),
    masterRow(),
  ];
}

function actionsSection() {
  const act = (label, ico, name) => h('button', { class: 'act', onclick: () => { closeAll(); invoke('shortcut', { name }); } }, icon(ico), label);
  const t = liveTimer();
  const start = (min) => { invoke('timer_set', { seconds: min * 60 }); closeAll(); };
  return [
    h('div', { class: 'd-timers' },
      h('span', { class: 'd-timers-k' }, icon(I.timer), t ? `Minuteur : ${clockText(timerLeft(t))}` : 'Minuteur'),
      t
        ? h('button', { class: 'd-timer stop', onclick: () => invoke('timer_set', { seconds: 0 }) }, 'Arrêter')
        : [5, 15, 25, 45].map((m) => h('button', { class: 'd-timer', title: `Minuteur de ${m} minutes dans l'îlot`, onclick: () => start(m) }, `${m} min`))),
    h('button', { class: 'act', onclick: () => openPop('quick', $('net-btn')) }, icon(I.toggles), 'Réglages rapides'),
    act('Paramètres', I.gear, 'settings'),
    act('Tâches', I.pulse, 'taskmgr'),
    act('Centre Windows', I.bell, 'notifications'),
  ];
}

function renderDrawer() {
  const el = $('drawer');
  const secs = [
    [section('d-head', 0, 'd-head'), headSection],
    [section('d-notifs', 1), notifCard],
    [section('d-claude', 2), claudeCard],
    [section('d-weather', 3), weatherCard],
    [section('d-cal', 4), calendarCard],
    [section('d-sound', 5), soundCard],
    [section('d-actions', 6, 'actions'), actionsSection],
  ];
  el.replaceChildren(...secs.map(([node, fn]) => { node.replaceChildren(...fn().flat().filter(Boolean)); return node; }));
}

function tickDrawer() {
  clearTimeout(drawer.tick);
  if (!drawer.open) return;
  const head = document.getElementById('d-head');
  if (head) head.replaceChildren(...headSection());
  drawer.tick = setTimeout(tickDrawer, 1000 - (Date.now() % 1000) + 10);
}

async function openDrawer() {
  if (drawer.open) return closeDrawer();
  hidePeek();
  closePop();
  collapseIsland();
  clearTimeout(drawer.timer);
  drawer.open = true;
  notes.unread = 0;
  renderNotifBadge();
  const now = new Date();
  drawer.month = new Date(now.getFullYear(), now.getMonth(), 1);
  const el = $('drawer');
  el.classList.remove('open');
  renderDrawer();
  $('clock').classList.add('open');
  await setShape('drawer', rectOf(el));
  if (drawer.open) requestAnimationFrame(() => el.classList.add('open'));
  tickDrawer();
}

function closeDrawer() {
  if (!drawer.open) return;
  drawer.open = false;
  wEdit.open = false;
  clearTimeout(drawer.tick);
  $('clock').classList.remove('open');
  const el = $('drawer');
  el.classList.remove('open');
  clearTimeout(drawer.timer);
  drawer.timer = setTimeout(() => {
    if (drawer.open) return;
    el.replaceChildren();
    setShape('drawer', null);
  }, 340);
}

function refreshDrawer(topic) {
  if (!drawer.open) return;
  const map = {
    weather: ['d-weather', weatherCard], claude: ['d-claude', claudeCard],
    notifications: ['d-notifs', notifCard], config: ['d-notifs', notifCard], timer: ['d-actions', actionsSection],
  };
  const m = map[topic];
  const node = m && document.getElementById(m[0]);
  if (!node) return;
  node.replaceChildren(...m[1]().flat().filter(Boolean));
  setShape('drawer', rectOf($('drawer')));
}

function closeAll() {
  hidePeek();
  hideMinTip();
  closePop();
  closeDrawer();
  collapseIsland();
}

// ===================================================================== horloge
const fmtTime = () => new Intl.DateTimeFormat('fr-FR', S.config?.clock_seconds
  ? { hour: '2-digit', minute: '2-digit', second: '2-digit' } : { hour: '2-digit', minute: '2-digit' });
const fmtDate = new Intl.DateTimeFormat('fr-FR', { weekday: 'short', day: 'numeric', month: 'short' });
let clockTimer = 0;
function tickClock() {
  const now = new Date();
  setText('time', fmtTime().format(now));
  setText('date', fmtDate.format(now));
  clearTimeout(clockTimer);
  const step = S.config?.clock_seconds ? 1000 : 60000;
  clockTimer = setTimeout(tickClock, step - (now.getTime() % step) + 20);
}

// ================================================================== événements
function applyConfig() {
  const c = S.config;
  if (!c) return;
  document.documentElement.style.setProperty('--alpha', String(c.opacity ?? 0.72));
  applyGeometry();
  tickClock();
}

const RENDER = {
  config: () => { applyConfig(); renderDock(); renderMedia(); renderStats(); renderWeather(); renderSlots(); renderNotifBadge(); },
  geometry: () => { applyGeometry(); renderDock(); reroute(); },
  pins: renderDock,
  tasks: () => { const fresh = newlyMinimized(); renderDock(); reroute(); refreshPeek(); if (fresh.length) greetMinimized(fresh); },
  apps: renderDock,
  media: () => { renderMedia(); renderLive(); },
  art: renderArt,
  stats: renderStats,
  claude: renderClaude,
  weather: renderWeather,
  volume: renderVolume,
  keyboard: renderKeyboard,
  tray: renderSlots,
  clipboard: () => {},
  call: renderCall,
  notifications: onNotifications,
  privacy: tickLive,
  timer: tickLive,
};

function apply(topic, payload) {
  S[topic] = payload ?? (topic in EMPTY ? EMPTY[topic] : null);
  RENDER[topic]();
  scheduleFit();
  refreshPop(topic);
  refreshDrawer(topic);
}

function wire() {
  // Clic sur Démarrer, loupe et réseau : câblés par launcher.js et quick.js.
  $('start').addEventListener('contextmenu', (e) => { e.preventDefault(); if (pop.name === 'sys') closePop(); else openPop('sys', $('start')); });
  $('dock').addEventListener('keydown', onDockKey);
  document.addEventListener('keydown', onMenuKey);
  $('peek').addEventListener('click', () => { closeAll(); invoke('shortcut', { name: 'desktop' }); });
  // Aperçus des fenêtres : restent ouverts tant que la souris passe de l'icône aux cartes.
  $('wpeek').addEventListener('mouseenter', () => clearTimeout(peek.hideTimer));
  $('wpeek').addEventListener('mouseleave', peekLeave);
  $('tray-btn').addEventListener('click', () => { if (!drag.justDropped) openPop('tray', $('tray-btn')); });
  for (const [key, item] of Object.entries(BUILTINS)) item.el.addEventListener('click', (e) => { if (!drag.justDropped) item.run(e.currentTarget); });
  wireDrag();
  $('clock').addEventListener('click', openDrawer);
  $('clock').addEventListener('contextmenu', (e) => { e.preventDefault(); if (!drawer.open) openDrawer(); });
  $('vol-btn').addEventListener('click', () => openPop('sound', $('vol-btn')));
  $('vol-btn').addEventListener('contextmenu', (e) => { e.preventDefault(); closeAll(); invoke('shortcut', { name: 'mixer' }); });
  $('status').addEventListener('wheel', (e) => {
    e.preventDefault();
    invoke('volume', { action: 'step', value: e.deltaY < 0 ? 0.02 : -0.02 });
  }, { passive: false });
  for (const id of ['weather', 'clock', 'lang']) {
    $(id).addEventListener('keydown', (e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); $(id).click(); } });
  }

  const isl = $('island');
  isl.addEventListener('click', (e) => {
    if (e.target.closest('[data-media]') || e.target.closest('button') || island.mode === 'call') return;
    if (island.mode === 'alert') openAlert();
    else if (island.mode === 'compact') expandIsland();
    else if (island.mode === 'full') collapseIsland();
    else if (island.mode === 'live' && liveTimer()) toggleTimer();
  });
  isl.addEventListener('mouseenter', () => {
    if (island.peek) { island.peek = false; clearTimeout(island.peekTimer); }
    // Une notification survolée reste le temps de la lire.
    if (island.mode === 'alert') { notes.hover = true; clearTimeout(notes.timer); }
  });
  isl.addEventListener('mouseleave', () => { if (notes.hover) { notes.hover = false; armAlert(); } });
  $('a-close').addEventListener('click', (e) => { e.stopPropagation(); closeAlert(); });
  isl.addEventListener('wheel', (e) => {
    e.preventDefault();
    invoke('volume', { action: 'step', value: e.deltaY < 0 ? 0.02 : -0.02 });
  }, { passive: false });
  isl.querySelectorAll('[data-media]').forEach((b) => b.addEventListener('click', () => mediaAction(b.dataset.media)));
  $('c-accept').addEventListener('click', () => callAction('accept'));
  $('c-decline').addEventListener('click', () => callAction('decline'));

  // Raccourcis Windows repris par maxbar (winkey.rs) : ils ouvrent maxbar, plus l'ancienne interface.
  listen('hotkey', (e) => {
    const { action, label, index } = e.payload || {};
    if (label !== LABEL) return;
    if (action === 'caps') showToast({ icon: I.caps, label: e.payload.on ? 'Verr. Maj activée' : 'Verr. Maj désactivée' }, 1600);
    else if (action === 'quick') openPop('quick', $('net-btn'));
    else if (action === 'drawer' || action === 'agenda') { if (!drawer.open) openDrawer(); }
    else if (action === 'clip') BUILTINS.clip.run(slotAnchor('clip'));
    else if (action === 'tray') openPop('tray', $('tray-btn'));
    else if (action === 'sound') { if (pop.name !== 'sound') openPop('sound', $('vol-btn')); }
    else if (action === 'sysmenu') { if (pop.name === 'sys') closePop(); else openPop('sys', $('start')).then(focusMenu); }
    else if (action === 'project') openProject();
    else if (action === 'docknav') dockNav();
    else if (action === 'lang-single') {
      const cur = S.keyboard?.layouts.find((l) => l.id === S.keyboard.current);
      showToast({ icon: I.keyboard, label: 'Un seul clavier installé', text: cur?.code || '' }, 1600);
    } else if (action === 'dock') {
      const { head, tail } = dockModel();
      const item = [...head, ...tail][index];
      if (!item) return;
      const el = dockEls.get(item.key);
      const mode = e.payload.mode || 'open';
      if (mode === 'new') { if (item.path) launch(item, el); else onAppClick(item, el); }
      else if (mode === 'next') cycleApp(item, el);
      else if (mode === 'menu') { if (el) { el.focus({ preventScroll: true }); openAppMenu(item, el, true); } }
      else onAppClick(item, el);
    }
  });

  document.addEventListener('mousedown', (e) => {
    const t = e.target;
    // Panneau des icônes cachées ouvert : on peut y glisser une icône de la barre.
    const dragFromBar = pop.name === 'tray' && t.closest?.('#slots');
    if (pop.name && !$('panel').contains(t) && !pop.anchor.contains(t) && !dragFromBar) closePop();
    if (drawer.open && !$('drawer').contains(t) && !$('clock').contains(t) && !$('weather').contains(t)) closeDrawer();
    if (island.expanded && !isl.contains(t)) collapseIsland();
  });
  // Échap : tout se referme et le clavier revient à la fenêtre d'avant (menu ou dock ouverts au clavier).
  document.addEventListener('keydown', (e) => {
    if (e.key !== 'Escape') return;
    const back = !!pop.name || drawer.open || !!document.activeElement?.closest?.('#dock');
    closeAll();
    if (document.activeElement?.closest?.('#dock')) document.activeElement.blur();
    if (back) invoke('restore_focus').catch(() => {});
  });
  document.addEventListener('contextmenu', (e) => e.preventDefault());
  window.addEventListener('blur', closeAll);
  window.addEventListener('resize', () => { layoutIsland(); scheduleFit(); if (pop.name) placePop(); reportDock(); });
  // Progression du morceau : uniquement quand l'îlot est déployé et qu'une lecture est en cours.
  setInterval(() => { if (island.mode === 'full' && S.media?.playing) tickMedia(); }, 1000);
}

// Battement pour le chien de garde (watchdog.rs) : la page tourne et ses images sont réellement dessinées.
// Une image demandée toutes les 2 s suffit ; si l'affichage meurt, le compteur cesse d'avancer.
function heartbeat() {
  let frames = 0;
  let pending = false;
  setInterval(() => {
    if (!pending) {
      pending = true;
      requestAnimationFrame(() => { pending = false; frames++; });
    }
    invoke('heartbeat', { visible: document.visibilityState === 'visible', frames }).catch(() => {});
  }, 2000);
}

async function init() {
  heartbeat();
  wire();
  const received = new Set();
  await Promise.all(TOPICS.map((t) => listen(t, (e) => { received.add(t); apply(t, e.payload); })));
  const snap = await invoke('snapshot');
  for (const t of TOPICS) if (t in snap && !received.has(t)) apply(t, snap[t]);
  applyGeometry();
  tickClock();
  scheduleFit();
  requestAnimationFrame(() => document.body.classList.add('ready'));
}

init();
