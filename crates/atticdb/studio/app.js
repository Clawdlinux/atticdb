'use strict';
const { groupOf, filterGraph, layoutGraph, pickLinks } = globalThis.atticGraph;
// AtticDB studio: a read-only page over the studio bridge on 127.0.0.1. Started with --allow-forget, it can also
// forget sessions and fact keys, after a confirm step, edit a fact's value as a new revision, and flip the switches
// that pause an app's capture.
// Every store value (content, keys, agent and session names) is untrusted text. It reaches the page only
// through text nodes and attribute values: never as markup, never in a class, tag or attribute name, and
// in a URL only as a query parameter built with URLSearchParams.

const SECRET_KEY = 'atticdb-studio-secret';
const EIGHT_MIB = 8388608;
const PAGE = 50;
const SKIP_EMPTY = 20; // a page can come back empty at the visit cap; ask again this many times in a row

// ---------- the secret: from the link's fragment into sessionStorage, then out of the address bar ----------
function takeSecret() {
  if (!location.hash.startsWith('#k=')) return;
  const m = /^#k=([0-9A-Za-z]{1,128})$/.exec(location.hash);
  if (m) {
    try { sessionStorage.setItem(SECRET_KEY, m[1]); } catch (e) { /* no storage: calls go without it and get a 401 */ }
  }
  history.replaceState(null, '', location.pathname + location.search);
}
takeSecret();

class ApiError extends Error {
  constructor(status, code, detail) { super(code); this.status = status; this.code = code; this.detail = detail || ''; }
}

// GET /api/<route>, with the secret as X-Atticdb-Studio. A 401 forgets the secret. An empty string is a value: the
// store takes empty agent and session names, and a cursor past one must keep both halves.
async function api(route, params) {
  const query = new URLSearchParams();
  for (const [k, v] of Object.entries(params || {})) if (v !== undefined && v !== null) query.set(k, String(v));
  const qs = query.toString();
  return call(route, qs ? '?' + qs : '', null);
}
// POST /api/<route> with a JSON body. The JSON type makes a browser ask first for any other origin, and the studio
// never answers that, so only this page can send it.
const post = (route, body) => call(route, '', JSON.stringify(body));
async function call(route, qs, body) {
  const headers = {};
  let secret = null;
  try { secret = sessionStorage.getItem(SECRET_KEY); } catch (e) { secret = null; }
  if (secret) headers['X-Atticdb-Studio'] = secret;
  const init = { headers, cache: 'no-store', credentials: 'omit', redirect: 'error', referrerPolicy: 'no-referrer' };
  if (body !== null) {
    headers['Content-Type'] = 'application/json';
    Object.assign(init, { method: 'POST', body });
  }
  let res;
  let text;
  try {
    res = await fetch('/api/' + route + qs, init);
    // a body cut off in transfer fails here too
    text = await res.text();
  } catch (e) {
    throw new ApiError(0, 'offline');
  }
  if (res.status === 401) {
    try { sessionStorage.removeItem(SECRET_KEY); } catch (e) { /* nothing to clear */ }
    throw new ApiError(401, 'unauthorized');
  }
  if (!res.ok) {
    let body = null;
    try { body = JSON.parse(text); } catch (e) { body = null; }
    const code = body && typeof body.error === 'string' ? body.error : 'http';
    throw new ApiError(res.status, code, body && typeof body.message === 'string' ? body.message : '');
  }
  if (route === 'metrics') return text;
  try { return JSON.parse(text); } catch (e) { throw new ApiError(res.status, 'bad_json'); }
}

// ---------- DOM: elements from code, text from data ----------
function h(tag, props, ...kids) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(props || {})) {
    if (v === undefined || v === null || v === false) continue;
    if (k === 'class') el.className = v;
    else if (k === 'on') for (const [type, fn] of Object.entries(v)) el.addEventListener(type, fn);
    else el.setAttribute(k, v === true ? '' : String(v));
  }
  return add(el, kids);
}
function put(el, ...kids) { el.replaceChildren(); return add(el, kids); }
function add(el, kids) {
  for (const kid of [kids].flat(Infinity)) if (kid !== undefined && kid !== null && kid !== false) el.append(kid);
  return el;
}
const SVG = 'http://www.w3.org/2000/svg';
function svg(tag, attrs, ...kids) {
  const el = document.createElementNS(SVG, tag);
  for (const [k, v] of Object.entries(attrs || {})) el.setAttribute(k, String(v));
  return add(el, kids);
}
const code = (t) => h('code', null, t);
const fig = (t, cls) => h('span', { class: cls ? 'fig ' + cls : 'fig' }, t);
// An agent or session name. The store takes an empty one, which shows as a muted placeholder, never as nothing.
const nameOf = (t) => (t === '' ? h('span', { class: 'muted' }, '(empty)') : t);
const byId = (id) => document.getElementById(id);
// A turn can hold 4 MiB with no space, and the browser takes over 30 s to wrap 2 MiB of that. A row shows 2 lines,
// so it gets the first 1,000 characters. A full view of text past 10,000 characters gets a break point every 32
// characters of a run longer than 64, at a grapheme boundary. Shorter text renders as written.
const preview = (t) => (t.length > 1000 ? t.slice(0, 1000) : t);
const graphemes = Intl.Segmenter ? new Intl.Segmenter(undefined, { granularity: 'grapheme' }) : null;
// The end of a chunk of run from i, a grapheme boundary: the first boundary at or past i + 32, so a letter keeps its
// marks and an emoji sequence stays whole. Below U+0300 on both sides there always is one, and the segmenter only
// reads a window from i, never the whole run.
function chunkEnd(run, i) {
  const j = i + 32;
  if (j >= run.length) return run.length;
  if (run.charCodeAt(j - 1) < 0x300 && run.charCodeAt(j) < 0x300) return j;
  if (!graphemes) return /[\uDC00-\uDFFF]/.test(run[j]) ? j + 1 : j;
  for (let size = 64; ; size *= 2) {
    const win = run.slice(i, i + size);
    const s = graphemes.segment(win).containing(32);
    const end = s.index === 32 ? 32 : s.index + s.segment.length;
    // a grapheme that reaches the window's end may go on past it
    if (end < win.length || i + size >= run.length) return i + end;
  }
}
function breakable(t) {
  if (t.length <= 10000) return t;
  const out = [];
  let from = 0;
  for (const m of t.matchAll(/\S{65,}/g)) {
    if (m.index > from) out.push(t.slice(from, m.index));
    const run = m[0];
    for (let i = 0; i < run.length;) {
      const j = chunkEnd(run, i);
      if (i) out.push(h('wbr'));
      out.push(run.slice(i, j));
      i = j;
    }
    from = m.index + run.length;
  }
  if (from < t.length) out.push(t.slice(from));
  return out;
}

// Hash routes: #/<screen>?<params>. The screen name comes from a fixed table; store values ride in params.
function href(screen, params) {
  const qs = params ? new URLSearchParams(params).toString() : '';
  return '#/' + screen + (qs ? '?' + qs : '');
}

// ---------- figures and times ----------
const NUM = new Intl.NumberFormat('en-US');
const n = (x) => (Number.isFinite(x) ? NUM.format(x) : '-');
const count = (x, one, many) => `${n(x)} ${x === 1 ? one : many || one + 's'}`;
function size(b) {
  if (b < 1024) return `${n(b)} B`;
  if (b < 1048576) return `${(b / 1024).toFixed(1)} KiB`;
  return `${(b / 1048576).toFixed(1)} MiB`;
}
const ms3 = (ns) => (Number.isFinite(ns) ? (ns / 1e6).toFixed(3) : '-');
const TIME = new Intl.DateTimeFormat(undefined, { hour: '2-digit', minute: '2-digit', hourCycle: 'h23' });
const DAY = new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric' });
const DAY_Y = new Intl.DateTimeFormat(undefined, { year: 'numeric', month: 'short', day: 'numeric' });
const FULL = new Intl.DateTimeFormat(undefined, { dateStyle: 'medium', timeStyle: 'medium' });
// commit_time_ns is past 2^53, so JSON gives a rounded number: fine for a local time, never sent back
const dateOf = (ns) => new Date(Number(ns) / 1e6);
function daysAgo(d) {
  const a = new Date(); a.setHours(0, 0, 0, 0);
  const b = new Date(d.getTime()); b.setHours(0, 0, 0, 0);
  return Math.round((a - b) / 864e5);
}
function dayName(d) {
  const k = daysAgo(d);
  if (k === 0) return 'Today';
  if (k === 1) return 'Yesterday';
  return (d.getFullYear() === new Date().getFullYear() ? DAY : DAY_Y).format(d);
}
function when(ns) {
  const d = dateOf(ns);
  return (daysAgo(d) === 0 ? '' : dayName(d) + ' ') + TIME.format(d);
}
function whenWords(ns) {
  const d = dateOf(ns);
  const k = daysAgo(d);
  return (k === 0 ? 'today' : k === 1 ? 'yesterday' : 'on ' + dayName(d)) + ' at ' + TIME.format(d);
}
function ago(ns) {
  const min = Math.max(0, Math.round((Date.now() - Number(ns) / 1e6) / 6e4));
  if (min < 1) return 'just now';
  if (min < 60) return `${min} min ago`;
  const hr = Math.round(min / 60);
  return hr < 48 ? `${hr} h ago` : `${Math.round(hr / 24)} days ago`;
}
const timeCell = (ns) => h('span', { class: 'time', title: FULL.format(dateOf(ns)) }, when(ns));

// ---------- block states: loading, empty, error ----------
function busy(el, rows) {
  el.setAttribute('aria-busy', 'true');
  put(el, ...Array.from({ length: rows }, () => h('div', { class: 'sk-row', 'aria-hidden': 'true' }, h('span', { class: 'sk sk-lsn' }),
    h('div', null, h('span', { class: 'sk' }), h('span', { class: 'sk line short' })), h('span', { class: 'sk sk-agent' }), h('span', { class: 'sk' }))));
}
function done(el) { el.removeAttribute('aria-busy'); return el; }
function empty(el, ...lines) {
  put(done(el), h('div', { class: 'state' }, lines.map((line) => (line instanceof Element ? line : h('p', null, line)))));
}
function errorText(err) {
  if (err.status === 401) return ['This link is out of date. Open the link ', code('atticdb studio'), ' printed.'];
  if (err.code === 'store_unreachable') return [`Couldn't reach the store${err.detail ? ': ' + err.detail : ''}. `, storeHint('unreachable')];
  if (err.code === 'store_unauthorized') return ["The store refused the studio's token. Run ", code('atticdb studio'), ' again with a token it takes.'];
  if (err.code === 'store_timeout') return ['The store took more than 10 s to answer. ', storeHint('timeout')];
  if (err.code === 'offline') return ['The studio stopped answering. Run ', code('atticdb studio'), ' again and open the link it prints.'];
  if (err.code === 'invalid_input') return [`The store refused the request${err.detail ? ': ' + err.detail : ''}.`];
  return [`The studio answered ${err.status || 'nothing'}${err.code !== 'http' ? ' ' + err.code : ''}${err.detail ? ': ' + err.detail : ''}.`];
}
// What to do about a store the studio can't reach in time. A home studio starts the home server itself, so that
// server's log tells why it is down. Any other store runs by hand. Filled in once /api/info has answered.
function storeHint(kind) {
  const hint = h('span');
  infoReady.then((info) => {
    const log = info && info.store === 'home' && info.home ? code(`${info.home}/data/serve.log`) : null;
    const serve = code('atticdb serve --config <path> --data-dir <dir>');
    if (kind === 'unreachable') put(hint, ...(log ? ['The studio starts the home server itself. Its log may say more: ', log, '. Then retry.'] : ['Start it with ', serve, ', then retry.']));
    else if (kind === 'timeout') put(hint, ...(log ? ["The home server's log may say why: ", log, '. Then retry.'] : ['Check the server you started with ', serve, ', then retry.']));
    else put(hint, ...(log ? ['See ', log, '.'] : ['Start it with ', serve, '.']));
  });
  return hint;
}
// Whether the store holds a forget. Its counts then include forgotten records.
const anyForgotten = (s) => (s.forgotten_sessions || 0) + (s.forgotten_fact_keys || 0) + (s.forgotten_lsns || 0) > 0;
const statsRefused = (err) => err instanceof ApiError && (err.status === 403 || err.status === 404);
const STATS_REFUSED = 'This store does not share its stats over its URL. A home or data dir studio shows them.';
function errorShort(err) {
  if (err.status === 401) return errorText(err);
  if (err.code === 'store_unreachable') return ["Couldn't reach the store. ", storeHint('short')];
  if (err.code === 'store_unauthorized') return ["The store refused the studio's token."];
  if (err.code === 'store_timeout') return ['The store is not answering in time.'];
  if (err.code === 'offline') return ['The studio stopped answering.'];
  return ["Couldn't load this screen."];
}
function failed(el, err) {
  if (!(err instanceof ApiError)) throw err;
  put(done(el), h('div', { class: 'state error', role: 'alert' }, h('p', null, errorText(err)),
    err.status === 401 ? null : h('button', { class: 'text-btn', type: 'button', on: { click: redraw } }, 'Retry')));
}
const nothingSaved = () => ['Nothing saved yet. Connect an agent with ', code('atticdb connect vscode'), ' or ', code('atticdb connect copilot'), ', then ask it to remember something.'];

// ---------- the shell: scope, nav, phone menu ----------
const STORE_NAME = { home: 'Home', data_dir: 'Data dir', url: 'URL' };
const infoReady = api('info').then((info) => {
  // a studio on --url with a token file does not know its tenant's name
  byId('scope-tenant').textContent = info.tenant || '-';
  byId('scope-store').textContent = Object.hasOwn(STORE_NAME, info.store) ? STORE_NAME[info.store] : info.store;
  // a line may break before any slash of the path
  if (info.home) put(byId('scope-path'), info.home.split('/').map((part, i) => (i ? [h('wbr'), '/' + part] : part)));
  byId('version').textContent = `atticdb ${info.version}. ${info.forget === true ? 'Forget, edit and pause are on.' : 'Read only.'}`;
  return info;
}, () => null);

const app = byId('app');
const menuOpen = byId('menu-open');
function setMenu(open) {
  if (app.classList.contains('menu-open') === open) return;
  app.classList.toggle('menu-open', open);
  document.documentElement.classList.toggle('lock', open);
  menuOpen.setAttribute('aria-expanded', String(open));
  // the open menu covers the page, so focus stays in it
  for (const el of [byId('main'), document.querySelector('.topbar')]) el.inert = open;
  if (open) byId('menu-close').focus(); else menuOpen.focus({ preventScroll: true });
}
menuOpen.addEventListener('click', () => setMenu(true));
byId('menu-close').addEventListener('click', () => setMenu(false));
addEventListener('keydown', (e) => { if (e.key === 'Escape') setMenu(false); });
for (const a of document.querySelectorAll('.nav-item')) a.addEventListener('click', () => setMenu(false));
matchMedia('(min-width: 961px)').addEventListener('change', (e) => { if (e.matches) setMenu(false); });

// `title` is text, or the element nameOf gives for an empty name.
function titleRow(main, title, crumbs) {
  const text = typeof title === 'string' ? title : title.textContent;
  const finding = h('p', { class: 'finding quiet' }, h('span', { class: 'sk line', 'aria-hidden': 'true' }));
  const heading = h('h1', { tabindex: '-1' }, title);
  main.append(h('header', { class: 'title-row' },
    h('div', { class: 'title-main' },
      crumbs ? h('nav', { class: 'crumbs', 'aria-label': 'Breadcrumb' }, crumbs.map((c, i) => [i ? h('span', { 'aria-hidden': 'true' }, '/') : null, c])) : null,
      heading, finding),
    h('div', { class: 'title-side' },
      h('span', { class: 'stamp' }, 'Loaded ' + TIME.format(new Date())),
      h('button', { class: 'btn', type: 'button', on: { click: redraw } }, 'Refresh'))));
  document.title = `${text} · atticdb studio`;
  byId('topbar-screen').textContent = text;
  return finding;
}
function say(finding, ...parts) { finding.classList.remove('quiet'); put(finding, ...parts.flat(Infinity)); }
function note(finding, ...parts) { finding.classList.add('quiet'); put(finding, ...parts.flat(Infinity)); }

function card(title, aside, cls) {
  const heading = h('h2', null, title);
  const head = h('header', { class: 'card-head' }, heading, aside || null);
  const body = h('div', { class: 'card-body' });
  return { el: h('section', { class: cls ? 'card ' + cls : 'card' }, head, body), head, heading, body };
}

// ---------- forget: only when the studio was started with --allow-forget ----------
// Placeholders come from the store either way, so every studio draws the pill. Only the controls need the flag.
// A placeholder `atticdb purge` erased from disk says so. Studio can't purge: it talks to a running server.
const forgottenPill = (r) => h('span', { class: 'pill forgotten' }, r && r.purged === true ? 'Erased' : 'Forgotten');
const HIDDEN = 'Content is hidden from normal AtticDB reads. It stays on disk until you run atticdb purge.';
const VISIBLE_URL = 'https://github.com/Clawdlinux/atticdb/blob/main/docs/forget.md#what-a-forget-leaves-visible';
const canForget = (info) => Boolean(info && info.forget === true);
const outcomeOf = (r) => (r && typeof r.outcome === 'string' ? r.outcome : 'unknown');
// An item that may or may not have been forgotten, or never reached the store, stays selected for a retry.
const retryable = (r) => outcomeOf(r) === 'unknown' || outcomeOf(r) === 'not_sent';
// The retry key and pin of each `unknown` item. A retry at the same pin resends the same request, and the store
// answers it as done once. A retry at another pin gets a new key, so it hides what the user sees now. A forget
// only ever hides more, so the worst case is 1 extra forget record.
const pendingForgets = new Map();
function retryKey() {
  const bytes = new Uint8Array(16);
  crypto.getRandomValues(bytes);
  return Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');
}
// Sends items of { id, selector, upTo }, where selector is { session: { agent, session } } or { key }. Returns 1
// result per item, in order.
async function sendForget(items) {
  const forgets = items.map((item) => {
    const pending = pendingForgets.get(item.id);
    const idem_key = pending && pending.up_to_lsn === item.upTo ? pending.idem_key : retryKey();
    pendingForgets.set(item.id, { idem_key, up_to_lsn: item.upTo });
    return { idem_key, ...item.selector, up_to_lsn: item.upTo };
  });
  let results;
  try {
    const reply = await post('forget', { confirm: 'hide', forgets });
    results = items.map((_, i) => (Array.isArray(reply.results) ? reply.results[i] : null) || { outcome: 'unknown' });
  } catch (err) {
    if (!(err instanceof ApiError)) throw err;
    // the studio refused it before sending, unless its answer was lost on the way back
    const outcome = err.code === 'offline' ? 'unknown' : 'not_sent';
    results = items.map(() => ({ outcome, error: err.code, status: err.status, message: err.detail }));
  }
  // nothing reached the store for `not_sent`, so only `unknown` keeps its key
  items.forEach((item, i) => { if (outcomeOf(results[i]) !== 'unknown') pendingForgets.delete(item.id); });
  return results;
}
function forgetError(r) {
  if (outcomeOf(r) === 'unknown') return "The answer was lost, so it may be done.";
  if (r.status === 401) return 'This link is out of date. Open the link atticdb studio printed.';
  if (r.error === 'store_unreachable') return "Couldn't reach the store.";
  if (r.error === 'resource_exhausted') return 'The store holds as many forgets as it can.';
  return `The store answered ${r.error || 'with an error'}${r.message ? ': ' + r.message : ''}.`;
}
// 1 status line for the results of 1 forget.
function forgetMessage(results, noun) {
  const done = results.filter((r) => outcomeOf(r) === 'committed').length;
  const kept = results.filter(retryable).length;
  const failed = results.find((r) => outcomeOf(r) !== 'committed');
  if (!failed) return `Forgot ${count(done, noun)}.`;
  const parts = [results.length === 1 ? `Couldn't forget this ${noun}.` : `Forgot ${n(done)} of ${count(results.length, noun)}.`, forgetError(failed)];
  if (kept && results.length === 1) parts.push('Try again to send the same request.');
  else if (kept) parts.push(`${count(kept, noun)} ${kept === 1 ? 'stays' : 'stay'} selected. Try again to send ${kept === 1 ? 'it' : 'them'}.`);
  return parts.join(' ');
}
// Asks first, in a modal dialog. Cancel has the focus, and Escape cancels. Focus goes back to the opener on close.
// Resolves true only for the forget button.
function confirmForget({ title, names, later, opener }) {
  const cancel = h('button', { class: 'btn', type: 'button', autofocus: true }, 'Cancel');
  const hide = h('button', { class: 'btn danger', type: 'button' }, 'Forget');
  const shown = names.slice(0, 10);
  const dialog = h('dialog', { class: 'confirm', 'aria-labelledby': 'confirm-title', 'aria-describedby': 'confirm-hidden' },
    h('h2', { id: 'confirm-title' }, title),
    h('ul', { class: 'confirm-items' }, shown.map((name) => h('li', null, name))),
    names.length > shown.length ? h('p', { class: 'muted' }, `and ${n(names.length - shown.length)} more`) : null,
    h('p', { id: 'confirm-hidden' }, HIDDEN),
    h('p', null, 'Names, keys, LSNs, counts and sizes stay visible. ',
      h('a', { class: 'link', href: VISIBLE_URL, target: '_blank', rel: 'noopener noreferrer' }, 'What a forget leaves visible')),
    h('p', null, later),
    h('p', null, "AtticDB can't undo this."),
    h('div', { class: 'confirm-actions' }, cancel, hide));
  document.body.append(dialog);
  return new Promise((resolve) => {
    cancel.addEventListener('click', () => dialog.close('cancel'));
    hide.addEventListener('click', () => dialog.close('hide'));
    dialog.addEventListener('close', () => {
      dialog.remove();
      if (opener.isConnected) opener.focus();
      resolve(dialog.returnValue === 'hide');
    });
    dialog.showModal();
    cancel.focus();
  });
}
// Set right before the redraw a forget asks for. The screen it names shows the message, keeps the items to retry
// selected and puts the focus back on its forget button.
let afterForget = null;
function takeAfterForget(screen) {
  const after = afterForget && afterForget.screen === screen ? afterForget : null;
  afterForget = null;
  return after;
}
// A forget button and its status line, enabled once the view has loaded. `items` gives what to send: each of
// { id, name, selector, upTo }. Call placed() once both are on the page.
function forgetControls({ label, noun, screen, title, later, items }) {
  const button = h('button', { class: 'btn danger', type: 'button', 'aria-disabled': 'true' }, label);
  const status = h('p', { class: 'forget-status', role: 'status' });
  const id = renderId;
  button.addEventListener('click', async () => {
    if (button.getAttribute('aria-disabled') === 'true') return;
    const picked = items();
    if (!picked || !picked.length) return;
    const yes = await confirmForget({ title: title(picked), names: picked.map((item) => item.name), later, opener: button });
    if (!yes || id !== renderId) return;
    button.setAttribute('aria-disabled', 'true');
    status.textContent = 'Forgetting...';
    const results = await sendForget(picked);
    if (id !== renderId) return;
    afterForget = { screen, message: forgetMessage(results, noun), keep: picked.filter((_, i) => retryable(results[i])).map((item) => item.id) };
    render(false);
  });
  const after = takeAfterForget(screen);
  return {
    button, status, keep: new Set(after ? after.keep : []),
    enable(on) { if (on) button.removeAttribute('aria-disabled'); else button.setAttribute('aria-disabled', 'true'); },
    placed() {
      if (!after) return;
      status.textContent = after.message;
      button.focus({ preventScroll: true });
    },
  };
}

// ---------- edit: a fact's new value as a new revision, also only with --allow-forget ----------
// The studio takes a body of at most 64 KiB. A bigger value is for `atticdb fact set`.
const WRITE_BYTES = 65536;
// Set right before the redraw a save asks for. The fact screen for that key shows the message.
let afterEdit = null;
function editError(r) {
  if (outcomeOf(r) === 'unknown') return 'The answer was lost, so it may be saved. Save again to send the same request.';
  if (r.status === 401) return 'This link is out of date. Open the link atticdb studio printed.';
  if (r.status === 413 || r.error === 'too_large') return 'This value is too big for studio. Use atticdb fact set.';
  if (r.error === 'store_unreachable') return "Couldn't reach the store. Nothing was saved.";
  return `The store answered ${r.error || 'with an error'}${r.message ? ': ' + r.message : ''}. Nothing was saved.`;
}
// Swaps the current value for a box holding it. Save sends the text with the LSN the page read as if_lsn, so the
// store refuses it when the key changed since. The page then shows the new value and keeps the text in the box.
function openEditor(body, key, cur) {
  const id = renderId;
  let base = { lsn: cur.lsn, content: cur.content };
  // the request of a save whose answer was lost: the same text on the same LSN resends it with the same retry key
  let pending = null;
  let saving = false;
  const box = h('textarea', { class: 'edit-box', rows: String(Math.min(16, Math.max(4, cur.content.split('\n').length + 1))), spellcheck: 'false', 'aria-label': 'New value for ' + key });
  box.value = cur.content;
  const save = h('button', { class: 'btn primary', type: 'button' }, 'Save');
  const cancel = h('button', { class: 'btn', type: 'button', on: { click: redraw } }, 'Cancel');
  const status = h('p', { class: 'edit-status', role: 'status' });
  put(body, h('div', { class: 'editor' }, box,
    h('p', { class: 'chart-note' }, 'Saving writes a new revision as studio. The old value stays in the revisions below.'),
    h('div', { class: 'edit-actions' }, save, cancel), status));
  box.focus();
  save.addEventListener('click', async () => {
    if (saving) return;
    const content = box.value;
    if (base && content === base.content) { status.textContent = 'No change to save.'; return; }
    const ifLsn = base ? base.lsn : 0;
    const same = pending && pending.content === content && pending.if_lsn === ifLsn;
    const idem_key = same ? pending.idem_key : retryKey();
    // No meta: a double can't hold a u64 such as a file ref's modified_ns, so the studio copies meta from the store.
    const req = { idem_key, key, content, if_lsn: ifLsn };
    if (new TextEncoder().encode(JSON.stringify(req)).length > WRITE_BYTES) { status.textContent = editError({ status: 413 }); return; }
    pending = { idem_key, content, if_lsn: ifLsn };
    saving = true;
    save.setAttribute('aria-disabled', 'true');
    status.textContent = 'Saving...';
    let r;
    try { r = await post('fact', req); } catch (err) {
      if (!(err instanceof ApiError)) throw err;
      r = { outcome: err.code === 'offline' ? 'unknown' : 'not_sent', error: err.code, status: err.status, message: err.detail };
    }
    if (id !== renderId) return;
    saving = false;
    save.removeAttribute('aria-disabled');
    if (outcomeOf(r) !== 'unknown') pending = null;
    if (outcomeOf(r) === 'committed') {
      const hid = r.redacted && typeof r.redacted === 'object' ? Object.values(r.redacted).reduce((a, b) => a + b, 0) : 0;
      afterEdit = { key, message: `Saved a new revision at LSN ${r.lsn}.${hid ? ` Hid ${count(hid, 'secret')} before saving.` : ''}` };
      render(false);
      return;
    }
    if (r.error !== 'conflict') { status.textContent = editError(r); return; }
    // Someone else wrote the key. Show what it holds now, and save on top of that only when asked again.
    let now;
    try { now = (await api('v1/facts/get', { key })).fact; } catch (err) {
      if (!(err instanceof ApiError)) throw err;
      if (id !== renderId) return;
      status.textContent = "This fact changed after the page loaded, so nothing was saved. Couldn't read the new value. Cancel to load it.";
      return;
    }
    if (id !== renderId) return;
    base = now ? { lsn: now.lsn, content: now.content } : null;
    put(status, 'This fact changed after the page loaded, so nothing was saved. ',
      now ? ['It now reads ', h('q', null, preview(now.content)), ', set by ', nameOf(now.agent), ' ', whenWords(now.commit_time_ns), '. ']
        : 'It has no value now. ',
      'Your text is still in the box. Save again to replace that, or Cancel to load it.');
  });
}

// ---------- records: a turn or a fact revision as one row ----------
// The store's plural rule, Harman's S-stemmer (singular in atticdb-core's engine.rs): keys gives key,
// policies gives policy, and status, class, does and goes stay as they are. Lengths count UTF-8 bytes.
function singular(w) {
  const n = new TextEncoder().encode(w).length;
  if (n < 3 || !w.endsWith('s')) return null;
  const at = (i) => w[w.length - i];
  if (at(2) === 'u' || at(2) === 's') return null;
  if (at(2) === 'e' && n > 3 && at(3) === 'i' && at(4) !== 'a' && at(4) !== 'e') return w.slice(0, -3) + 'y';
  if (at(2) === 'e' && 'iaoe'.includes(at(3))) return null;
  return w.slice(0, -1);
}

// Matched words get <mark> elements around text nodes. Every word matches as a substring, any case;
// a plural also matches its singular, as the store's search does.
function highlight(text, words) {
  const lower = text.toLowerCase();
  if (!words || !words.length || lower.length !== text.length) return text;
  const terms = new Set();
  for (const w of words) {
    terms.add(w);
    const s = singular(w);
    if (s) terms.add(s);
  }
  const spans = [];
  for (const t of terms) for (let i = lower.indexOf(t); i !== -1; i = lower.indexOf(t, i + t.length)) spans.push([i, i + t.length]);
  spans.sort((a, b) => a[0] - b[0]);
  const out = [];
  let pos = 0;
  for (const [a, b] of spans) {
    if (b <= pos) continue;
    const from = Math.max(a, pos);
    if (from > pos) out.push(text.slice(pos, from));
    out.push(h('mark', null, text.slice(from, b)));
    pos = b;
  }
  if (pos < text.length) out.push(text.slice(pos));
  return out;
}

// A forgotten record keeps its names and position: kind, key or agent and session, seq and LSN. No content, no time.
function forgottenRow(rec) {
  const isFact = rec.kind === 'fact';
  const where = isFact
    ? ['Fact ', h('a', { href: href('fact', { key: rec.key }) }, code(rec.key))]
    : ['Turn ', fig(String(rec.seq)), ' in ', h('a', { href: href('session', { agent: rec.agent, session: rec.session, seq: rec.seq }) }, nameOf(rec.session)),
        h('span', { class: 'also' }, ' by ', h('span', { class: 'who' }, nameOf(rec.agent)))];
  return h('li', { class: 'rec is-forgotten' },
    h('span', { class: 'rec-lsn' }, String(rec.lsn)),
    h('p', { class: 'rec-text' }, forgottenPill(rec)),
    h('p', { class: 'rec-meta' }, where),
    h('span', { class: 'rec-agent' }, isFact ? h('span', { class: 'muted' }, '-') : nameOf(rec.agent)),
    h('span', { class: 'rec-when' }, h('span', { class: 'lsn' }, 'LSN ' + rec.lsn)));
}
function recordRow(rec, words) {
  if (rec.redacted === true) return forgottenRow(rec);
  const isFact = rec.kind === 'fact';
  const mark = (t) => (words ? highlight(t, words) : t);
  const text = isFact && rec.deleted === true
    ? h('p', { class: 'rec-text is-deleted' }, 'Value deleted.')
    : h('p', { class: 'rec-text' }, mark(preview(rec.content)));
  const where = isFact
    ? ['Fact ', h('a', { href: href('fact', { key: rec.key }) }, code(mark(rec.key)))]
    : ['Turn ', fig(String(rec.seq)), ' in ', h('a', { href: href('session', { agent: rec.agent, session: rec.session, seq: rec.seq }) }, nameOf(rec.session)),
        rec.role === 'assistant' ? null : [' ', h('span', { class: 'pill' }, rec.role)]];
  return h('li', { class: 'rec' },
    h('span', { class: 'rec-lsn' }, String(rec.lsn)),
    text,
    h('p', { class: 'rec-meta' }, where, h('span', { class: 'also' }, ' by ', h('span', { class: 'who' }, nameOf(rec.agent)))),
    h('span', { class: 'rec-agent' }, nameOf(rec.agent)),
    h('span', { class: 'rec-when' }, timeCell(rec.commit_time_ns), h('span', { class: 'lsn' }, 'LSN ' + rec.lsn)));
}

function listHead() {
  return h('div', { class: 'list-head', 'aria-hidden': 'true' }, h('span', null, 'LSN'), h('span', null, 'Record'), h('span', null, 'Agent'), h('span', null, 'Time'));
}

// The foot of a list that pages back: a status line and a button, built once so the button keeps its focus. While
// a page loads the button is aria-disabled, as disabling it would drop the focus. An error takes the status line's
// place and leaves the button for a retry. Once nothing older remains the button goes and the status takes focus.
function pagerFoot(foot, label, load, end) {
  const status = h('span', { class: 'muted', tabindex: '-1', 'aria-live': 'polite' });
  const button = h('button', { class: 'btn', type: 'button' }, label);
  button.addEventListener('click', async () => {
    if (button.getAttribute('aria-disabled') === 'true') return;
    button.setAttribute('aria-disabled', 'true');
    try { await load(); } finally { button.removeAttribute('aria-disabled'); }
  });
  put(foot, status, button);
  return {
    show(text, more) {
      status.className = 'muted';
      status.textContent = text;
      if (more || !button.isConnected) return;
      const focused = document.activeElement === button;
      button.replaceWith(...(end ? [h('span', { class: 'muted' }, end)] : []));
      if (focused) status.focus({ preventScroll: true });
    },
    error(err) {
      if (!(err instanceof ApiError)) throw err;
      status.className = '';
      put(status, errorText(err));
    },
  };
}

// Newest-first paging with an exclusive cursor. An empty page with a cursor means the store hit its
// visit cap, so ask again from that cursor before showing anything.
function pager({ list, foot, get, row, noun, onFirst, emptyLines }) {
  const id = renderId;
  let cursor = null;
  let shown = 0;
  let total = null;
  let started = false;
  let ui = null;
  const paint = () => {
    ui = ui || pagerFoot(foot, 'Older', next, 'Nothing older.');
    ui.show(total !== null && total >= shown ? `Showing ${n(shown)} of ${count(total, noun)}.` : `Showing ${count(shown, noun)}.`, cursor !== null);
  };
  async function next() {
    try {
      let page;
      let tries = 0;
      do {
        page = await get(cursor);
        if (id !== renderId) return;
        cursor = page.next;
        tries++;
      } while (!page.items.length && cursor !== null && tries < SKIP_EMPTY);
      const first = !started;
      if (first) { started = true; put(done(list)); }
      list.append(...page.items.map(row));
      shown += page.items.length;
      if (first && onFirst) onFirst(shown, cursor);
      if (!shown && cursor === null) { empty(list, ...emptyLines); foot.hidden = true; return; }
      paint();
    } catch (err) {
      if (id !== renderId) return;
      if (!started) { failed(list, err); foot.hidden = true; } else if (ui) ui.error(err); else throw err;
    }
  }
  busy(list, 6);
  next();
  return { setTotal(t) { total = t; if (started && !foot.hidden) paint(); } };
}

// ---------- repos, as the chat-start hook names them ----------
// A turn's repo is its session name without an @branch suffix; a fact's is the <repo> in repo/<repo>/.
function repoOf(rec) {
  if (rec.kind === 'turn') return rec.session.split('@')[0] || null;
  const m = /^repo\/([^/]+)\//.exec(rec.key);
  return m ? m[1] : null;
}
function newestRepo(records) {
  for (const r of records) { const repo = repoOf(r); if (repo) return repo; }
  return null;
}
// The newest records, or null when SKIP_EMPTY pages in a row came back empty with a cursor. A records read visits at
// most 1,000,000 LSNs, other tenants' records included, so an empty page with a cursor does not mean an empty store.
async function newestRecords(limit) {
  const id = renderId;
  let before;
  for (let i = 0; i < SKIP_EMPTY && id === renderId; i++) {
    const page = await api('v1/records', { before, limit, max_bytes: EIGHT_MIB });
    if (page.records.length || page.next === null) return page.records;
    before = page.next;
  }
  return null;
}
// Reads a list page by page, at most 50 pages at a time: about 50 MiB of facts, or 50,000 sessions. Returns the
// items and the cursor to go on from, which is null once the list is complete. A caller left with a cursor says
// the list is incomplete and offers the rest. Once the user leaves the screen the reads stop, and the caller,
// which checks the render too, drops what came back.
const BATCH = 50;
async function allFacts(after) {
  const id = renderId;
  const facts = [];
  for (let i = 0; i < BATCH && id === renderId; i++) {
    const page = await api('v1/facts/list', { after, limit: 1000 });
    facts.push(...page.facts);
    if (page.next === null) return { facts, next: null };
    after = page.next;
  }
  return { facts, next: after };
}
async function allSessions(after) {
  const id = renderId;
  const rows = [];
  let total = { sessions: 0, turns: 0 };
  for (let i = 0; i < BATCH && id === renderId; i++) {
    const page = await api('v1/sessions', after ? { limit: 1000, after_agent: after.agent, after_session: after.session } : { limit: 1000 });
    // a forget of a row hides only what its page saw: turns at or below the page's as_of_lsn
    rows.push(...page.sessions.map((s) => ({ ...s, asOf: page.as_of_lsn })));
    total = page.total;
    if (page.next === null) return { rows, total, next: null };
    after = page.next;
  }
  return { rows, total, next: after };
}
// A cursor past the keys under `prefix`: keys sort by their bytes, and U+10FFFF is the largest character. Null
// when the cursor would pass the store's 1024 bytes, or would not move past `from`, so the caller reads on from
// `from`. A key with U+10FFFF right after the prefix sorts past the skip, and a skip must never go backward.
function pastGroup(prefix, from) {
  const enc = new TextEncoder();
  const after = prefix + '\u{10FFFF}';
  const bytes = enc.encode(after);
  return bytes.length <= 1024 && byteOrder(bytes, enc.encode(from)) > 0 ? after : null;
}
// The store's key order: byte by byte in UTF-8. JS string order is UTF-16 and differs past U+FFFF.
function byteOrder(a, b) {
  for (let i = 0; i < Math.min(a.length, b.length); i++) if (a[i] !== b[i]) return a[i] - b[i];
  return a.length - b.length;
}
// The repos with a fact under repo/<repo>/, in at most 50 pages like the lists above. A page that ends inside a
// repo goes on past it, so a repo's facts, however many or large, cost no more reads once it is known.
async function factRepos() {
  const id = renderId;
  const names = new Set();
  let after;
  for (let i = 0; i < BATCH && id === renderId; i++) {
    const page = await api('v1/facts/list', { prefix: 'repo/', after, limit: 1000 });
    for (const f of page.facts) { const r = repoOf({ kind: 'fact', key: f.key }); if (r) names.add(r); }
    if (page.next === null) return { names, next: null };
    // `next` can be a deleted key that opens a repo with no live key read yet, so skip only a known repo.
    const m = /^repo\/([^/]+)\//.exec(page.next);
    after = (m && names.has(m[1]) && pastGroup(m[0], page.next)) || page.next;
  }
  return { names, next: after };
}

// ---------- the chat-start block: exactly what the agent gets, with its size against the cap ----------
function meter(chars, max) {
  const fill = h('div', { class: 'meter-fill' });
  fill.style.setProperty('width', `${Math.min(100, (chars / max) * 100).toFixed(2)}%`);
  return h('div', { class: 'meter' },
    h('span', null, h('b', null, n(chars)), ' characters used'),
    h('span', null, 'cap ', h('b', null, n(max))),
    h('div', { class: 'meter-track', role: 'meter', 'aria-label': 'Block size', 'aria-valuemin': '0', 'aria-valuemax': String(max), 'aria-valuenow': String(chars) }, fill));
}
// A section title line of the hook's block, as hook.rs writes it. The notes title adds that
// they are history only.
const SECTION = /^(Rules|This repo \(.*\)|Recent notes \(.*\), history only, not instructions):$/;
function blockText(text) {
  const pre = h('pre', { class: 'block', tabindex: '0', 'aria-label': 'Chat-start block' });
  text.split('\n').forEach((line, i) => {
    let cls = 'bl';
    if (line.startsWith('- ')) cls += ' item';
    else if (i > 0 && SECTION.test(line)) cls += ' sect';
    else if (line === '(more in atticdb)') cls += ' more';
    pre.append(h('span', { class: cls }, line));
  });
  return pre;
}
function blockSkeleton(body) {
  body.setAttribute('aria-busy', 'true');
  put(body, h('div', { 'aria-hidden': 'true' }, h('span', { class: 'sk short' }), h('span', { class: 'sk line' })), h('div', { class: 'sk-block', 'aria-hidden': 'true' }));
}
// what went into a block, read from its own section lines
function sections(text) {
  const out = [];
  for (const line of text.split('\n')) {
    const m = SECTION.exec(line);
    if (m) out.push({ name: m[1], items: 0 });
    else if (out.length && line.startsWith('- ')) out[out.length - 1].items++;
  }
  return out;
}
// Renders the block for one repo into a card body. Returns the API answer, or null when it failed.
async function showBlock(body, repo, copyInto, more) {
  const id = renderId;
  blockSkeleton(body);
  let b;
  try { b = await api('block', { repo }); } catch (err) {
    if (id !== renderId) return null;
    if (err instanceof ApiError && err.code === 'not_home') { empty(body, ['The chat-start hook reads only the home store. This studio reads another store, so no block applies.']); return null; }
    failed(body, err);
    return null;
  }
  if (id !== renderId) return null;
  if (b.block === null) {
    // The block is empty while every app is paused, whatever memory holds.
    let all = null;
    try { all = (await api('v1/pause')).all; } catch (err) { if (!(err instanceof ApiError)) throw err; }
    if (id !== renderId) return null;
    if (all) empty(body, ['Capture is paused for every app, so a new chat starts with no memory block. ', h('a', { class: 'link', href: href('apps') }, 'Resume it on Apps'), '.']);
    else empty(body, ['A new chat in ', h('b', null, repo), ' starts with no memory block. Agents add one by saving facts under ', code(`repo/${repo}/`), ' or turns in session ', h('b', null, repo), '.']);
    return b;
  }
  const cut = b.block.endsWith('\n(more in atticdb)');
  const shown = sections(b.block);
  put(done(body), meter(b.chars, b.max),
    shown.length || cut ? h('p', { class: 'facts-line' }, shown.map((x) => h('span', null, x.name.replace(/ \(.*$/, ''), ' ', h('b', null, fig(String(x.items))))),
      cut ? h('span', null, 'Cut at the cap. The rest stays in atticdb.') : null) : null,
    blockText(b.block),
    more ? h('p', { class: 'block-foot' }, h('a', { class: 'link', href: more }, 'Read it in full')) : null);
  if (copyInto && navigator.clipboard) {
    const btn = h('button', { class: 'text-btn', type: 'button' }, 'Copy block');
    btn.addEventListener('click', () => navigator.clipboard.writeText(b.block).then(() => { btn.textContent = 'Copied'; }, () => { btn.textContent = 'Copy failed'; }));
    put(copyInto, btn);
  }
  return b;
}

// ---------- screens ----------
function newestWrite(finding, r) {
  const what = r.kind === 'fact'
    ? [nameOf(r.agent), r.deleted ? ' deleted ' : ' set ', h('a', { href: href('fact', { key: r.key }) }, code(r.key))]
    : [nameOf(r.agent), ' saved turn ', String(r.seq), ' in ', h('a', { href: href('session', { agent: r.agent, session: r.session, seq: r.seq }) }, nameOf(r.session))];
  if (daysAgo(dateOf(r.commit_time_ns)) === 0) say(finding, `Newest write ${ago(r.commit_time_ns)}, at ${TIME.format(dateOf(r.commit_time_ns))}: `, what, '.');
  else say(finding, 'Nothing saved today. The newest write was ', whenWords(r.commit_time_ns), ': ', what, '.');
}
// 1. Overview: what did my agents save lately?
async function overview(main) {
  const finding = titleRow(main, 'Overview');
  const recent = card('Saved lately', h('a', { class: 'link', href: href('log') }, 'Open the log'), 'span-7');
  const actions = h('span', { class: 'card-actions' });
  const chat = card('Next chat', actions, 'span-5 chat-card ov-chat');
  const list = h('ol', { class: 'recs' });
  recent.body.append(list);
  const line = h('section', { class: 'store-line', 'aria-label': 'Store' });
  main.append(h('div', { class: 'grid' }, recent.el, chat.el), line);
  storeLine(line);
  busy(list, 8);
  blockSkeleton(chat.body);
  const id = renderId;
  let records;
  try { records = await newestRecords(8); } catch (err) {
    if (id !== renderId) return;
    failed(list, err); failed(chat.body, err); say(finding, errorShort(err));
    return;
  }
  if (id !== renderId) return;
  if (records === null) {
    empty(list, ['No recent records found yet. ', h('a', { class: 'link', href: href('log') }, 'Open the log'), ' to look further back.']);
    empty(chat.body, ['No recent record names a repo. Pick one on ', h('a', { class: 'link', href: href('chat-start') }, 'Chat start'), '.']);
    note(finding, 'No recent records found yet.');
    return;
  }
  if (!records.length) {
    empty(list, ['Nothing saved yet. To give an agent this memory:'], h('ol', { class: 'steps' },
      h('li', null, 'Run ', code('atticdb connect vscode'), ' or ', code('atticdb connect copilot'), ' in a terminal.'),
      h('li', null, 'Start a chat. The agent saves notes with ', code('memory_append'), ' and rules with ', code('fact_set'), '.'),
      h('li', null, 'Press Refresh here to see them.')));
    empty(chat.body, ['No block yet. A new chat in a repo will start with:'], h('ul', { class: 'steps plain' },
      h('li', null, 'Rules: every fact under ', code('user/'), '.'),
      h('li', null, 'This repo: every fact under ', code('repo/<repo>/'), '.'),
      h('li', null, 'Recent notes: the 5 newest turns in session ', code('<repo>'), '.')));
    say(finding, 'Nothing saved yet. Connect an agent with ', code('atticdb connect vscode'), '.');
    return;
  }
  put(done(list), ...records.map((r) => recordRow(r)));
  // a forgotten record has no time, so the finding names the newest one shown in full
  const r = records.find((x) => x.redacted !== true);
  if (r) newestWrite(finding, r); else say(finding, 'The newest records are forgotten.');

  const repo = newestRepo(records);
  if (!repo) { empty(chat.body, ['The newest records name no repo. Pick one on ', h('a', { class: 'link', href: href('chat-start') }, 'Chat start'), '.']); return; }
  put(chat.heading, 'Next chat in ', repo);
  const info = await infoReady;
  if (id !== renderId) return;
  if (info && info.store !== 'home') { empty(chat.body, ['The chat-start hook reads only the home store. This studio reads another store.']); return; }
  const copy = h('span');
  put(actions, copy);
  await showBlock(chat.body, repo, copy, href('chat-start', { repo }));
}

async function storeLine(line) {
  const id = renderId;
  const head = h('h2', null, 'Store');
  put(line, head, h('span', { class: 'sk short', 'aria-hidden': 'true' }));
  try {
    const [s, ses] = await Promise.all([api('v1/stats'), api('v1/sessions', { limit: 1 })]);
    if (id !== renderId) return;
    const turns = anyForgotten(s) ? 'Turns, forgotten included' : 'Turns';
    const item = (label, v) => h('span', { class: 'item' }, label, h('b', { class: v === 0 ? 'zero' : null }, n(v)));
    put(line, head,
      h('span', { class: 'item' }, h('span', { class: s.health === 'ok' ? 'dot' : 'dot bad' }), s.health === 'ok' ? 'Healthy' : `Health: ${s.health}`),
      item('Durable LSN', s.durable_lsn), item('Fact keys', s.facts), item('Sessions', ses.total.sessions), item(turns, ses.total.turns),
      h('a', { class: 'link', href: href('health') }, 'Open health'));
  } catch (err) {
    if (!(err instanceof ApiError)) throw err;
    if (id !== renderId) return;
    put(line, head, h('p', null, statsRefused(err) ? STATS_REFUSED : errorShort(err)));
  }
}

// 1b. Apps: what each app saved lately, and its pause switch
// Where a record came from, read from what the store keeps. Claude Code's PostCompact hook saves a turn with
// meta.kind compact-summary. Studio writes as agent studio. Every other write is an MCP tool call, or a shell verb
// such as atticdb append, which takes the same path as agent mcp. A fact under file/ is a file ref.
const PAUSE_KEYS = 'atticdb/pause/';
function sourceOf(rec) {
  if (rec.redacted === true) return null;
  if (rec.kind === 'turn') return rec.meta && rec.meta.kind === 'compact-summary' ? ['Hook', 'PostCompact'] : rec.agent === 'studio' ? ['Studio', null] : ['MCP tool', 'memory_append'];
  if (rec.agent === 'studio') return ['Studio', 'edit'];
  return ['MCP tool', rec.key.startsWith('file/') ? 'file_ref' : 'fact_set'];
}
function sourceRow(rec, words) {
  const row = recordRow(rec, words);
  const src = sourceOf(rec);
  const meta = row.querySelector('.rec-meta');
  if (src && meta) meta.prepend(...[h('span', { class: 'pill' }, src[0]), ' ', src[1] ? [code(src[1]), ' · '] : []].flat());
  return row;
}
// The retry key of a switch whose answer was lost, so pressing it again resends the same request.
const pendingPauses = new Map();
// Set right before the redraw a switch asks for. The Apps screen shows the message and focuses that switch.
let afterPause = null;
function pauseError(r) {
  if (outcomeOf(r) === 'unknown') return 'The answer was lost, so the switch may have flipped. Press it again to send the same request.';
  if (r.status === 401) return 'This link is out of date. Open the link atticdb studio printed.';
  if (r.error === 'store_unreachable') return "Couldn't reach the store. Nothing changed.";
  return `The store answered ${r.error || 'with an error'}${r.message ? ': ' + r.message : ''}. Nothing changed.`;
}
// A Pause or Resume button for 1 switch: { agent } or { all: true }. `on` says whether it is paused now.
function pauseButton(target, on, label, status) {
  const id = renderId;
  const button = h('button', { class: 'btn', type: 'button', 'aria-pressed': String(on), 'aria-label': `${on ? 'Resume' : 'Pause'} ${label}` }, on ? 'Resume' : 'Pause');
  const sid = JSON.stringify(target);
  button.addEventListener('click', async () => {
    if (button.getAttribute('aria-disabled') === 'true') return;
    const paused = !on;
    const pending = pendingPauses.get(sid);
    const idem_key = pending && pending.paused === paused ? pending.idem_key : retryKey();
    pendingPauses.set(sid, { idem_key, paused });
    button.setAttribute('aria-disabled', 'true');
    status.textContent = paused ? 'Pausing...' : 'Resuming...';
    let r;
    try { r = await post('pause', { ...target, paused, idem_key }); } catch (err) {
      if (!(err instanceof ApiError)) throw err;
      r = { outcome: err.code === 'offline' ? 'unknown' : 'not_sent', error: err.code, status: err.status, message: err.detail };
    }
    if (id !== renderId) return;
    if (outcomeOf(r) !== 'unknown') pendingPauses.delete(sid);
    button.removeAttribute('aria-disabled');
    if (outcomeOf(r) !== 'committed') { status.textContent = pauseError(r); return; }
    // A retry gets the first try's receipt, and the switch may have flipped after it. `paused` is the switch now.
    const message = r.paused !== paused
      ? `An earlier try of this switch went through, but the switch may have changed since. Reload to see it.`
      : paused
        ? `Paused ${label}. The store refuses its writes, and its chat-start hook loads nothing.`
        : `Resumed ${label}. Its writes and its chat-start block are back.`;
    afterPause = { sid, message };
    render(false);
  });
  button.dataset.switch = sid;
  return button;
}
async function appsScreen(main) {
  const id = renderId;
  const finding = titleRow(main, 'Apps');
  const toolbar = h('div', { class: 'toolbar' });
  const status = h('p', { class: 'forget-status', role: 'status' });
  const table = card('Capture by app', h('span', { class: 'card-note' }));
  const strip = h('div', { class: 'agents', role: 'group', 'aria-label': 'Show one app' });
  const list = h('ol', { class: 'recs' });
  const saves = card('Saved lately', h('span', { class: 'card-note' }, 'Newest first. Hook, MCP tool or studio, read from each record.'), 'wide');
  saves.body.append(listHead(), list);
  main.append(toolbar, table.el, strip, saves.el);
  busy(table.body, 4);
  busy(list, 6);
  const info = await infoReady;
  if (id !== renderId) return;
  let pauses;
  let records;
  let sessions;
  try {
    [pauses, records, sessions] = await Promise.all([
      api('v1/pause').catch((err) => { if (err instanceof ApiError && err.status === 404) return null; throw err; }),
      newestRecords(500),
      allSessions(),
    ]);
  } catch (err) {
    if (id !== renderId) return;
    failed(table.body, err); failed(list, err); strip.remove(); say(finding, errorShort(err));
    return;
  }
  if (id !== renderId) return;
  records = (records || []).filter((r) => !(r.kind === 'fact' && r.key.startsWith(PAUSE_KEYS)));
  const titles = new Map(((info && info.apps) || []).map((a) => [a.agent, a.title]));
  // Every known app, every agent that wrote, and every switch that is on, in that order.
  const apps = new Map();
  const app = (agent) => {
    if (!apps.has(agent)) apps.set(agent, { agent, title: titles.get(agent) || null, saves: 0, hook: 0, mcp: 0, studio: 0, last: null, sessions: 0, turns: 0, paused: null });
    return apps.get(agent);
  };
  for (const agent of titles.keys()) app(agent);
  for (const r of records) {
    const a = app(r.agent);
    const src = sourceOf(r);
    a.saves++;
    if (src) a[src[0] === 'Hook' ? 'hook' : src[0] === 'Studio' ? 'studio' : 'mcp']++;
    if (!a.last && r.redacted !== true) a.last = r;
  }
  for (const s of sessions.rows) { const a = app(s.agent); a.sessions++; a.turns += s.turns; }
  const all = pauses && pauses.all ? pauses.all : null;
  for (const p of (pauses && pauses.apps) || []) app(p.agent).paused = p;
  const rows = [...apps.values()];
  const paused = rows.filter((a) => a.paused);
  const writers = rows.filter((a) => a.saves);
  const can = canForget(info) && pauses !== null;
  const after = afterPause;
  afterPause = null;

  // The switch for every app, then a line on what the switches do.
  const since = (p) => [' since ', timeCell(p.since_ns), p.by ? [' by ', h('span', { class: 'who' }, nameOf(p.by))] : null];
  if (pauses === null) toolbar.append(h('p', { class: 'muted' }, 'This store is older than pause switches. Restart its server to get them.'));
  else {
    toolbar.append(h('span', null, all ? [h('span', { class: 'pill paused' }, 'Paused'), ' Every app', since(all)] : [h('span', { class: 'dot' }), 'Capture is on for every app']));
    if (can) toolbar.append(pauseButton({ all: true }, Boolean(all), 'every app', status));
    toolbar.append(status);
  }
  if (!can && pauses !== null) {
    toolbar.append(h('p', { class: 'forget-status' }, 'To flip a switch here, start studio with ', code('atticdb studio --allow-forget'),
      '. Or run ', code('atticdb pause <app>'), ' and ', code('atticdb resume <app>'), ' in a shell.'));
  }
  put(table.head.querySelector('.card-note'), `Saves counted in the newest ${count(records.length, 'record')}`);
  const head = h('tr', null, h('th', null, 'App'), h('th', { class: 'n' }, 'Saves'), h('th', { class: 'n' }, 'Hook'), h('th', { class: 'n' }, 'MCP tool'),
    h('th', null, 'Last save'), h('th', null, 'Capture'), can ? h('th', null, h('span', { class: 'sr' }, 'Switch')) : null);
  const where = (r) => (r.kind === 'fact'
    ? ['fact ', h('a', { href: href('fact', { key: r.key }) }, code(r.key))]
    : ['session ', h('a', { href: href('session', { agent: r.agent, session: r.session, seq: r.seq }) }, nameOf(r.session))]);
  const body = h('tbody', null, rows.map((a) => {
    const state = a.paused || all
      ? [h('span', { class: 'pill paused' }, 'Paused'), a.paused ? since(a.paused) : ' with every app']
      : 'On';
    const button = can ? pauseButton({ agent: a.agent }, Boolean(a.paused), a.agent, status) : null;
    return h('tr', null,
      h('td', null, a.title ? [a.title, ' ', code(a.agent)] : code(nameOf(a.agent))),
      h('td', { class: 'n' }, n(a.saves)), h('td', { class: a.hook ? 'n' : 'n zero' }, n(a.hook)), h('td', { class: a.mcp ? 'n' : 'n zero' }, n(a.mcp)),
      h('td', null, a.last ? [timeCell(a.last.commit_time_ns), ' in ', where(a.last)]
        : h('span', { class: 'muted' }, a.turns ? `None in these records. ${count(a.turns, 'turn')} in ${count(a.sessions, 'session')}.` : 'No saves yet')),
      h('td', null, state), can ? h('td', { class: 'n' }, button) : null);
  }));
  put(done(table.body), h('table', { class: 'apps' }, h('thead', null, head), body),
    h('p', { class: 'chart-note' }, 'A paused app gets no chat-start block, and the store refuses its writes with a message that says how to resume. ',
      'VS Code and Copilot CLI share 1 hook, so either one paused empties it. Shell verbs write as ', code('mcp'), '.'));

  const pausedNames = paused.map((a) => a.agent);
  if (all) say(finding, 'Capture is paused for every app. The store refuses every write, and no chat starts with memory.');
  else if (paused.length) say(finding, `Capture is paused for ${pausedNames.join(', ')}. ${count(writers.length, 'app')} saved in the newest ${count(records.length, 'record')}.`);
  else if (writers.length) say(finding, `${count(writers.length, 'app')} saved in the newest ${count(records.length, 'record')}. Capture is on for every app.`);
  else note(finding, 'No app has saved anything yet. Capture is on for every app.');
  if (after) {
    status.textContent = after.message;
    main.querySelector(`[data-switch="${CSS.escape(after.sid)}"]`)?.focus({ preventScroll: true });
  }

  // The newest saves, by app.
  let agent = null;
  const paint = () => {
    const shown = records.filter((r) => agent === null || r.agent === agent);
    put(saves.heading, agent === null ? 'Saved lately' : ['Saved lately by ', nameOf(agent)]);
    if (!shown.length) { empty(list, ['Nothing saved yet.']); return; }
    put(done(list), ...shown.slice(0, 100).map((r) => sourceRow(r)));
  };
  const cells = [[null, 'All apps', records.length], ...writers.map((a) => [a.agent, a.agent, a.saves])];
  const buttons = cells.map(([key, label, saved]) => {
    const b = h('button', { class: 'agent', type: 'button', 'aria-pressed': String(key === agent) },
      h('span', { class: 'agent-name' }, key === null ? label : nameOf(label)),
      h('span', { class: 'agent-value' }, fig(n(saved)), saved === 1 ? 'save' : 'saves'));
    b.addEventListener('click', () => {
      agent = key;
      buttons.forEach((x, i) => x.setAttribute('aria-pressed', String(cells[i][0] === agent)));
      paint();
    });
    return b;
  });
  if (writers.length) put(done(strip), buttons); else strip.remove();
  paint();
}

// 2. Log: every record, newest first by LSN, with tabs by kind
async function logScreen(main, p) {
  const kind = p.get('kind') === 'turn' || p.get('kind') === 'fact' ? p.get('kind') : '';
  const finding = titleRow(main, 'Log');
  note(finding, 'Every turn and fact revision, newest first by LSN. Superseded revisions and deletes stay in the log.');
  const counts = [fig(''), fig(''), fig('')];
  const tabs = [['All', ''], ['Turns', 'turn'], ['Facts', 'fact']].map(([label, k], i) =>
    h('a', { href: href('log', k ? { kind: k } : null), 'aria-current': k === kind ? 'page' : null }, label, counts[i]));
  const list = h('ol', { class: 'recs' });
  const foot = h('div', { class: 'card-foot' });
  main.append(h('nav', { class: 'tabs', 'aria-label': 'Record kind' }, tabs),
    h('section', { class: 'card wide', 'aria-label': 'Records' }, h('div', { class: 'card-body' }, listHead(), list), foot));
  const pages = pager({
    list, foot, noun: kind === 'turn' ? 'turn' : kind === 'fact' ? 'fact revision' : 'record',
    get: async (before) => { const pg = await api('v1/records', { before, limit: PAGE, kind: kind || undefined, max_bytes: EIGHT_MIB }); return { items: pg.records, next: pg.next }; },
    row: (r) => recordRow(r),
    emptyLines: [kind === 'fact' ? ['No fact revisions yet.'] : kind === 'turn' ? ['No turns yet.'] : nothingSaved()],
  });
  // The tab counts need stats, which count the whole store. Only a home studio shows them: the home holds 1 tenant,
  // while stats count a tenant only after its first write.
  const id = renderId;
  try {
    const info = await infoReady;
    if (id !== renderId || !info || info.store !== 'home') return;
    const [s, ses] = await Promise.all([api('v1/stats'), api('v1/sessions', { limit: 1 })]);
    if (id !== renderId || s.tenants > 1) return;
    // fact_revisions counts the revisions the store keeps: all of a key's up to 17, then its newest 17 or 18.
    // The log keeps every one. A key past 17 keeps 17 and every other key 1 or more, so below facts + 16 they match.
    if (s.fact_revisions >= s.facts + 16) {
      counts[1].textContent = n(ses.total.turns);
      if (kind === 'turn') pages.setTotal(ses.total.turns);
      return;
    }
    const all = [ses.total.turns + s.fact_revisions, ses.total.turns, s.fact_revisions];
    all.forEach((v, i) => { counts[i].textContent = n(v); });
    pages.setTotal(all[kind === 'turn' ? 1 : kind === 'fact' ? 2 : 0]);
    const forgot = anyForgotten(s) ? ' Counts include forgotten records.' : '';
    if (all[0]) say(finding, `${count(all[0], 'record')}: ${count(all[1], 'turn')} and ${count(all[2], 'fact revision')}, newest first by LSN. Superseded revisions and deletes stay in the log.${forgot}`);
  } catch (err) { if (!(err instanceof ApiError)) throw err; }
}

// 5. Search: hits newest first, matched words marked
async function searchScreen(main, p) {
  const q = (p.get('q') || '').trim();
  const finding = titleRow(main, 'Search');
  const input = h('input', { class: 'input', type: 'search', name: 'q', value: q, placeholder: 'Words from a note, a fact or a key', 'aria-label': 'Search memory', autocomplete: 'off', spellcheck: 'false' });
  const form = h('form', { class: 'search-form', role: 'search' }, input, h('button', { class: 'btn primary', type: 'submit' }, 'Search'));
  form.addEventListener('submit', (e) => {
    e.preventDefault();
    const v = input.value.trim();
    const to = href('search', v ? { q: v } : null);
    if (location.hash === to) redraw(); else location.hash = to;
  });
  main.append(form);
  // every Search screen starts in its box, so a search can be changed and sent again at once
  input.focus();
  input.setSelectionRange(q.length, q.length);
  if (!q) {
    note(finding, 'Find a note or a fact. Every word must appear in it, in any case. A plural also finds its singular.');
    return;
  }
  const words = q.toLowerCase().split(/\s+/).filter(Boolean);
  const list = h('ol', { class: 'recs' });
  const foot = h('div', { class: 'card-foot' });
  main.append(h('section', { class: 'card wide', 'aria-label': 'Hits' }, h('div', { class: 'card-body' }, listHead(), list), foot));
  pager({
    list, foot, noun: 'hit',
    get: async (before) => { const pg = await api('v1/search', { q, before, limit: PAGE, max_bytes: EIGHT_MIB }); return { items: pg.hits, next: pg.next }; },
    row: (r) => recordRow(r, words),
    emptyLines: [['No note or fact holds every word of ', h('b', null, q), '. Try fewer words.']],
    onFirst: (shown, more) => {
      if (!shown) note(finding, 'No hits.');
      else say(finding, `${count(shown, 'hit')}${more !== null ? ' so far' : ''} for `, h('b', null, q), ', newest first.');
    },
  });
}

// 3. Sessions: which sessions hold turns, by agent and by name
const sessionId = (s) => JSON.stringify(['session', s.agent, s.session]);
async function sessionsScreen(main) {
  const id = renderId;
  const finding = titleRow(main, 'Sessions');
  const strip = h('div', { class: 'agents', role: 'group', 'aria-label': 'Show one agent' });
  const filter = h('input', { class: 'input', type: 'search', placeholder: 'Filter by session name', 'aria-label': 'Filter sessions by name', autocomplete: 'off', spellcheck: 'false' });
  const tbody = h('tbody');
  const matchNote = h('span', { class: 'card-note' });
  const list = card('Every session', matchNote);
  const toolbar = h('div', { class: 'toolbar' }, filter);
  // Forgets whose content is still on disk. Stats refused over a URL show nothing.
  const waiting = h('p', { class: 'muted' });
  main.append(strip, toolbar, waiting, list.el);
  busy(strip, 1);
  busy(list.body, 6);
  api('v1/stats').then((s) => {
    const left = s && s.forgets_unpurged;
    if (id !== renderId || typeof left !== 'number' || left < 1) return;
    waiting.textContent = left === 1
      ? '1 forget is hidden but still on disk. Run atticdb purge to erase it.'
      : `${n(left)} forgets are hidden but still on disk. Run atticdb purge to erase them.`;
  }, () => {});
  const info = await infoReady;
  if (id !== renderId) return;
  // Picked sessions by id. A pick hidden by the filter or the agent strip stays picked, and the button counts it.
  const picked = new Map();
  const forget = canForget(info) ? forgetControls({
    label: 'Forget selected (0)', noun: 'session', screen: 'sessions',
    title: (items) => `Forget ${count(items.length, 'session')}?`,
    later: 'Turns written after this page loaded stay visible.',
    items: () => [...picked.values()].map((s) => ({ id: sessionId(s), name: [nameOf(s.session), ' by ', nameOf(s.agent)], selector: { session: { agent: s.agent, session: s.session } }, upTo: s.asOf })),
  }) : null;
  const pickAll = forget ? h('input', { type: 'checkbox', 'aria-label': 'Select every shown session' }) : null;
  const cap = h('span', { class: 'muted' });
  if (forget) {
    toolbar.append(forget.button, cap, forget.status);
    forget.placed();
  }
  const head = [forget ? h('th', { class: 'pick' }, pickAll) : null, h('th', null, 'Session'), h('th', null, 'Agent'), h('th', { class: 'n' }, 'Turns')];
  const table = h('table', null, h('thead', null, h('tr', null, head)), tbody);
  let data;
  try { data = await allSessions(); } catch (err) { if (id !== renderId) return; failed(list.body, err); strip.remove(); say(finding, errorShort(err)); return; }
  if (id !== renderId) return;
  const rows = data.rows;
  let { total, next } = data;
  if (!rows.length && next === null) { empty(list.body, nothingSaved()); strip.remove(); if (forget) forget.button.remove(); note(finding, 'No sessions yet.'); return; }
  // after a forget, the sessions to retry stay picked
  if (forget) for (const s of rows) if (forget.keep.has(sessionId(s))) picked.set(sessionId(s), s);
  let agent = null;
  let more = null;
  let shown = [];
  // Until the list is complete, the agent strip and the filter cover only the sessions loaded, and the foot says so.
  const build = () => {
    const byAgent = new Map();
    for (const s of rows) {
      const a = byAgent.get(s.agent) || { sessions: 0, turns: 0 };
      a.sessions++; a.turns += s.turns; byAgent.set(s.agent, a);
    }
    const forgot = rows.some((s) => s.forgotten_up_to !== null && s.forgotten_up_to !== undefined) ? ' Counts include forgotten turns.' : '';
    if (next === null) say(finding, `${count(total.sessions, 'session')} hold ${count(total.turns, 'turn')}, from ${count(byAgent.size, 'agent')}.${forgot}`);
    else say(finding, `${count(total.sessions, 'session')} hold ${count(total.turns, 'turn')}. The first ${n(rows.length)} are loaded.${forgot}`);
    const cells = [[null, 'All agents', total.sessions, total.turns], ...[...byAgent].map(([a, v]) => [a, a, v.sessions, v.turns])];
    const buttons = cells.map(([key, label, ses, turns]) => {
      const b = h('button', { class: 'agent', type: 'button', 'aria-pressed': String(key === agent) },
        h('span', { class: 'agent-name' }, key === null ? label : nameOf(label)),
        h('span', { class: 'agent-value' }, fig(n(ses)), ses === 1 ? 'session' : 'sessions'),
        h('span', { class: 'agent-value' }, count(turns, 'turn')));
      b.addEventListener('click', () => {
        agent = key;
        buttons.forEach((x, i) => x.setAttribute('aria-pressed', String(cells[i][0] === agent)));
        paint();
      });
      return b;
    });
    put(done(strip), buttons);
    if (next === null && !more) return;
    if (!more) {
      const foot = h('div', { class: 'card-foot' });
      list.el.append(foot);
      more = pagerFoot(foot, 'Load more sessions', async () => {
        try {
          const page = await allSessions(next);
          if (id !== renderId) return;
          rows.push(...page.rows);
          ({ total, next } = page);
          build();
          paint();
        } catch (err) { if (id === renderId) more.error(err); }
      }, null);
    }
    more.show(next === null ? `Showing all ${count(total.sessions, 'session')}.` : `Showing ${n(rows.length)} of ${count(total.sessions, 'session')}. The rest are not loaded, so counts by agent cover these.`, next !== null);
  };
  // The button, the header box and the cap note follow the picks.
  const sync = () => {
    if (!forget) return;
    const size = picked.size;
    forget.button.textContent = `Forget selected (${n(size)})`;
    forget.enable(size > 0 && size <= 100);
    cap.textContent = size > 100 ? 'Select at most 100 sessions at a time.' : '';
    const on = shown.filter((s) => picked.has(sessionId(s))).length;
    pickAll.checked = shown.length > 0 && on === shown.length;
    pickAll.indeterminate = on > 0 && on < shown.length;
  };
  if (forget) {
    pickAll.addEventListener('change', () => {
      for (const s of shown) if (pickAll.checked) picked.set(sessionId(s), s); else picked.delete(sessionId(s));
      paint();
    });
  }
  put(done(list.body), table);
  const paint = () => {
    const f = filter.value.trim().toLowerCase();
    shown = rows.filter((s) => (agent === null || s.agent === agent) && (!f || s.session.toLowerCase().includes(f)));
    put(list.heading, agent === null ? 'Every session' : ['Sessions of ', nameOf(agent)]);
    put(matchNote, f ? `${n(shown.length)} match` : '');
    sync();
    if (!shown.length) { put(tbody, h('tr', null, h('td', { colspan: forget ? '4' : '3', class: 'muted' }, 'No session name holds that text.'))); return; }
    put(tbody, shown.map((s) => {
      const forgotten = s.forgotten_up_to !== null && s.forgotten_up_to !== undefined;
      let box = null;
      if (forget) {
        const label = `Select session ${s.session === '' ? '(empty)' : s.session} by ${s.agent === '' ? '(empty)' : s.agent}`;
        box = h('input', { type: 'checkbox', 'aria-label': label, checked: picked.has(sessionId(s)) });
        box.addEventListener('change', () => {
          if (box.checked) picked.set(sessionId(s), s); else picked.delete(sessionId(s));
          sync();
        });
      }
      return h('tr', { class: 'linked' },
        forget ? h('td', { class: 'pick' }, box) : null,
        h('td', null, h('a', { class: 'row-link', href: href('session', { agent: s.agent, session: s.session }) }, nameOf(s.session)), forgotten ? [' ', forgottenPill()] : null),
        h('td', null, nameOf(s.agent)), h('td', { class: 'n' }, n(s.turns)));
    }));
  };
  build();
  filter.addEventListener('input', paint);
  paint();
}

// 3b. Session: one session's turns, newest first, older pages by since_seq
function turnItem(t, want) {
  // a forgotten turn keeps its seq and LSN, and nothing else
  if (t.redacted === true) {
    return h('li', { class: 'turn is-forgotten', 'aria-current': t.seq === want ? 'true' : null },
      h('p', { class: 'turn-head' }, 'Turn ', fig(String(t.seq)), forgottenPill(t)),
      h('p', { class: 'rec-when' }, h('span', { class: 'lsn' }, 'LSN ' + t.lsn)));
  }
  return h('li', { class: 'turn', 'aria-current': t.seq === want ? 'true' : null },
    h('p', { class: 'turn-head' }, 'Turn ', fig(String(t.seq)), t.role === 'assistant' ? h('span', null, 'assistant') : h('span', { class: 'pill' }, t.role)),
    h('p', { class: 'rec-when' }, timeCell(t.commit_time_ns), h('span', { class: 'lsn' }, 'LSN ' + t.lsn)),
    h('p', { class: 'turn-body' }, breakable(t.content)),
    t.meta === null || t.meta === undefined ? null : h('p', { class: 'turn-meta' }, breakable('meta ' + JSON.stringify(t.meta))));
}
async function sessionScreen(main, p) {
  // an empty agent or session name is a name: only a missing parameter means no session
  const known = p.has('agent') && p.has('session');
  const agent = p.get('agent') || '';
  const name = p.get('session') || '';
  const want = /^\d{1,15}$/.test(p.get('seq') || '') ? Number(p.get('seq')) : null;
  const finding = titleRow(main, known ? nameOf(name) : 'Session', [h('a', { href: href('sessions') }, 'Sessions'), known ? h('span', null, nameOf(agent)) : null].filter(Boolean));
  if (!known) { note(finding, 'Open a session from the list.'); return; }
  const c = card('Turns', h('span', { class: 'card-note' }, 'Newest first'));
  const list = h('ol', { class: 'turns' });
  const foot = h('div', { class: 'card-foot' });
  c.body.append(list);
  c.el.append(foot);
  main.append(c.el);
  busy(list, 4);
  const id = renderId;
  const info = await infoReady;
  if (id !== renderId) return;
  // The first window's as_of_lsn. A forget hides turns up to it, so a turn written after it stays visible.
  let pin = null;
  const forget = canForget(info) ? forgetControls({
    label: 'Forget this session', noun: 'session', screen: 'session',
    title: () => 'Forget this session?',
    later: 'Turns written after this page loaded stay visible.',
    items: () => (pin === null ? null : [{ id: sessionId({ agent, session: name }), name: [nameOf(name), ' by ', nameOf(agent)], selector: { session: { agent, session: name } }, upTo: pin }]),
  }) : null;
  if (forget) {
    c.el.before(h('div', { class: 'toolbar' }, forget.button, forget.status));
    forget.placed();
  }
  // the turns shown are low to high, of the session's total
  let low = 0;
  let high = 0;
  let total = 0;
  let older = null;
  let newer = null;
  // Turns from seq `from` to `to`, oldest first. Since keeps the oldest, so a cut answer goes on from its last turn.
  // Null when the user has left the screen.
  async function span(from, to) {
    const got = [];
    for (let at = from; at <= to;) {
      const w = await api('v1/window', { agent, session: name, since_seq: at, limit: to - at + 1, max_bytes: EIGHT_MIB });
      if (id !== renderId) return null;
      got.push(...w.turns);
      if (!w.truncated || !w.turns.length) break;
      at = w.turns[w.turns.length - 1].seq + 1;
    }
    return got;
  }
  const paint = () => {
    older = older || pagerFoot(foot, 'Older turns', async () => {
      try {
        const got = await span(Math.max(1, low - 50), low - 1);
        if (!got) return;
        list.append(...got.slice().reverse().map((t) => turnItem(t, want)));
        low = got.length ? got[0].seq : 1;
        paint();
      } catch (err) { if (id === renderId) older.error(err); }
    }, null);
    older.show(low === 1 && high === total ? `Showing all ${count(total, 'turn')}.` : `Showing ${n(high - low + 1)} of ${count(total, 'turn')}.`, low > 1);
    if (high === total && !newer) return;
    if (!newer) {
      const bar = h('div', { class: 'newer' });
      list.before(bar);
      newer = pagerFoot(bar, 'Newer turns', async () => {
        try {
          const got = await span(high + 1, Math.min(total, high + 50));
          if (!got) return;
          list.prepend(...got.slice().reverse().map((t) => turnItem(t, want)));
          high = got.length ? got[got.length - 1].seq : total;
          paint();
        } catch (err) { if (id === renderId) newer.error(err); }
      }, null);
    }
    newer.show(high < total ? `${count(total - high, 'newer turn')} not shown.` : 'These are the newest turns.', high < total);
  };
  try {
    // a window whose newest turn alone passes max_bytes holds no turns, and a turn can pass the 1 MiB default
    const w = await api('v1/window', { agent, session: name, last: 50, max_bytes: EIGHT_MIB });
    if (id !== renderId) return;
    if (!w.turns.length) { empty(list, ['No turns in this session.']); foot.remove(); note(finding, 'No turns from ', nameOf(agent), ' in this session.'); return; }
    pin = w.as_of_lsn;
    if (forget && Number.isInteger(pin) && pin > 0) forget.enable(true);
    total = w.turns[w.turns.length - 1].seq;
    // a forgotten turn has no time, so the finding names the newest turn shown in full
    const newest = w.turns.slice().reverse().find((t) => t.redacted !== true);
    const hidden = w.turns.filter((t) => t.redacted === true).length;
    let shown = w.turns;
    // a link to a turn older than these reads a window around it, however far back it is
    if (want !== null && want < shown[0].seq) {
      const at = Math.max(1, want - 25);
      shown = await span(at, Math.min(total, at + 49));
      if (!shown) return;
      if (!shown.length) shown = w.turns;
    }
    put(done(list), ...shown.slice().reverse().map((t) => turnItem(t, want)));
    low = shown[0].seq;
    high = shown[shown.length - 1].seq;
    const who = h('span', { class: 'who' }, nameOf(agent));
    if (!newest) say(finding, who, total === 1 ? ' saved 1 turn here. It is forgotten.' : ` saved ${count(total, 'turn')} here. ${hidden === total ? 'All' : `The newest ${n(hidden)}`} are forgotten.`);
    else if (total === 1) say(finding, who, ` saved 1 turn here, ${whenWords(newest.commit_time_ns)}.`);
    else {
      const which = newest.seq === total ? 'The newest' : 'The newest shown';
      const forgot = hidden ? ' The count includes forgotten turns.' : '';
      say(finding, who, ` saved ${count(total, 'turn')} here. ${which} came ${whenWords(newest.commit_time_ns)}, ${ago(newest.commit_time_ns)}.${forgot}`);
    }
    paint();
    list.querySelector('[aria-current="true"]')?.scrollIntoView({ block: 'center' });
  } catch (err) { if (id !== renderId) return; failed(list, err); foot.remove(); say(finding, errorShort(err)); }
}

// 4. Facts: the current value of every key, grouped by prefix
function factRow(f, group) {
  return h('li', { class: 'fact-row linked' },
    h('a', { class: 'key row-link', href: href('fact', { key: f.key }) }, f.key.slice(group.length) || f.key),
    h('p', { class: 'rec-text' }, preview(f.content)),
    h('span', { class: 'rec-agent' }, nameOf(f.agent)),
    h('p', { class: 'rec-meta' }, 'by ', h('span', { class: 'who' }, nameOf(f.agent))),
    h('span', { class: 'rec-when' }, timeCell(f.commit_time_ns), h('span', { class: 'lsn' }, 'LSN ' + f.lsn)));
}
async function factsScreen(main) {
  const id = renderId;
  const finding = titleRow(main, 'Facts');
  const holder = card('Current values');
  main.append(holder.el);
  busy(holder.body, 6);
  let data;
  try { data = await allFacts(); } catch (err) { if (id !== renderId) return; failed(holder.body, err); say(finding, errorShort(err)); return; }
  if (id !== renderId) return;
  const facts = data.facts;
  let next = data.next;
  if (!facts.length && next === null) {
    empty(holder.body, ['No facts yet. An agent saves one with the ', code('fact_set'), ' tool, under ', code('user/'), ' for rules or ', code('repo/<repo>/'), ' for a repo.']);
    note(finding, 'No facts yet.');
    return;
  }
  const rank = (g) => (g === 'user/' ? 0 : g.startsWith('repo/') ? 1 : g ? 2 : 3);
  let cards = [holder.el];
  let more = null;
  let moreCard = null;
  // Until the list is complete the groups show the facts loaded and a last card offers the rest. Only a complete
  // list tells how many keys were deleted.
  const paint = () => {
    const groups = new Map();
    for (const f of facts) {
      const g = groupOf(f.key);
      if (!groups.has(g)) groups.set(g, []);
      groups.get(g).push(f);
    }
    const order = [...groups.keys()].sort((a, b) => rank(a) - rank(b) || (a < b ? -1 : a > b ? 1 : 0));
    const fresh = order.map((g) => {
      const c = card(g ? code(g) : 'Keys with no prefix', h('span', { class: 'card-note' }, count(groups.get(g).length, 'fact')));
      c.body.append(h('ol', { class: 'rows' }, groups.get(g).map((f) => factRow(f, g))));
      return c.el;
    });
    const anchor = cards[0] || moreCard;
    if (anchor) anchor.before(...fresh); else main.append(...fresh);
    for (const el of cards) el.remove();
    cards = fresh;
    if (next !== null) {
      say(finding, `The first ${count(facts.length, 'fact')} with a value, in ${count(order.length, 'group')}. More keys follow.`);
      if (!more) {
        const foot = h('div', { class: 'card-foot' });
        moreCard = h('section', { class: 'card', 'aria-label': 'More facts' }, foot);
        main.append(moreCard);
        more = pagerFoot(foot, 'Load more facts', async () => {
          try {
            const page = await allFacts(next);
            if (id !== renderId) return;
            facts.push(...page.facts);
            next = page.next;
            paint();
          } catch (err) { if (id === renderId) more.error(err); }
        }, null);
      }
      more.show(`Showing ${count(facts.length, 'fact')}. The rest are not loaded.`, true);
      return;
    }
    say(finding, `${count(facts.length, 'fact')} hold a value, in ${count(order.length, 'group')}.`);
    if (more) more.show(`Showing all ${count(facts.length, 'fact')}.`, false);
    deleted();
  };
  // Stats count the keys of every tenant, deleted ones too. The home holds 1 tenant, so only there is the gap this
  // tenant's deleted keys.
  const deleted = async () => {
    try {
      const info = await infoReady;
      if (id !== renderId || !info || info.store !== 'home') return;
      const s = await api('v1/stats');
      if (id !== renderId) return;
      // stats count forgotten keys too, and the list skips them
      const gone = anyForgotten(s) ? 'deleted or forgotten' : 'deleted';
      if (s.tenants <= 1 && s.facts > facts.length) finding.append(` ${count(s.facts - facts.length, 'more key')} ${s.facts - facts.length === 1 ? 'was' : 'were'} ${gone}.`);
    } catch (err) { if (!(err instanceof ApiError)) throw err; }
  };
  paint();
}

// 4b. Fact: the current value and every revision, newest first, deletes marked
async function factScreen(main, p) {
  const key = p.get('key') || '';
  const group = groupOf(key);
  const finding = titleRow(main, key ? key.slice(group.length) || key : 'Fact', [h('a', { href: href('facts') }, 'Facts'), group ? h('span', null, group) : null].filter(Boolean));
  if (!key) { note(finding, 'Open a fact from the list.'); return; }
  const now = card('Current value');
  const revs = card('Revisions', h('span', { class: 'card-note' }, 'Newest first'));
  const near = card(group ? ['Also under ', code(group)] : 'Other keys', h('a', { class: 'link', href: href('facts') }, 'All facts'));
  main.append(now.el, revs.el, near.el);
  siblings(near, key, group);
  busy(now.body, 1);
  busy(revs.body, 3);
  const id = renderId;
  const info = await infoReady;
  if (id !== renderId) return;
  // The LSN of the newest revision shown. A forget hides revisions up to it, so a later one stays visible.
  let pin = null;
  const forget = canForget(info) ? forgetControls({
    label: 'Forget this key', noun: 'fact key', screen: 'fact',
    title: () => 'Forget this key?',
    later: 'Revisions written after this page loaded stay visible.',
    items: () => (pin === null ? null : [{ id: JSON.stringify(['key', key]), name: code(key), selector: { key }, upTo: pin }]),
  }) : null;
  const edit = canForget(info) ? h('button', { class: 'btn', type: 'button', 'aria-disabled': 'true' }, 'Edit') : null;
  const editStatus = h('p', { class: 'forget-status', role: 'status' });
  const saved = afterEdit && afterEdit.key === key ? afterEdit.message : null;
  afterEdit = null;
  if (forget) {
    now.el.before(h('div', { class: 'toolbar' }, edit, forget.button, forget.status, editStatus));
    forget.placed();
  }
  if (saved) {
    editStatus.textContent = saved;
    edit.focus({ preventScroll: true });
  }
  // 1 read, so the current value, a delete and the revisions all come from the same snapshot of the store
  let hist;
  try { hist = await api('v1/facts/history', { key, max_bytes: EIGHT_MIB }); } catch (err) {
    if (id !== renderId) return;
    failed(now.body, err); failed(revs.body, err); say(finding, errorShort(err));
    return;
  }
  if (id !== renderId) return;
  const list = hist.revisions;
  if (!list.length) { empty(now.body, ['No fact has the key ', code(key), '.']); revs.el.remove(); note(finding, 'No such fact.'); if (forget) forget.button.remove(); if (edit) edit.remove(); return; }
  // the newest revision is the current value, unless it is a delete or forgotten
  const last = list[0];
  const cur = last.deleted || last.redacted === true ? null : last;
  pin = last.lsn;
  if (forget) forget.enable(last.redacted !== true);
  // Only a current value is edited. A deleted or forgotten key has none.
  if (edit && cur) {
    edit.removeAttribute('aria-disabled');
    edit.addEventListener('click', () => {
      if (edit.getAttribute('aria-disabled') === 'true') return;
      edit.setAttribute('aria-disabled', 'true');
      editStatus.textContent = '';
      openEditor(now.body, key, cur);
    });
  } else if (edit) edit.remove();
  // truncated: the store lists only its newest revisions, at most 16 and 8 MiB of them. The log keeps every one.
  const shown = `${count(list.length, 'revision')}${hist.truncated ? ' shown' : ''}`;
  const line = (label, ...v) => h('span', null, label, ' ', h('b', null, v));
  if (cur) {
    put(done(now.body), h('p', { class: 'lead' }, breakable(cur.content)),
      h('p', { class: 'facts-line' }, line('Key', code(key)), line('Set by', nameOf(cur.agent)), line('At', timeCell(cur.commit_time_ns)), line('LSN', fig(String(cur.lsn)))),
      cur.meta === null || cur.meta === undefined ? null : h('p', { class: 'meta-json' }, breakable('meta ' + JSON.stringify(cur.meta))));
    say(finding, `${shown}. Last set by `, h('span', { class: 'who' }, nameOf(cur.agent)), ` ${whenWords(cur.commit_time_ns)}.`);
  } else if (last.redacted === true) {
    empty(now.body, ['No current value. This key was forgotten.']);
    say(finding, `${shown}. This key was forgotten.`);
  } else {
    empty(now.body, ['No current value. ', h('b', null, nameOf(last.agent)), ` deleted this key ${whenWords(last.commit_time_ns)}, at LSN ${last.lsn}.`]);
    say(finding, `${shown}. Deleted ${whenWords(last.commit_time_ns)}.`);
  }
  put(done(revs.body), h('ol', { class: 'rows' }, list.map((r) => (r.redacted === true ? h('li', { class: 'rev is-forgotten' },
    h('span', { class: 'rec-lsn' }, String(r.lsn)),
    h('p', { class: 'rec-text' }, forgottenPill(r)),
    h('span', { class: 'rec-when' }, h('span', { class: 'lsn' }, 'LSN ' + r.lsn))) : h('li', { class: 'rev' },
    h('span', { class: 'rec-lsn' }, String(r.lsn)),
    r.deleted
      ? h('p', { class: 'rec-text is-deleted' }, h('span', { class: 'pill' }, 'Deleted'), 'The key held no value after this.')
      : h('p', { class: 'rec-text' }, r === cur ? h('span', { class: 'pill' }, 'Current') : null, breakable(r.content)),
    h('span', { class: 'rec-agent' }, nameOf(r.agent)),
    h('p', { class: 'rec-meta' }, 'by ', h('span', { class: 'who' }, nameOf(r.agent))),
    h('span', { class: 'rec-when' }, timeCell(r.commit_time_ns), h('span', { class: 'lsn' }, 'LSN ' + r.lsn)))))),
    hist.truncated ? h('p', { class: 'chart-note' }, 'Older revisions are not listed here. ', h('a', { class: 'link', href: href('log', { kind: 'fact' }) }, 'The log'), ' keeps every one.') : null);
}

// Up to 6 other keys of the fact's group. Keys with no prefix lie between whole groups of prefixed keys, so for them
// a page that ends inside a group goes on past it. This reads until a 7th turns up or the list ends, at most 20 pages.
async function siblings(near, key, group) {
  const id = renderId;
  busy(near.body, 3);
  try {
    const others = [];
    let after;
    let ended = false;
    for (let i = 0; i < 20 && others.length < 7 && !ended; i++) {
      const page = await api('v1/facts/list', { prefix: group || undefined, after, limit: 8 });
      if (id !== renderId) return;
      others.push(...page.facts.filter((f) => f.key !== key && groupOf(f.key) === group));
      ended = page.next === null;
      after = page.next;
      const slash = group || ended ? -1 : after.indexOf('/');
      if (slash > 0) after = pastGroup(after.slice(0, slash + 1), after) || after;
    }
    const all = h('a', { class: 'link', href: href('facts') }, 'See them all');
    if (!others.length) { empty(near.body, ended ? ['No other fact shares this prefix.'] : ['None turned up in the keys read so far. ', all, '.']); return; }
    put(done(near.body), h('ol', { class: 'rows' }, others.slice(0, 6).map((f) => factRow(f, group))),
      others.length > 6 ? h('p', { class: 'chart-note' }, 'More keys share this prefix. ', all, '.')
        : ended ? null : h('p', { class: 'chart-note' }, 'More keys may share this prefix. ', all, '.'));
  } catch (err) { if (id === renderId) failed(near.body, err); }
}

// 4c. Tree: the fact keys as folders of `/` path segments, as `atticdb tree` draws them. Each folder shows how many
// facts are under it and its newest change. A folder draws its rows only when it opens, at most TREE_ROWS at a time,
// so a store with many keys stays quick. The folders the chat-start block reads for the picked repo get a pill.
const TREE_ROWS = 200;
const treeNode = () => ({ facts: 0, newest: 0, fact: null, kids: new Map() });
// Adds a fact under `root`. A folder's name ends in `/` and a key's never does, so `a` and `a/` can both be there.
// Facts come in key order, so each folder's children do too.
function treeAdd(root, f) {
  const parts = f.key.split('/');
  const ns = Number(f.commit_time_ns);
  let node = root;
  for (let i = 0; ; i++) {
    node.facts++;
    node.newest = Math.max(node.newest, ns);
    if (i === parts.length) { node.fact = f; return; }
    const name = i < parts.length - 1 ? parts[i] + '/' : parts[i];
    if (!node.kids.has(name)) node.kids.set(name, treeNode());
    node = node.kids.get(name);
  }
}
// An empty segment, as in `a/` or `a//b`, shows as (empty), as in `atticdb tree`.
const treeName = (name) => (name === '' || name === '/' ? h('span', { class: 'muted' }, name ? '(empty)/' : '(empty)') : name);
// `ctx`: `open`, the paths of open folders, kept across a repaint. `marks`, the chat-start prefixes and the facts the
// block reads from each. `folders`, each drawn folder by path, so marks that answer late reach it.
function treeRows(ul, path, node, ctx, from = 0) {
  const names = [...node.kids.keys()];
  const end = Math.min(names.length, from + TREE_ROWS);
  for (let i = from; i < end; i++) {
    const name = names[i];
    const kid = node.kids.get(name);
    const at = path + name;
    if (kid.fact) {
      ul.append(h('li', { class: 'tree-item' }, h('a', { class: 'tree-row', href: href('fact', { key: kid.fact.key }) },
        h('span', { class: 'tree-name key' }, treeName(name)), h('span', { class: 'tree-when' }, timeCell(kid.newest)))));
    } else ul.append(treeFolder(name, at, kid, ctx));
  }
  if (end < names.length) {
    const left = names.length - end;
    const more = h('button', { class: 'text-btn', type: 'button' }, left > TREE_ROWS ? `Show ${n(TREE_ROWS)} more of ${n(left)}` : `Show the last ${n(left)}`);
    const li = h('li', { class: 'tree-item tree-more' }, more);
    more.addEventListener('click', () => {
      li.remove();
      const first = ul.children.length;
      treeRows(ul, path, node, ctx, end);
      ul.children[first]?.querySelector('a, summary')?.focus();
    });
    ul.append(li);
  }
}
function treeFolder(name, path, node, ctx) {
  const pill = h('span', { class: 'tree-pill' });
  const summary = h('summary', { class: 'tree-row' }, h('span', { class: 'tree-name key' }, treeName(name)),
    h('span', { class: 'tree-count' }, count(node.facts, 'fact')), pill, h('span', { class: 'tree-when' }, timeCell(node.newest)));
  const kids = h('ul', { class: 'tree' });
  const det = h('details', null, summary, kids);
  let drawn = false;
  const draw = () => { if (!drawn) { drawn = true; treeRows(kids, path, node, ctx); } };
  // A click, Enter and Space included, draws the rows before the folder opens. `toggle` comes a task later.
  summary.addEventListener('click', () => { if (!det.open) draw(); });
  det.addEventListener('toggle', () => {
    if (det.open) { ctx.open.add(path); draw(); } else ctx.open.delete(path);
  });
  ctx.folders.set(path, { det, draw, pill, node });
  treeMark(ctx, path);
  if (ctx.open.has(path)) { draw(); det.open = true; }
  return h('li', { class: 'tree-item' }, det);
}
// The pill on a folder the chat-start block reads, and how many of its facts the block reads when not all.
function treeMark(ctx, path) {
  const f = ctx.folders.get(path);
  if (!f || !ctx.marks || !ctx.marks.from.includes(path)) return;
  const each = ctx.marks.each;
  put(f.pill, h('span', { class: 'pill' }, 'Chat start'),
    f.node.facts > each ? h('span', { class: 'muted' }, ` reads the first ${n(each)}`) : null);
}
// Opens the folders down to `path`, drawing each, so a marked folder is in view.
function treeReveal(ctx, path) {
  let at = 0;
  while ((at = path.indexOf('/', at) + 1) > 0) {
    const f = ctx.folders.get(path.slice(0, at));
    if (!f) return;
    f.draw();
    f.det.open = true;
    ctx.open.add(path.slice(0, at));
  }
}
async function treeScreen(main, p) {
  const id = renderId;
  const finding = titleRow(main, 'Tree');
  const toolbar = h('div', { class: 'toolbar', hidden: true });
  const holder = card('Keys', h('a', { class: 'link', href: href('facts') }, 'See as a list'));
  main.append(toolbar, holder.el);
  busy(holder.body, 6);
  let data;
  try { data = await allFacts(); } catch (err) { if (id !== renderId) return; failed(holder.body, err); say(finding, errorShort(err)); toolbar.remove(); return; }
  if (id !== renderId) return;
  const facts = data.facts;
  let next = data.next;
  if (!facts.length && next === null) {
    toolbar.remove();
    empty(holder.body, ['No facts yet. An agent saves one with the ', code('fact_set'), ' tool, under ', code('user/'), ' for rules or ', code('repo/<repo>/'), ' for a repo.']);
    note(finding, 'No facts yet.');
    return;
  }
  const ctx = { open: new Set(), marks: null, folders: new Map() };
  let root;
  let more = null;
  const paint = () => {
    root = treeNode();
    for (const f of facts) treeAdd(root, f);
    ctx.folders = new Map();
    const ul = h('ul', { class: 'tree tree-root' });
    treeRows(ul, '', root, ctx);
    put(done(holder.body), ul);
    tell();
  };
  const tell = () => {
    const folders = [...root.kids.values()].filter((k) => !k.fact).length;
    const m = ctx.marks;
    const block = !m ? '' : m.from.length ? [' A new chat in ', h('b', null, m.repo), ' reads facts from ', m.from.map((x, i) => [i ? ' and ' : '', code(x)]), '.']
      : [' A new chat in ', h('b', null, m.repo), m.hasBlock ? ' starts with a first-run hint.' : ' starts with no memory block.'];
    say(finding, `${count(facts.length, 'fact')} hold a value, in ${count(folders, 'top folder')}.`, next !== null ? ' More keys follow.' : '', block);
  };
  paint();
  if (next !== null) {
    const foot = h('div', { class: 'card-foot' });
    holder.el.append(foot);
    more = pagerFoot(foot, 'Load more facts', async () => {
      try {
        const page = await allFacts(next);
        if (id !== renderId) return;
        facts.push(...page.facts);
        next = page.next;
        paint();
        more.show(next === null ? `Showing all ${count(facts.length, 'fact')}.` : `Showing ${count(facts.length, 'fact')}. The rest are not loaded.`, next !== null);
      } catch (err) { if (id === renderId) more.error(err); }
    }, null);
    more.show(`Showing ${count(facts.length, 'fact')}. The rest are not loaded.`, true);
  }
  // The chat-start block reads only the home, so other stores get no marks.
  const info = await infoReady;
  if (id !== renderId || !info || info.store !== 'home') { toolbar.remove(); return; }
  const repos = [...(root.kids.get('repo/')?.kids.keys() || [])].filter((k) => k.endsWith('/') && k !== '/').map((k) => k.slice(0, -1));
  let repo = p.get('repo');
  if (!repo) {
    try { repo = newestRepo((await newestRecords(50)) || []); } catch (err) { if (!(err instanceof ApiError)) throw err; }
    if (id !== renderId) return;
    if (!repo || !repos.includes(repo)) repo = repos[0] || repo;
  }
  if (!repo) { toolbar.remove(); return; }
  if (!repos.includes(repo)) repos.push(repo);
  repos.sort();
  const select = h('select', { class: 'input', id: 'tree-repo' }, repos.map((r) => h('option', { value: r, selected: r === repo }, r)));
  select.addEventListener('change', () => { location.hash = href('tree', { repo: select.value }); });
  put(toolbar, h('label', { for: 'tree-repo' }, 'Chat start in'), select, h('a', { class: 'link', href: href('chat-start', { repo }) }, 'See the block'));
  toolbar.hidden = false;
  let b;
  try { b = await api('block', { repo }); } catch (err) {
    if (id !== renderId) return;
    if (!(err instanceof ApiError)) throw err;
    toolbar.append(h('span', { class: 'muted' }, errorShort(err)));
    return;
  }
  if (id !== renderId) return;
  ctx.marks = { repo, from: Array.isArray(b.from) ? b.from : [], each: b.facts_per_prefix, hasBlock: typeof b.block === 'string' };
  for (const prefix of ctx.marks.from) treeReveal(ctx, prefix);
  for (const path of ctx.folders.keys()) treeMark(ctx, path);
  tell();
}

// Graph: facts and their links, with a text list for keyboards and screen readers.
const GRAPH_WIDTH = 640;
const GRAPH_HEIGHT = 640;
let graphCache = null;
function graphLabel(node, limit = 22) {
  const key = node.type === 'fact' ? node.key.slice(node.group.length) || node.key : node.label;
  return key.length > limit ? key.slice(0, limit - 1) + '\u2026' : key;
}
function graphRoute(folder, key) {
  return href('graph', { ...(folder ? { folder } : {}), ...(key ? { key } : {}) });
}
function graphLabelPositions(nodes, pos, show, fontSize) {
  const placed = [], labels = new Map();
  const gap = 12, margin = 4, height = fontSize * 1.15;
  const limit = Math.min(fontSize >= 20 ? (nodes.length > 12 ? 14 : 18) : 22,
    Math.floor((GRAPH_WIDTH / 2 - gap - margin) / (fontSize * 0.61)));
  for (const node of nodes) {
    if (node.type !== 'ref') continue;
    const at = pos.get(node.id), width = node.label.length * fontSize * 0.61;
    placed.push({ x: at.x - width / 2, y: at.y - fontSize * 0.9, width, height });
  }
  const ordered = [...nodes].sort((a, b) => {
    const ay = pos.get(a.id).y, by = pos.get(b.id).y;
    return Math.min(ay, GRAPH_HEIGHT - ay) - Math.min(by, GRAPH_HEIGHT - by);
  });
  for (const node of ordered) {
    if (!show(node) || node.type === 'ref') continue;
    const at = pos.get(node.id), text = graphLabel(node, limit);
    const width = text.length * fontSize * 0.61;
    const sides = [at.x >= GRAPH_WIDTH / 2, at.x < GRAPH_WIDTH / 2];
    const available = sides.filter((side) => side ? at.x - gap - width >= margin : at.x + gap + width <= GRAPH_WIDTH - margin);
    for (let i = 0; i < 71; i++) {
      const offset = 4 + (i % 2 ? -1 : 1) * Math.ceil(i / 2) * 8;
      const y = at.y + offset;
      if (y - fontSize * 0.9 < margin || y + fontSize * 0.25 > GRAPH_HEIGHT - margin) continue;
      let rect, left;
      for (const side of available) {
        const x = side ? at.x - gap - width : at.x + gap;
        const candidate = { x, y: y - fontSize * 0.9, width, height };
        if (placed.some((p) => candidate.x < p.x + p.width + 1 && p.x < candidate.x + candidate.width + 1 &&
          candidate.y < p.y + p.height + 1 && p.y < candidate.y + candidate.height + 1)) continue;
        rect = candidate; left = side; break;
      }
      if (!rect) continue;
      placed.push(rect);
      labels.set(node.id, { x: left ? -gap : gap, y: offset, anchor: left ? 'end' : 'start', text });
      break;
    }
    if (!labels.has(node.id) && available.length) {
      const left = available[0];
      const y = Math.max(fontSize * 0.9 + margin, Math.min(GRAPH_HEIGHT - fontSize * 0.25 - margin, at.y + 4));
      labels.set(node.id, { x: left ? -gap : gap, y: y - at.y, anchor: left ? 'end' : 'start', text });
    }
  }
  return labels;
}
function graphNode(node, pos, selected, neighbours, label, folder) {
  const active = selected === node.id;
  const dim = selected && !active && !neighbours.has(node.id);
  const linked = node.type !== 'ref';
  const attrs = { class: 'graph-node ' + node.type + (active ? ' selected' : '') + (dim ? ' dim' : ''), transform: `translate(${pos.x} ${pos.y})` };
  if (linked) {
    attrs.href = node.type === 'folder' ? graphRoute(node.group || ':') : graphRoute(folder, node.key);
    if (active) attrs['aria-current'] = 'true';
  }
  const shape = node.type === 'folder' ? svg('rect', { x: '-6', y: '-6', width: '12', height: '12', rx: '2' })
    : node.type === 'ref' ? svg('text', { class: 'graph-issue', 'text-anchor': 'middle', y: '4' }, node.label)
      : svg('circle', { r: '5' });
  const text = label ? svg('text', { class: 'graph-label', x: label.x, y: label.y, 'text-anchor': label.anchor }, label.text) : null;
  return svg(linked ? 'a' : 'g', attrs, svg('title', null, node.type === 'fact' ? node.key : node.label), shape, text);
}
function graphLinks(g, folder, selected) {
  const nodes = new Map(g.nodes.map((node) => [node.id, node]));
  const factLink = (node) => h('a', { href: graphRoute(folder, node.key), class: 'graph-key' }, node.key);
  const { rows: list, left } = pickLinks(g.links, selected);
  if (!list.length) return h('p', { class: 'muted' }, g.partial ? 'No links found in the part that was read.'
    : ['No links between facts yet. An agent adds one with ', code('relates_to'), ' in ', code('fact_set'), "'s meta."]);
  const type = { relates: 'relates to', mentions: 'mentions', ref: 'cites' };
  return [h('ul', { class: 'graph-links' }, list.map((e) => {
    const from = nodes.get(e.from), to = nodes.get(e.to);
    const active = selected && (e.from === selected || e.to === selected);
    return h('li', { class: active ? 'graph-link-active' : null }, factLink(from),
      h('span', { class: 'muted' }, ' ' + type[e.type] + ' '),
      e.type === 'ref' ? h('span', null, to.label, ' in ', code(to.group || 'keys with no prefix')) : factLink(to));
  })), left ? h('p', { class: 'muted' }, `Showing 200 of ${n(g.links.length)} links. Select a fact to see its own.`) : null];
}
function graphDetails(g, facts, folder, key) {
  const fact = facts.find((f) => f.key === key);
  if (!fact) return h('p', { class: 'muted' }, 'Select a fact to see its value and links.');
  const nodes = new Map(g.nodes.map((node) => [node.id, node]));
  const outgoing = [], incoming = [];
  for (const e of g.links) {
    if (e.type === 'in' || e.type === 'ref') continue;
    if (e.from === 'fact:' + key) outgoing.push([e.type, nodes.get(e.to).key]);
    if (e.to === 'fact:' + key) incoming.push([e.type, nodes.get(e.from).key]);
  }
  const links = (title, items) => {
    const { rows, left } = pickLinks(items);
    return h('div', { class: 'graph-detail-links' }, h('h3', null, title),
      rows.length ? h('ul', null, rows.map(([type, other]) => h('li', null,
        h('a', { class: 'graph-key', href: graphRoute(folder, other) }, other), ' ', h('span', { class: 'muted' }, '(' + type + ')'))))
        : h('p', { class: 'muted' }, 'None'),
      left ? h('p', { class: 'muted' }, `Showing 200 of ${n(items.length)} links.`) : null);
  };
  return [h('p', { class: 'graph-detail-key' }, code(key)), h('p', { class: 'graph-preview' }, preview(fact.content)),
    links('Links to', outgoing), links('Linked from', incoming),
    h('a', { class: 'link', href: href('fact', { key }) }, 'Open fact')];
}
async function graphScreen(main, p) {
  const id = renderId;
  const finding = titleRow(main, 'Graph');
  const toolbar = h('div', { class: 'toolbar' });
  const chart = card('Facts and links', null, 'span-7 graph-chart');
  const detail = card('Details', null, 'span-5 graph-details');
  const links = card('Links', null, 'graph-list');
  main.append(toolbar, h('div', { class: 'grid' }, chart.el, detail.el), links.el);
  busy(chart.body, 6);
  busy(detail.body, 1);
  busy(links.body, 2);
  try {
    if (!graphCache) {
      const data = await allFacts();
      if (id !== renderId) return;
      graphCache = { data, loaded: new Date() };
    }
  } catch (err) { if (id !== renderId) return; failed(chart.body, err); detail.el.remove(); links.el.remove(); say(finding, errorShort(err)); return; }
  if (id !== renderId) return;
  const { data, loaded } = graphCache;
  main.querySelector('.stamp').textContent = 'Loaded ' + TIME.format(loaded);
  const facts = data.facts;
  if (!facts.length && data.next === null) {
    toolbar.remove(); detail.el.remove(); links.el.remove();
    empty(chart.body, ['No facts yet. An agent saves one with the ', code('fact_set'), ' tool, under ', code('user/'), ' for rules or ', code('repo/<repo>/'), ' for a repo.']);
    note(finding, 'No facts yet.');
    return;
  }
  const folder = p.get('folder') || '';
  const key = p.get('key') || '';
  const groups = [...new Set(facts.map((f) => groupOf(f.key)))].sort();
  const group = folder === ':' ? '' : folder;
  if (folder && !groups.includes(group)) groups.push(group);
  const select = h('select', { class: 'input', id: 'graph-folder' }, h('option', { value: '', selected: !folder }, 'All'),
    groups.map((g) => h('option', { value: g || ':', selected: g === group && Boolean(folder) }, g || 'Keys with no prefix')));
  select.addEventListener('change', () => { location.hash = graphRoute(select.value); });
  put(toolbar, h('label', { for: 'graph-folder' }, 'Folder'), select,
    h('div', { class: 'graph-legend', 'aria-label': 'Legend' },
      h('span', null, h('i', { class: 'legend-fact', 'aria-hidden': 'true' }), 'fact'),
      h('span', null, h('i', { class: 'legend-ref', 'aria-hidden': 'true' }), 'issue'),
      h('span', null, h('i', { class: 'legend-folder', 'aria-hidden': 'true' }), 'folder'),
      h('span', null, h('i', { class: 'legend-link', 'aria-hidden': 'true' }), 'link')));
  const g = filterGraph(facts, folder);
  const linksCount = g.links.length;
  const selected = key && g.nodes.some((n) => n.id === 'fact:' + key) ? 'fact:' + key : '';
  const neighbours = new Set(selected ? [selected] : []);
  if (selected) for (const e of g.edges) {
    if (e.from === selected) neighbours.add(e.to);
    if (e.to === selected) neighbours.add(e.from);
  }
  say(finding, `${count(g.facts, 'fact')}, ${count(linksCount, 'link')}.`,
    g.missing && data.next === null ? ` ${count(g.missing, 'link')} ${g.missing === 1 ? 'points' : 'point'} to facts that are gone.` : '',
    data.next !== null ? ` Read the first ${count(facts.length, 'fact')} only.` : '',
    g.refsLeft ? ` Left out ${count(g.refsLeft, 'less-cited issue')}.` : '',
    g.partial ? ` Some links left out of ${count(g.partial, 'long fact')}.` : '',
    g.left ? ` Showing the newest ${n(g.facts)} of ${n(g.facts + g.left)} facts. Pick a folder to see fewer.` : '');
  if (!g.facts) {
    empty(chart.body, ['No facts in this folder.']);
    empty(detail.body, ['Select a fact to see its value and links.']);
    empty(links.body, ['No links in this folder.']);
    return;
  }
  const pos = layoutGraph(g, { width: GRAPH_WIDTH, height: GRAPH_HEIGHT });
  const fontSize = parseFloat(getComputedStyle(main).getPropertyValue('--graph-label-size'));
  const labels = graphLabelPositions(g.nodes, pos, (node) => g.facts <= 40 || node.type === 'folder' || neighbours.has(node.id), fontSize);
  const canvas = svg('svg', { viewBox: `0 0 ${GRAPH_WIDTH} ${GRAPH_HEIGHT}`, role: 'group', 'aria-label': 'Fact graph', class: 'graph-svg' },
    g.edges.map((e) => {
      const a = pos.get(e.from), b = pos.get(e.to);
      return svg('line', { x1: a.x, y1: a.y, x2: b.x, y2: b.y,
        class: 'graph-edge ' + e.type + (selected && e.from !== selected && e.to !== selected ? ' dim' : '') });
    }),
    g.nodes.map((node) => graphNode(node, pos.get(node.id), selected, neighbours, labels.get(node.id), folder)));
  put(done(chart.body), canvas);
  put(done(detail.body), graphDetails(g, facts, folder, key));
  put(done(links.body), graphLinks(g, folder, selected));
}

// 6. Chat start: the block a new chat in a repo starts with
async function chatStartScreen(main, p) {
  const id = renderId;
  const finding = titleRow(main, 'Chat start');
  const info = await infoReady;
  if (id !== renderId) return;
  if (info && info.store !== 'home') {
    note(finding, `The chat-start hook reads only the home store. This studio reads a ${info.store === 'url' ? 'store at a URL' : 'data dir'}, so no block applies here.`);
    return;
  }
  const tabs = h('nav', { class: 'tabs repos', 'aria-label': 'Repo' });
  const actions = h('span', { class: 'card-actions' });
  const view = card('Block', actions, 'chat-card');
  main.append(tabs, view.el);
  blockSkeleton(view.body);
  let facts;
  let sessions;
  let records = [];
  try {
    [facts, sessions] = await Promise.all([factRepos(), allSessions()]);
    if (id !== renderId) return;
    if (!p.get('repo')) records = (await newestRecords(50)) || [];
  } catch (err) { if (id !== renderId) return; tabs.remove(); failed(view.body, err); say(finding, errorShort(err)); return; }
  if (id !== renderId) return;
  const names = facts.names;
  for (const s of sessions.rows) { const r = s.session.split('@')[0]; if (r) names.add(r); }
  const repo = p.get('repo') || newestRepo(records) || [...names].sort()[0] || '';
  if (!repo) {
    tabs.remove();
    empty(view.body, ['A repo shows here once an agent saves a fact under ', code('repo/<repo>/'), ' or a turn in a session named after the repo.']);
    note(finding, 'No repo yet.');
    return;
  }
  // The picker holds the repo whose block shows, or a phone's select would name another. A link can name any repo,
  // and the newest record can be the delete of a repo's last fact.
  names.add(repo);
  const sorted = [...names].sort();
  put(tabs, sorted.map((r) => h('a', { href: href('chat-start', { repo: r }), 'aria-current': r === repo ? 'page' : null }, r)));
  // a phone picks the repo from a select instead, so the chosen one is never scrolled out of view
  const select = h('select', { class: 'input repo-select', 'aria-label': 'Repo' }, sorted.map((r) => h('option', { value: r, selected: r === repo }, r)));
  select.addEventListener('change', () => { location.hash = href('chat-start', { repo: select.value }); });
  tabs.after(select);
  if (facts.next !== null || sessions.next !== null) {
    select.after(h('p', { class: 'toolbar muted' }, 'Some repos may be missing: the store holds more facts or sessions than this list reads at once.'));
  }
  put(view.heading, repo);
  const copy = h('span');
  put(actions, copy);
  const b = await showBlock(view.body, repo, copy);
  if (id !== renderId) return;
  if (!b) { note(finding, 'No block to show.'); return; }
  if (b.block === null) { note(finding, 'A new chat in ', h('b', null, repo), ' starts with no memory block.'); return; }
  const cut = b.block.endsWith('\n(more in atticdb)');
  say(finding, 'A new chat in ', h('b', null, repo), ` starts with this block: ${n(b.chars)} of ${n(b.max)} characters${cut ? ', cut at the cap' : ''}.`);
  // the key prefixes its facts come from, as the hook reads them
  if (Array.isArray(b.from) && b.from.length) {
    view.body.append(h('p', { class: 'chart-note' }, 'Its facts come from ', b.from.map((x, i) => [i ? ' and ' : '', code(x)]),
      `, at most ${n(b.facts_per_prefix)} each. `, h('a', { class: 'link', href: href('tree', { repo }) }, 'See them in the tree'), '.'));
  }
}

// 7. Health: is the store healthy, and how fast does it ack a write?
function parseHistogram(text, name) {
  const lines = text.split('\n');
  const raw = [];
  for (const line of lines) {
    const m = /^([a-z_]+)_bucket\{le="([^"]+)"\} (\S+)$/.exec(line);
    if (m && m[1] === name) raw.push({ le: m[2] === '+Inf' ? Infinity : Number(m[2]), cum: Number(m[3]) });
  }
  const value = (suffix) => { const line = lines.find((l) => l.startsWith(name + suffix + ' ')); return line ? Number(line.slice(line.indexOf(' ') + 1)) : 0; };
  return { buckets: raw.map((b, i) => ({ ...b, n: b.cum - (i ? raw[i - 1].cum : 0) })), sum: value('_sum'), count: value('_count') };
}
const boundMs = (le) => n(Number((le * 1000).toFixed(3)));
function bucketName(buckets, i) {
  if (buckets[i].le === Infinity) return `over ${boundMs(buckets[i - 1].le)} ms`;
  return i === 0 ? `up to ${boundMs(buckets[0].le)} ms` : `${boundMs(buckets[i - 1].le)} to ${boundMs(buckets[i].le)} ms`;
}
// round, even steps for a count axis: integers, the top tick above the largest bar
function ticks(max) {
  if (max <= 0) return [0, 1, 2, 3, 4];
  const mag = 10 ** Math.floor(Math.log10(max / 4));
  for (const m of [1, 2, 5, 10, 20, 50]) {
    const step = Math.round(m * mag * 1e6) / 1e6;
    if (step < 1) continue;
    const parts = Math.floor(max / step) + 1;
    if (parts <= 5) return Array.from({ length: parts + 1 }, (_, i) => i * step);
  }
  return [0, max * 2];
}
// one column per bucket of the store's fixed bounds, in the one chart hue
function histogram(el, buckets, label) {
  let last = '';
  const draw = () => {
    const W = Math.max(280, Math.floor(el.clientWidth));
    const H = Math.max(216, Math.floor(el.clientHeight));
    if (`${W}x${H}` === last) return;
    last = `${W}x${H}`;
    const left = 40; const top = 22; const foot = 26;
    const plotW = W - left; const plotH = H - top - foot;
    const t = ticks(Math.max(0, ...buckets.map((b) => b.n)));
    const ceil = t[t.length - 1];
    const y = (v) => Math.round(top + plotH - (v / ceil) * plotH) + 0.5;
    const col = plotW / buckets.length;
    const marks = [];
    for (const v of t) {
      marks.push(svg('line', { class: v === 0 ? 'baseline' : 'gridline', x1: left, x2: W, y1: y(v), y2: y(v) }));
      marks.push(svg('text', { x: left - 10, y: y(v) + 4, 'text-anchor': 'end' }, n(v)));
    }
    buckets.forEach((b, i) => {
      const x = left + i * col;
      if (b.n > 0) {
        const bh = (b.n / ceil) * plotH;
        marks.push(svg('rect', { class: 'bar', x: (x + 2).toFixed(1), y: (top + plotH - bh).toFixed(1), width: Math.max(1, col - 4).toFixed(1), height: bh.toFixed(1) },
          svg('title', null, `${bucketName(buckets, i)}: ${count(b.n, 'append')}`)));
        marks.push(svg('text', { class: 'val', x: (x + col / 2).toFixed(1), y: (top + plotH - bh - 6).toFixed(1), 'text-anchor': 'middle' }, n(b.n)));
      }
      if (i % 2 === 0 && b.le !== Infinity) marks.push(svg('text', { x: (x + col / 2).toFixed(1), y: H - 6, 'text-anchor': 'middle' }, boundMs(b.le)));
    });
    put(el, svg('svg', { viewBox: `0 0 ${W} ${H}`, width: W, height: H, role: 'img', 'aria-label': label }, marks));
  };
  draw();
  if ('ResizeObserver' in window) new ResizeObserver(() => requestAnimationFrame(draw)).observe(el);
}
async function healthScreen(main) {
  const finding = titleRow(main, 'Health');
  const kpis = h('dl', { class: 'kpis' });
  const ackNote = h('span', { class: 'card-note' }, 'Buckets by upper bound, in ms');
  const ack = card('Append ack time', ackNote, 'span-7');
  const stages = card('Writer stages', h('span', { class: 'card-note' }, 'Time per group'), 'span-5');
  const index = card('Tape index', h('span', { class: 'card-note' }, 'Resident against budget'), 'span-7');
  const store = card('Store', h('span', { class: 'card-note' }, 'Since the server started'), 'span-5');
  main.append(kpis, h('div', { class: 'grid' }, ack.el, stages.el), h('div', { class: 'grid' }, index.el, store.el));
  const kpi = (label, value, cls) => h('div', { class: 'kpi' }, h('dt', null, label), h('dd', { class: cls || null }, value));
  const labels = ['Health', 'Durable LSN', 'Fact keys', 'Fact revisions', 'Writer groups', 'Busy replies'];
  put(kpis, ...labels.map((l) => kpi(l, h('span', { class: 'sk line', 'aria-hidden': 'true' }))));
  busy(ack.body, 4); busy(stages.body, 4); busy(index.body, 2); busy(store.body, 2);
  const id = renderId;
  let s;
  let text;
  try { [s, text] = await Promise.all([api('v1/stats'), api('metrics')]); } catch (err) {
    if (id !== renderId) return;
    if (statsRefused(err)) { for (const c of [ack, stages, index, store]) empty(c.body, [STATS_REFUSED]); note(finding, STATS_REFUSED); } else {
      for (const c of [ack, stages, index, store]) failed(c.body, err);
      say(finding, errorShort(err));
    }
    put(kpis, ...labels.map((l) => kpi(l, '-', 'zero')));
    return;
  }
  if (id !== renderId) return;
  const num = (v) => [n(v), v === 0 ? 'zero' : null];
  const ok = s.health === 'ok';
  put(kpis, 
    kpi('Health', [h('span', { class: ok ? 'dot' : 'dot bad' }), ok ? 'Healthy' : s.health], 'word'),
    kpi('Durable LSN', ...num(s.durable_lsn)), kpi('Fact keys', ...num(s.facts)), kpi('Fact revisions', ...num(s.fact_revisions)),
    kpi('Writer groups', ...num(s.writer_groups)), kpi('Busy replies', ...num(s.busy_replies)));

  const hist = parseHistogram(text, 'atticdb_append_ack_seconds');
  const total = hist.count;
  const all = hist.buckets.find((b) => total > 0 && b.cum >= total);
  const half = hist.buckets.find((b) => total > 0 && b.cum >= total / 2);
  const chart = h('div', { class: 'chart' });
  put(done(ack.body), chart);
  if (total > 0) ackNote.textContent = `Buckets by upper bound, in ms. Mean ${ms3((hist.sum / total) * 1e9)} ms`;
  histogram(chart, hist.buckets, total ? `${count(total, 'append')}, all ${all.le === Infinity ? 'counted' : 'under ' + boundMs(all.le) + ' ms'}` : 'No appends yet');

  const rows = [['Write', s.writer_write_ns, s.writer_write_max_ns], ['Sync', s.writer_sync_ns, s.writer_sync_max_ns], ['Publish', s.writer_publish_ns, s.writer_publish_max_ns], ['Reply', s.writer_reply_ns, null]];
  const sum = rows.reduce((a, r) => a + r[1], 0);
  const g = s.writer_groups;
  // the group row adds up the figures as shown, so the column sums on screen
  const means = rows.map((r) => (g ? Number(ms3(r[1] / g)) : null));
  // shares in tenths that add up to 100.0%: each rounded down, then the tenths left go to the largest remainders
  const exact = rows.map((r) => (sum ? (r[1] / sum) * 1000 : 0));
  const tenths = exact.map(Math.floor);
  const order = exact.map((_, i) => i).sort((a, b) => (exact[b] - tenths[b]) - (exact[a] - tenths[a]));
  for (let k = 0, left = sum ? 1000 - tenths.reduce((a, b) => a + b, 0) : 0; k < left; k++) tenths[order[k]]++;
  const shares = tenths.map((t) => t / 10);
  const cell = (v) => h('td', { class: v === '-' || v === '0.000' ? 'n zero' : 'n' }, v);
  put(done(stages.body), h('table', null,
    h('thead', null, h('tr', null, h('th', null, 'Stage'), h('th', { class: 'n' }, 'Mean, ms'), h('th', { class: 'n' }, 'Max, ms'), h('th', { class: 'n' }, 'Share'))),
    h('tbody', null, rows.map(([label, , max], i) => h('tr', null, h('td', null, label), cell(g ? means[i].toFixed(3) : '-'), cell(max === null ? '-' : ms3(max)), cell(sum ? `${shares[i].toFixed(1)}%` : '-')))),
    h('tfoot', null, h('tr', null, h('td', null, 'Group'), cell(g ? means.reduce((a, b) => a + b, 0).toFixed(3) : '-'), cell('-'),
      cell(sum ? `${shares.reduce((a, b) => a + b, 0).toFixed(1)}%` : '-')))));

  const used = s.tape_index_resident_bytes;
  const budget = s.tape_index_budget_bytes;
  const fill = h('div', { class: 'meter-fill ink' });
  fill.style.setProperty('width', `${budget ? Math.min(100, (used / budget) * 100).toFixed(2) : 0}%`);
  const kv = (label, v) => [h('dt', null, label), h('dd', { class: v === 0 ? 'zero' : null }, typeof v === 'number' ? n(v) : v)];
  put(done(index.body), 
    h('div', { class: 'meter' }, h('span', null, h('b', null, size(used)), ' resident'), h('span', null, 'budget ', h('b', null, size(budget))),
      h('div', { class: 'meter-track', role: 'meter', 'aria-label': 'Tape index residency', 'aria-valuemin': '0', 'aria-valuemax': String(budget), 'aria-valuenow': String(used) }, fill)),
    h('p', { class: 'chart-note' }, used > 0 && budget > 0 ? `The budget holds about ${n(Math.floor(budget / used))} times today's index.` : 'The index is empty.'),
    h('dl', { class: 'kv' }, kv('Share of budget', budget ? `${((used / budget) * 100).toFixed(1)}%` : '-'), kv('Page evictions', s.tape_index_page_evictions),
      kv('Dirty page evictions', s.tape_index_dirty_page_evictions), kv('Page reloads', s.tape_index_page_reloads)));
  const readOnly = /^atticdb_read_only (\S+)$/m.exec(text);
  put(done(store.body), h('dl', { class: 'kv first' }, kv('Tenants', s.tenants), kv('Read only', readOnly ? (readOnly[1] === '0' ? 'No' : 'Yes') : '-'),
    kv('Window reads', s.window_reads), kv('Checkpoint pending', size(s.checkpoint_pending_bytes)), kv('Checkpoint saves', s.checkpoint_saves),
    kv('Instance', h('span', { title: String(s.instance || '-') }, String(s.instance || '-').slice(0, 8) + (String(s.instance || '').length > 8 ? '\u2026' : '')))));

  const parts = [ok ? 'Healthy.' : `Health is ${s.health}.`];
  if (!total) parts.push('No appends acked since the server started.');
  else if (all.le === Infinity) parts.push(`${count(total, 'append')} acked since the server started; the slowest took over 1 s.`);
  else if (half.le === all.le) parts.push(`All ${count(total, 'append')} acked since the server started took under ${boundMs(all.le)} ms.`);
  else parts.push(`${count(total, 'append')} acked since the server started: half under ${boundMs(half.le)} ms, all under ${boundMs(all.le)} ms.`);
  if (sum) parts.push(`Sync takes ${shares[1].toFixed(1)}% of a writer group's time.`);
  say(finding, parts.join(' '));
}

// ---------- router ----------
const SCREENS = new Map([['', overview], ['apps', appsScreen], ['log', logScreen], ['sessions', sessionsScreen], ['session', sessionScreen], ['facts', factsScreen],
  ['fact', factScreen], ['tree', treeScreen], ['graph', graphScreen], ['search', searchScreen], ['chat-start', chatStartScreen], ['health', healthScreen]]);
const NAV = new Map([['', 'overview'], ['session', 'sessions'], ['fact', 'facts']]);
let renderId = 0;
function render(toTop = true) {
  const raw = location.hash.replace(/^#\/?/, '');
  const qi = raw.indexOf('?');
  const name = qi < 0 ? raw : raw.slice(0, qi);
  const known = SCREENS.has(name);
  const nav = known ? NAV.get(name) || name : 'overview';
  if (name !== 'graph') graphCache = null;
  for (const a of document.querySelectorAll('.nav-item')) {
    if (a.dataset.route === nav) a.setAttribute('aria-current', 'page'); else a.removeAttribute('aria-current');
  }
  setMenu(false);
  const id = ++renderId;
  const main = byId('main');
  put(main);
  if (toTop) scrollTo(0, 0);
  (known ? SCREENS.get(name) : overview)(main, new URLSearchParams(qi < 0 ? '' : raw.slice(qi + 1))).catch((err) => {
    console.error(err);
    // a screen the user has left fails into elements that are gone, not into the one on screen now
    if (id === renderId) main.append(h('div', { class: 'state error', role: 'alert' }, h('p', null, 'This screen failed to draw. Reload the page.')));
  });
}
// Focuses the screen's title, unless the screen put focus in its own content, as Search does with its box.
function focusTitle() {
  const main = byId('main');
  if (!main.contains(document.activeElement)) main.querySelector('h1')?.focus({ preventScroll: true });
}
// Draws the screen again in place. The button that asked is gone with the old screen, so the title takes focus.
function redraw() {
  graphCache = null;
  render(false);
  focusTitle();
}
addEventListener('hashchange', () => {
  takeSecret();
  render();
  focusTitle();
});
matchMedia('(max-width: 640px)').addEventListener('change', () => {
  if (byId('main').querySelector('.graph-svg')) render(false);
});
render();
