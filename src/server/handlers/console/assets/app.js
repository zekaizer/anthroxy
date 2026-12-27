"use strict";

// The anthroxy console. Every value from the router is inserted as text,
// never as markup.

const TOKEN_KEY = "anthroxy.token";
const SMOKE_MODEL_KEY = "anthroxy.smoke.model";
const VIEW_KEY = "anthroxy.view";
const TABS = [
  ["overview", "Overview"],
  ["requests", "Requests"],
  ["stats", "Statistics"],
  ["tools", "Tools"],
  ["recordings", "Recordings"],
  ["intercept", "Intercept"],
];

/// Rows a list draws at first, and adds per "Show more". Enough to see what
/// the router has been doing without a page nine screens long; the filter is
/// how a list of hundreds is searched, not the scrollbar.
const LIST_PAGE = 25;

/// What the tab showed before a reload; see [`keepView`].
const keptView = readKeptView();

const state = {
  token: null,
  status: null,
  tab: "overview",
  arg: null,
  timers: [],
  statsRange: "7d",
  /// Models the statistics draw against one another, in the order picked.
  statsCompared: [],
  envFormat: "sh",
  requestsFilter: keptView.requestsFilter || "",
  errorsOnly: Boolean(keptView.errorsOnly),
  /// The Requests list as the reader left it: how many rows it draws, the
  /// newest request it has seen, and the row at the top of the window with
  /// its place there, null for a list that was not scrolled.
  requestsList: { shown: LIST_PAGE, newest: null, place: null },
  recordingsFilter: keptView.recordingsFilter || "",
  /// The Recordings list as the reader left it: how many rows it draws, and
  /// `place` as above.
  recordingsList: { shown: keptView.recordingsShown || LIST_PAGE, place: null },
  recordingPart: "request",
  recordingView: "sections",
  requestSection: "prompt",
  requestFind: "",
  /// The message list is whole, with what `requestFind` finds only marked.
  requestWhole: false,
  /// Recording `requestFind` was typed in.
  inspected: null,
  lastProbe: null,
  lastSmoke: null,
  reloadNotice: null,
  /// Milliseconds the browser's clock runs ahead of the router's.
  skew: 0,
};

const root = document.getElementById("app");

class SignedOut extends Error {}

function readKeptView() {
  try {
    return JSON.parse(sessionStorage.getItem(VIEW_KEY)) || {};
  } catch {
    return {};
  }
}

/// Keeps the filters, how much of Recordings is drawn, and the number and hue
/// each session was given, for a reload of this tab: "s3" has to go on meaning
/// the same session.
function keepView() {
  try {
    sessionStorage.setItem(VIEW_KEY, JSON.stringify({
      requestsFilter: state.requestsFilter,
      errorsOnly: state.errorsOnly,
      recordingsFilter: state.recordingsFilter,
      recordingsShown: state.recordingsList.shown,
      sessionNumbers: [...sessionNumbers],
      sessionHues: [...sessionHues],
    }));
  } catch {
    // Storage can be off; a reload then starts afresh.
  }
}

window.addEventListener("pagehide", keepView);

// ---------------------------------------------------------------- DOM

function h(tag, props, ...children) {
  const el = document.createElement(tag);
  for (const [key, value] of Object.entries(props || {})) {
    if (value === undefined || value === null || value === false) continue;
    if (key === "class") el.className = value;
    else if (key.startsWith("on") && typeof value === "function") el.addEventListener(key.slice(2), value);
    else if (key === "value") el.value = value;
    else if (value === true) el.setAttribute(key, "");
    else el.setAttribute(key, String(value));
  }
  append(el, children);
  return el;
}

function append(el, children) {
  for (const child of children.flat(Infinity)) {
    if (child === undefined || child === null || child === false) continue;
    el.append(child instanceof Node ? child : String(child));
  }
}

function replace(el, ...children) {
  el.replaceChildren();
  append(el, children);
}

/// Replaces `el`'s content without moving or folding what the reader is
/// looking at: which `<details>` are open, which clipped texts are shown
/// whole, how far tables and code blocks are scrolled, where the focus is and
/// where on screen the row or message they were reading sits. Every redraw a
/// poll causes goes through here. Elements are matched by their panel and
/// their order within it, rows by their `data-key`.
function rerender(el, ...children) {
  const saved = new Map();
  walkViewState(el, (key, node, kind) => { saved.set(key, VIEW_STATE[kind].read(node)); });
  const focus = focusPlace(el);
  // What is not on the page yet moves nothing on it.
  if (el.isConnected) keepReading(el);
  // Measuring the new content lays it out, and a page shorter for a moment
  // would have its scroll cut to what is there: what a `<details>` or a chart
  // fills in follows only later.
  el.style.minHeight = `${el.offsetHeight}px`;
  replace(el, ...children);
  walkViewState(el, (key, node, kind, first) => {
    const known = saved.has(key) ? key : first;
    if (saved.has(known)) VIEW_STATE[kind].restore(node, saved.get(known));
  });
  if (focus) restoreFocus(el, focus);
  if (!el.isConnected) {
    el.style.minHeight = "";
    return;
  }
  holdPlace(reading.place);
  reading.y = window.scrollY;
}

/// The place held through this frame's redraws, what they redrew and where
/// they left the window; null between frames.
let reading = null;

/// Has `el`, about to be redrawn, let go of its held height at the next frame,
/// with every other one redrawn until then.
function keepReading(el) {
  if (!reading) {
    reading = { drawn: new Set() };
    requestAnimationFrame(() => {
      const { drawn, place, y } = reading;
      reading = null;
      // Read first: a page that gets shorter has its scroll cut.
      const scrolled = window.scrollY !== y;
      for (const el of drawn) el.style.minHeight = "";
      if (!scrolled) holdPlace(place);
    });
  }
  // The first redraw's place holds for the others, unless the reader scrolled.
  if (window.scrollY !== reading.y) reading.place = readingPlace();
  reading.drawn.add(el);
}

const FOCUSABLE = "a[href], button, input, select, textarea, summary, [tabindex]";

function keyed(el, key) {
  return el.querySelector(`[data-key="${CSS.escape(key)}"]`);
}

/// Where the focus is inside `el`: the keyed row around it, and its place
/// among that row's controls (-1 for the row itself). Focus outside a keyed
/// row is not kept: a place counted across all of `el` names another control
/// once rows are added above it.
function focusPlace(el) {
  const active = document.activeElement;
  const row = active && active.closest("[data-key]");
  if (!row || !el.contains(row)) return null;
  return {
    key: row.dataset.key,
    index: active === row ? -1 : [...row.querySelectorAll(FOCUSABLE)].indexOf(active),
  };
}

function restoreFocus(el, { key, index }) {
  const row = keyed(el, key);
  const node = row && (index < 0 ? row : row.querySelectorAll(FOCUSABLE)[index]);
  node?.focus({ preventScroll: true });
}

/// What a reader scrolled down the page is looking at: the rows and messages
/// on screen with where each sits, and the scroll position for when none of
/// them survives the redraw. Those nearest the line a reader's eyes rest on
/// come first. After all of those come one that holds others or heads them, as
/// a bar does, since rows added at its top move what it holds, and a request in
/// flight, which goes to the list once it ends. Null at the top of a page with nothing
/// open, where the reader sees new rows arrive instead. What a panel that
/// scrolls beside the page holds is measured from the panel, and only once the
/// reader has scrolled it.
function readingPlace() {
  if (window.scrollY === 0 && !state.arg) return null;
  const line = window.innerHeight / 3;
  const marks = [];
  const beside = document.querySelector("#view .detail");
  const panel = beside && getComputedStyle(beside).position === "sticky" ? beside : null;
  for (const node of document.querySelectorAll(PLACES)) {
    // A hidden row measures at the top of the viewport, wherever it sits.
    const { top, bottom, height } = node.getBoundingClientRect();
    if (!height || bottom <= 0 || top >= window.innerHeight) continue;
    const within = panel?.contains(node) ? panel : null;
    if (within && !within.scrollTop) continue;
    const find = placeSelector(node);
    // A name two of them share says nothing of where either went.
    if (document.querySelectorAll(find).length > 1) continue;
    marks.push({
      node, find, within,
      top: top - edge(within),
      outer: node.matches(".daybar, .turnbar, .strip tr") || node.querySelector(PLACES) !== null,
      away: Math.max(top - line, line - bottom, 0),
    });
  }
  // Reversed, for the innermost of those around the line.
  marks.reverse().sort((a, b) => a.outer - b.outer || a.away - b.away);
  return { marks, y: window.scrollY };
}

/// Notes in `list.place`, as the reader scrolls, which row of `box` is at the
/// top of the window and where: once they are on another tab, the list and its
/// place in the window are gone. A list that is hidden keeps the place it had.
function keepPlace(box, list) {
  const note = () => {
    if (!box.isConnected) {
      window.removeEventListener("scroll", note);
      return;
    }
    if (!box.offsetHeight) return;
    const top = (row) => row.getBoundingClientRect().top;
    const row = window.scrollY > 0 && [...box.querySelectorAll("[data-key]")].find((row) => top(row) >= 0);
    list.place = row ? { key: row.dataset.key, top: top(row) } : null;
  };
  window.addEventListener("scroll", note, { passive: true });
}

/// Puts the row a [`keepPlace`] note names back where it was in the window.
function resumePlace(box, place) {
  const row = place && keyed(box, place.key);
  if (row) window.scrollBy(0, row.getBoundingClientRect().top - place.top);
}

const PLACES = "#view [data-key], #view [data-message]";

function placeSelector(node) {
  const name = node.dataset.key === undefined ? "message" : "key";
  return `#view [data-${name}="${CSS.escape(node.dataset[name])}"]`;
}

/// What a mark's place is measured from: the panel it is in, or the window.
function edge(within) {
  return within ? within.getBoundingClientRect().top : 0;
}

function holdPlace(place) {
  if (!place) return;
  const held = new Set();
  for (const { node, top, find, within } of place.marks) {
    if (held.has(within)) continue;
    const now = node.isConnected ? node : document.querySelector(find);
    if (!now || !now.getBoundingClientRect().height) continue;
    (within || window).scrollBy(0, now.getBoundingClientRect().top - edge(within) - top);
    held.add(within);
  }
  if (!held.has(null)) window.scrollTo(0, place.y);
}

/// What `rerender` carries over, by kind: the elements it is read from, and
/// how it is read and put back.
const VIEW_STATE = {
  // Set open, a `<details>` built on demand has its content only once its
  // `toggle` listener has run, and what is inside is carried over next.
  open: {
    select: "details",
    read: (node) => node.open,
    restore: (node, open) => {
      if (node.open === open) return;
      node.open = open;
      node.dispatchEvent(new Event("toggle"));
    },
  },
  whole: {
    select: "[data-cap]",
    read: (node) => !node.querySelector("[data-expand]"),
    restore: (node, whole) => { if (whole) node.querySelector("[data-expand]")?.click(); },
  },
  scroll: {
    select: ".table-wrap, pre",
    read: (node) => [node.scrollLeft, node.scrollTop],
    restore: (node, [left, top]) => {
      if (left || top) [node.scrollLeft, node.scrollTop] = [left, top];
    },
  },
};

/// Calls `visit(key, node, kind, first)` for all of `el`'s view state. Boxes
/// are counted by panel and by tool call. `first` is the call's first box for a
/// clipped text: a call's input is one text while it streams and one for each
/// field once it is whole.
function walkViewState(el, visit) {
  for (const [kind, { select }] of Object.entries(VIEW_STATE)) {
    const counts = new Map();
    // One at a time, not a list read ahead: opening one can add more after it.
    for (let node = nextMatch(el, null, select); node; node = nextMatch(el, node, select)) {
      const within = (selector, name) => {
        const holder = node.closest(selector);
        return holder && el.contains(holder) ? holder.dataset[name] : "";
      };
      const call = within("[data-call]", "call");
      const prefix = `${within("section.panel", "key")}|${call}|${kind}`;
      const index = counts.get(prefix) || 0;
      counts.set(prefix, index + 1);
      visit(`${prefix}|${index}`, node, kind, call && kind === "whole" ? `${prefix}|0` : null);
    }
  }
}

/// The match for `select` after `node` in document order within `el`, but for
/// what a closed `<details>` holds: one that was open once keeps its content,
/// and the redrawn one has none to count the matches by.
function nextMatch(el, node, select) {
  const walker = document.createTreeWalker(el, NodeFilter.SHOW_ELEMENT);
  if (node) walker.currentNode = node;
  while (walker.nextNode()) {
    const found = walker.currentNode;
    if (!found.matches(select)) continue;
    const closed = found.parentElement.closest("details:not([open])");
    if (!closed || !el.contains(closed)) return found;
  }
  return null;
}

/// The router's clock, from the `now` its answers carry.
function serverNow() {
  return Date.now() - state.skew;
}

function noteServerTime(now) {
  if (now) state.skew = Date.now() - new Date(now).getTime();
}

/// "3m ago" that keeps counting between refreshes.
function rel(at) {
  return h("span", { class: "tick", "data-at": at }, fmt.relative(at));
}

/// Time since `at`, as an uptime ("2h 5m") or a duration ("1.2 s").
function since(at, format) {
  const el = h("span", { class: "tick", "data-since": at, "data-format": format });
  tickOne(el);
  return el;
}

function tickOne(el) {
  if (el.dataset.at) {
    el.textContent = fmt.relative(el.dataset.at);
    return;
  }
  const ms = Math.max(0, serverNow() - new Date(el.dataset.since).getTime());
  el.textContent = el.dataset.format === "uptime" ? fmt.seconds(Math.floor(ms / 1000)) : fmt.ms(ms);
}

function tick() {
  // An age tells of the last reading. While none is made, only the header's own
  // goes on.
  const held = holdForSelection();
  document.querySelectorAll(held ? ".top-meta .tick" : ".tick").forEach(tickOne);
}

function table(headers, rows, options = {}) {
  const head = h("tr", null, headers.map((header) => {
    const [label, cls] = Array.isArray(header) ? header : [header, null];
    return h("th", { class: cls }, label);
  }));
  const body = rows.length
    ? rows
    : [h("tr", null, h("td", { colspan: headers.length, class: "muted" }, options.empty || "Nothing here yet."))];
  return h("div", { class: "table-wrap" }, h("table", null, h("thead", null, head), h("tbody", null, body)));
}

/// A row that opens something: reachable and operable by keyboard, with the
/// buttons inside it keeping their own handling.
function openRow(props, open, ...cells) {
  const tr = h("tr", {
    ...props,
    tabindex: 0,
    onclick: open,
    onkeydown: (event) => {
      if (event.target !== tr || (event.key !== "Enter" && event.key !== " ")) return;
      event.preventDefault();
      open();
    },
  }, cells);
  return tr;
}

/// What something is doing or how it ended.
function badge(text, kind) {
  return h("span", { class: `badge state ${kind || ""}` }, text);
}

/// What kind of thing it is: a backend's dialect, a reload's trigger, where a
/// header came from. A classification carries no judgement, so no colour.
function kindBadge(text) {
  return h("span", { class: "badge kind" }, text);
}

/// An annotation on something a client sent, not on the router's own state.
/// A filter with the way to empty it. Clearing dispatches `input`, so what
/// the field already drives is what runs, and whether the button shows is
/// left to CSS, which sees a value the page set as well as one typed.
function clearable(input) {
  const clear = h("button", {
    type: "button",
    class: "quiet clear",
    title: "Clear the filter",
    "aria-label": "Clear the filter",
    onclick: () => {
      input.value = "";
      input.dispatchEvent(new Event("input", { bubbles: true }));
      input.focus();
    },
  }, "\u00d7");
  return h("span", { class: "field" }, input, clear);
}

function tag(text) {
  return h("span", { class: "badge tag" }, text);
}

/// Hues away from status (red ~6, amber ~39, green ~145, accent ~217) and
/// from each other. New sessions take the next slot; neighbours in this
/// list are opposite on the wheel so two fresh sessions do not look alike.
const SESSION_HUES = [252, 70, 288, 178, 324, 102];

const sessionHues = new Map(keptView.sessionHues);

function hueGap(a, b) {
  const d = Math.abs(a - b) % 360;
  return Math.min(d, 360 - d);
}

/// Next palette hue farthest from ones already handed out; wraps to the
/// least-used slot once every hue is in play.
function sessionHue(id) {
  const had = sessionHues.get(id);
  if (had !== undefined) return had;
  const used = [...sessionHues.values()];
  let best = SESSION_HUES[0];
  let bestScore = -Infinity;
  for (const hue of SESSION_HUES) {
    const taken = used.filter((h) => h === hue).length;
    const nearest = used.length ? Math.min(...used.map((h) => hueGap(hue, h))) : 180;
    const score = -taken * 1000 + nearest;
    if (score > bestScore) {
      bestScore = score;
      best = hue;
    }
  }
  sessionHues.set(id, best);
  return best;
}

const sessionNumbers = new Map(keptView.sessionNumbers);

/// Sessions counted in the order the console first draws one. A colour cannot
/// be said out loud and the palette wraps around; the number is what tells
/// two sessions apart once their hues are close or the same.
function sessionNumber(id) {
  const had = sessionNumbers.get(id);
  if (had !== undefined) return had;
  const next = sessionNumbers.size + 1;
  sessionNumbers.set(id, next);
  return next;
}

/// The first cell of a row carries the session as a coloured rail down its
/// left edge. `previous` is the session of the row above, so a run of rows in
/// one session draws as one unbroken bar, notched where the run starts. Hue is
/// a class, not an inline style: the page CSP forbids the latter. `also` is
/// what else the cell is.
function railCell(session, previous, also = "nowrap") {
  if (!session) return { class: `${also} rail` };
  const start = session === previous ? "" : " rail-start";
  return { class: `${also} rail hue-${sessionHue(session)}${start}`, "data-session": session };
}

/// Whether a list's filter lets a record through. `needle` is trimmed and in
/// lower case, and an empty one lets everything through. "s3" is the session
/// drawn as s3, and a bare three-digit number is the status and nothing else;
/// any other text is looked for in `fields`, the session's id and the status.
function matchesFilter(needle, { session, status }, fields) {
  if (!needle) return true;
  if (/^s\d+$/.test(needle)) return sessionNumbers.get(session) === Number(needle.slice(1));
  if (/^\d{3}$/.test(needle)) return String(status) === needle;
  return [...fields, session, status]
    .some((field) => field !== null && field !== undefined && String(field).toLowerCase().includes(needle));
}

/// The session's number, among the small print under the row's time. The rail
/// beside it is what the eye follows; this is what says which session it is
/// once two runs share a hue. Clicking narrows the list to that session.
function sessionMark(session, filterBy) {
  if (!session) return null;
  return h("button", {
    type: "button",
    class: "link session-mark",
    title: `Show only session ${session}`,
    "aria-label": `Show only session ${session}`,
    onclick: (event) => { event.stopPropagation(); filterBy(session); },
  }, `s${sessionNumber(session)}`);
}

/// Session id in full, for a detail panel: the one place it is spelled out,
/// carrying the colour and number the list showed so it reads as the same
/// session. `copy` is defined below and runs only on a click.
function sessionFact(id) {
  const button = h("button", { class: "small copy", type: "button" }, "Copy");
  button.addEventListener("click", () => copy(id, button));
  return h("div", { class: "session-fact" },
    h("span", { class: `badge session-chip hue-${sessionHue(id)}`, title: id },
      h("span", { class: "session-number" }, String(sessionNumber(id))), id),
    button);
}

let litSession = null;

/// Hovering any row of a session lifts that session's rail wherever it
/// appears, which is how two sessions the palette gave nearby hues stay
/// apart. One listener serves every table.
function lightSession(session) {
  // The lists redraw on a poll, which takes the class with the old rows while
  // the pointer has not moved, so the same session still has to be re-lit.
  if (session === litSession && (!session || document.querySelector("td.rail.lit"))) return;
  litSession = session;
  for (const cell of document.querySelectorAll("td.rail.lit")) cell.classList.remove("lit");
  if (!session) return;
  for (const cell of document.querySelectorAll(`td.rail[data-session="${CSS.escape(session)}"]`)) {
    cell.classList.add("lit");
  }
}

document.addEventListener("mouseover", (event) => {
  const target = event.target instanceof Element ? event.target : null;
  const row = target ? target.closest("tr") : null;
  const cell = row ? row.querySelector("td.rail[data-session]") : null;
  lightSession(cell ? cell.dataset.session : null);
});

const HEALTH_KIND = { ok: "ok", attention: "warn", trouble: "err" };

/// The header's standing answer to "is anything wrong", on every tab, and the
/// way to the account of it.
function healthPill(health) {
  if (!health) return null;
  const count = health.problems.length;
  return h("button", {
    type: "button",
    class: `badge state ${HEALTH_KIND[health.level] || ""}`,
    title: count ? health.problems.map((problem) => problem.summary).join("\n") : "Nothing to report",
    onclick: () => go("overview"),
  }, count ? `${fmt.int(count)} need${count === 1 ? "s" : ""} attention` : "All backends ready");
}

function panel(title, actions, ...content) {
  return h("section", { class: "panel", "data-key": String(title) },
    h("div", { class: "panel-head" },
      h("h2", null, title),
      actions ? h("div", { class: "actions" }, actions) : null),
    content);
}

function banner(message, kind) {
  return h("div", { class: `banner ${kind || ""}`, role: kind === "info" ? "status" : "alert" }, message);
}

function snippet(text) {
  const button = h("button", { class: "small copy", type: "button" }, "Copy");
  button.addEventListener("click", () => copy(text, button));
  return h("div", { class: "snippet" }, h("pre", null, text), button);
}

async function copy(text, button) {
  const label = button.textContent;
  try {
    if (navigator.clipboard && window.isSecureContext) {
      await navigator.clipboard.writeText(text);
    } else {
      const area = h("textarea", { class: "offscreen", readonly: true });
      area.value = text;
      document.body.append(area);
      area.select();
      const done = document.execCommand("copy");
      area.remove();
      if (!done) throw new Error("copy refused");
    }
    button.textContent = "Copied";
  } catch {
    button.textContent = "Select and copy";
  }
  setTimeout(() => { button.textContent = label; }, 1500);
}

// ---------------------------------------------------------------- formatting

const fmt = {
  int: (n) => (n === null || n === undefined ? "–" : Number(n).toLocaleString()),
  ms: (ms) => {
    if (ms === null || ms === undefined) return "–";
    if (ms < 1000) return `${ms} ms`;
    // A unit is chosen by the value as it prints, so rounding never shows "10.00 s" or "1024.0 KB".
    if (ms < 9995) return `${(ms / 1000).toFixed(2)} s`;
    if (ms < 59950) return `${(ms / 1000).toFixed(1)} s`;
    return fmt.seconds(Math.round(ms / 1000));
  },
  seconds: (s) => {
    if (s === null || s === undefined) return "–";
    const d = Math.floor(s / 86400), hr = Math.floor((s % 86400) / 3600), m = Math.floor((s % 3600) / 60);
    if (d) return `${d}d ${hr}h`;
    if (hr) return `${hr}h ${m}m`;
    if (m) return `${m}m ${s % 60}s`;
    return `${s}s`;
  },
  bytes: (b) => {
    if (b === null || b === undefined) return "–";
    if (b < 1024) return `${b} B`;
    if (b / 1024 < 1023.95) return `${(b / 1024).toFixed(1)} KB`;
    return `${(b / 1048576).toFixed(1)} MB`;
  },
  pct: (r) => (r === null || r === undefined ? "–" : `${(r * 100).toFixed(1)}%`),
  rate: (r) => (r === null || r === undefined ? "–" : `${r.toFixed(1)} tok/s`),
  time: (t) => (t ? new Date(t).toLocaleString() : "–"),
  clock: (t) => (t ? new Date(t).toLocaleTimeString() : "–"),
  relative: (t) => {
    if (!t) return "–";
    const diff = (new Date(t).getTime() - serverNow()) / 1000;
    const abs = Math.abs(diff);
    // Inside the clocks' own disagreement, so neither "0s ago" nor "in 0s".
    if (abs < 1.5) return "just now";
    const s = Math.round(abs), m = Math.round(abs / 60), hr = (abs / 3600).toFixed(1);
    const text = s < 60 ? `${s}s`
      : m < 60 ? `${m}m`
      : hr < 24 ? `${hr}h`
      : `${(abs / 86400).toFixed(1)}d`;
    return diff >= 0 ? `in ${text}` : `${text} ago`;
  },
};

/// The word the outcome badge shows, which the filter matches as well.
function outcomeLabel(view) {
  if (!view.outcome) return "in flight";
  if (view.outcome === "complete") return "complete";
  if (view.outcome === "client_disconnected") return "client left";
  if (view.outcome === "asked_to_resend") return "asked to resend";
  return "error";
}

function outcomeBadge(view) {
  const label = outcomeLabel(view);
  return badge(label, { "in flight": "info", complete: "ok", "client left": "warn", "asked to resend": "" }[label] ?? "err");
}

/// An error as a list shows it, without the type the badge beside it stands
/// for.
function briefError(error) {
  return error.replace(/^\w+_error: /, "");
}

/// The status of an exchange, coloured unless the router asked the client to
/// resend: that 400 is a step of a turn that goes on.
function exchangeStatus(view) {
  return view.outcome === "asked_to_resend"
    ? h("span", { class: "badge http" }, String(view.status))
    : statusBadge(view.status);
}

/// An attempt count is a number, not a state. Only an abnormal one is marked.
function attemptsCell(attempts) {
  if (!attempts || attempts <= 1) return fmt.int(attempts);
  return h("strong", { class: "warn-text" }, `×${fmt.int(attempts)}`);
}

function statusBadge(status) {
  if (status === null || status === undefined) return h("span", { class: "muted" }, "–");
  const kind = status >= 400 ? "err" : status >= 300 ? "warn" : "ok";
  return h("span", { class: `badge http ${kind}` }, String(status));
}

// ---------------------------------------------------------------- API

function loadToken() {
  try {
    return sessionStorage.getItem(TOKEN_KEY) || localStorage.getItem(TOKEN_KEY);
  } catch {
    return null;
  }
}

function saveToken(token, remember) {
  try {
    sessionStorage.setItem(TOKEN_KEY, token);
    if (remember) localStorage.setItem(TOKEN_KEY, token);
    else localStorage.removeItem(TOKEN_KEY);
  } catch {
    // Storage can be off; the token then lasts for this page only.
  }
}

/// What a form field keeps between visits. Storage can be off, and a choice
/// that does not survive is only an inconvenience.
const remembers = {
  get(key) {
    try {
      return localStorage.getItem(key);
    } catch {
      return null;
    }
  },
  set(key, value) {
    try {
      localStorage.setItem(key, value);
    } catch {
      // Nothing to remember by.
    }
  },
};

function clearToken() {
  try {
    sessionStorage.removeItem(TOKEN_KEY);
    localStorage.removeItem(TOKEN_KEY);
  } catch {
    // Nothing stored.
  }
}

async function api(path, { method = "GET", body, raw = false } = {}) {
  const headers = { authorization: `Bearer ${state.token}` };
  if (body !== undefined) headers["content-type"] = "application/json";
  let res;
  try {
    res = await fetch(path, {
      method,
      headers,
      body: body === undefined ? undefined : JSON.stringify(body),
      cache: "no-store",
    });
  } catch {
    // fetch rejects with the browser's own words, "Failed to fetch" in one
    // and "NetworkError…" in another, only when nothing answered at all.
    throw new Error("the router did not answer");
  }
  if (res.status === 401) {
    signOut("The router did not accept the token.");
    throw new SignedOut();
  }
  if (raw) {
    if (!res.ok) {
      const error = new Error(`HTTP ${res.status}`);
      error.status = res.status;
      throw error;
    }
    return res;
  }
  if (res.status === 204) return null;
  const text = await res.text();
  let data = null;
  try {
    data = text ? JSON.parse(text) : null;
  } catch {
    data = null;
  }
  if (!res.ok) {
    const error = new Error((data && data.error && data.error.message) || `HTTP ${res.status}`);
    error.status = res.status;
    throw error;
  }
  return data;
}

/// Runs `load`, showing its failure in `target` instead of throwing, and
/// returns that failure, or null when it loaded.
async function guarded(target, load) {
  try {
    await load();
    return null;
  } catch (error) {
    if (!(error instanceof SignedOut)) replace(target, banner(`Could not load: ${error.message}`));
    return error;
  }
}

/// `load` as a poll: once something has been read, a later failure says above
/// it how old the reading is instead of taking it away. A refresh that missed
/// is not a reason to empty the page a reader is looking at. Until the first
/// answer an empty `target` says it is reading, which an empty router is not.
///
/// A call while a load is still waiting runs once more after it instead of
/// beside it, so a slow router is never sent a second poll and answers cannot
/// arrive out of order.
///
/// `reset()` forgets the last reading, for a change that makes the next load
/// answer a different question: what was read before is no longer something
/// to fall back on, and a read still waiting is not waited for.
///
/// The notice goes above `before`, which is `target` unless more of the page
/// than `target` shows the same reading.
function polled(target, load, before = target) {
  let fresh = null;
  let notice = null;
  let running = null;
  let again = false;
  let generation = 0;
  const once = async () => {
    const at = generation;
    if (fresh === null) {
      target.setAttribute("aria-busy", "true");
      if (!target.hasChildNodes()) replace(target, h("p", { class: "muted" }, "Reading from the router…"));
    }
    try {
      await load();
      if (at !== generation) return;
      fresh = serverNow();
      if (notice) {
        const place = readingPlace();
        notice.remove();
        notice = null;
        holdPlace(place);
      }
    } catch (error) {
      if (error instanceof SignedOut || at !== generation) return;
      if (fresh === null) {
        replace(target, banner(`Could not load: ${error.message}`));
        return;
      }
      const place = readingPlace();
      if (!notice) {
        notice = h("div", { class: "banner warn", role: "status" });
        before.parentNode.insertBefore(notice, before);
      }
      replace(notice, "Showing the last reading from ", rel(new Date(fresh).toISOString()),
        `. The refresh failed: ${error.message}`);
      holdPlace(place);
    } finally {
      if (at === generation) target.removeAttribute("aria-busy");
    }
  };
  const refresh = () => {
    if (running) {
      again = true;
      return running;
    }
    const at = generation;
    const chain = (async () => {
      do {
        again = false;
        await once();
      } while (again && at === generation);
      if (running === chain) running = null;
    })();
    running = chain;
    return chain;
  };
  refresh.reset = () => {
    generation++;
    fresh = null;
    notice?.remove();
    notice = null;
    // The read still out is dropped when it lands; the new question is asked now.
    running = null;
    return refresh();
  };
  return refresh;
}

/// Runs `task` every `ms` while the page is shown. A tick waits while the
/// reader has text selected in the view: a redraw would take the selection
/// away, and the first tick after it is released catches up. `hold: false`
/// is for the header and for the ages, which hold by themselves.
function every(ms, task, { hold = true } = {}) {
  const id = setInterval(() => {
    if (!document.hidden && !(hold && selecting())) task();
  }, ms);
  state.timers.push(id);
}

function selecting() {
  const selection = document.getSelection();
  const view = document.getElementById("view");
  // A double click beside a text selects a line break alone, which shows
  // nowhere. A selection in a text field is collapsed here and survives a
  // redraw.
  return Boolean(view && selection && !selection.isCollapsed && selection.toString().trim()
    && view.contains(selection.getRangeAt(0).commonAncestorContainer));
}

/// Whether a selection holds the refreshes, said where the reading's age stands.
/// Also asked every second: a selection its redraw took away fires no event.
function holdForSelection() {
  const held = selecting();
  header.meta?.classList.toggle("holding", held);
  return held;
}
document.addEventListener("selectionchange", holdForSelection);

function clearTimers() {
  state.timers.forEach(clearInterval);
  state.timers = [];
}

// ---------------------------------------------------------------- shell

function signOut(message) {
  clearTimers();
  clearToken();
  state.token = null;
  renderSignIn(message);
}

function renderSignIn(message) {
  const input = h("input", {
    type: "password",
    autocomplete: "current-password",
    placeholder: "server.token",
    "aria-label": "Router token",
    required: true,
  });
  const remember = h("input", { type: "checkbox" });
  const status = h("p", { class: "error-text", role: "alert" }, message || "");
  const submit = h("button", { class: "primary", type: "submit" }, "Open console");
  const form = h("form", null,
    h("h1", null, "anthroxy"),
    h("p", { class: "muted" },
      "Enter the router token: ", h("code", null, "server.token"), " in the configuration, the same value as ",
      h("code", null, "ANTHROPIC_AUTH_TOKEN"), "."),
    input,
    h("div", { class: "form-row" },
      h("label", null, remember, " Remember on this browser"),
      submit),
    status);
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    submit.disabled = true;
    status.textContent = "";
    const token = input.value.trim();
    try {
      const res = await fetch("/api/status", { headers: { authorization: `Bearer ${token}` }, cache: "no-store" });
      if (res.status === 401) {
        status.textContent = "That is not this router's token.";
        return;
      }
      if (!res.ok) {
        status.textContent = `The router answered HTTP ${res.status}.`;
        return;
      }
      saveToken(token, remember.checked);
      state.token = token;
      renderShell();
    } catch {
      status.textContent = "The router did not answer.";
    } finally {
      submit.disabled = false;
    }
  });
  root.replaceChildren(h("div", { class: "signin" }, form));
  input.focus();
}

const header = {
  meta: null,
  pill: null,
  nav: null,
};

async function renderShell() {
  header.meta = h("div", { class: "top-meta" });
  header.nav = h("nav", { class: "tabs", role: "tablist", "aria-label": "Console sections" });
  const signOutButton = h("button", { class: "small", type: "button", onclick: () => signOut("Signed out.") }, "Sign out");
  const top = h("header", { class: "top" },
    h("div", { class: "top-row" },
      h("span", { class: "brand" }, "anthroxy"),
      header.meta,
      h("span", { class: "spacer" }),
      signOutButton),
    header.nav);
  // The roles above promise the tab pattern; these keys are the rest of it.
  // One tab is in the tab order and the arrows move between them, as a screen
  // reader announcing a tablist tells its user they will.
  header.nav.addEventListener("keydown", (event) => {
    const moves = { ArrowLeft: -1, ArrowRight: 1, Home: -TABS.length, End: TABS.length };
    if (!(event.key in moves)) return;
    event.preventDefault();
    const at = TABS.findIndex(([id]) => id === state.tab);
    const next = Math.min(TABS.length - 1, Math.max(0, at + moves[event.key]));
    // The hash change rebuilds the tabs, so the focus has to wait for it or it
    // lands on a button that is about to be replaced.
    focusTabAfterRoute = true;
    go(TABS[next][0]);
  });
  // What the page scrolls to must land below the header, which wraps into
  // more lines as the window narrows.
  new ResizeObserver(() => document.documentElement.style.setProperty("--header-h", `${top.offsetHeight}px`)).observe(top);
  const main = h("main", { id: "view", role: "tabpanel" });
  root.replaceChildren(top, main);
  // Tabs read the model list from the first status, so it comes first.
  await refreshHeader();
  route();
}

async function refreshHeader() {
  try {
    const status = await api("/api/status");
    state.status = status;
    noteServerTime(status.now);
    header.pill = healthPill(status.health);
    replace(header.meta,
      header.pill,
      h("span", null, status.version),
      h("span", null, "up ", since(status.started_at, "uptime")),
      h("span", null, status.listen),
      // Every tab refreshes itself; this says whether what is on screen is
      // still being fed, which nothing did. Last, since the shorter of the two
      // leaves the longer one's room free.
      h("span", { class: "reading" },
        h("span", { class: "read" }, "read ", rel(new Date(serverNow()).toISOString())),
        h("span", { class: "paused" }, "paused: text selected")));
  } catch (error) {
    if (error instanceof SignedOut) return;
    // What was read last stays, its age still counting; only the pill says
    // the router stopped answering.
    const pill = badge("unreachable", "err");
    if (header.pill && header.meta.contains(header.pill)) header.pill.replaceWith(pill);
    else header.meta.prepend(pill);
    header.pill = pill;
  }
}

function go(tab, arg) {
  const hash = arg ? `#${tab}/${encodeURIComponent(arg)}` : `#${tab}`;
  if (location.hash === hash) route();
  else location.hash = hash;
}

/// Functions taking a new argument for the tab drawn in a view element, for
/// tabs that return one.
const retargets = new WeakMap();

/// Set when the arrow keys chose the tab, so the new one takes the focus.
let focusTabAfterRoute = false;

function route() {
  if (!state.token) return;
  const [hashTab, hashArg] = location.hash.slice(1).split("/");
  const tab = TABS.some(([id]) => id === hashTab) ? hashTab : "overview";
  let arg = null;
  if (hashArg) {
    try {
      arg = decodeURIComponent(hashArg);
    } catch {
      arg = null;
    }
  }
  const view = document.getElementById("view");
  // The same hash again rebuilds the tab, which is how a tab is reloaded.
  if (tab === state.tab && arg !== state.arg && retargets.has(view)) {
    state.arg = arg;
    retargets.get(view)(arg);
    return;
  }
  state.tab = tab;
  state.arg = arg;
  replace(header.nav, TABS.map(([id, label]) =>
    h("button", {
      type: "button",
      role: "tab",
      id: `tab-${id}`,
      "aria-controls": "view",
      "aria-selected": id === state.tab ? "true" : "false",
      // Roving: the tablist holds one tab stop, and the arrows move within it.
      tabindex: id === state.tab ? 0 : -1,
      onclick: () => go(id),
    }, label)));
  view.setAttribute("aria-labelledby", `tab-${state.tab}`);
  if (focusTabAfterRoute) {
    focusTabAfterRoute = false;
    header.nav.children[TABS.findIndex(([id]) => id === state.tab)].focus();
  }
  clearTimers();
  document.querySelectorAll(".chart .plot").forEach((plot) => chartObserver.unobserve(plot));
  state.reloadNotice = null;
  every(10000, refreshHeader, { hold: false });
  every(1000, tick, { hold: false });
  view.replaceChildren();
  const views = { overview, requests, stats, tools, recordings, intercept };
  const retarget = views[state.tab](view, state.arg);
  if (retarget) retargets.set(view, retarget);
  else retargets.delete(view);
}

window.addEventListener("hashchange", route);

// ---------------------------------------------------------------- overview

function overview(view) {
  const body = h("div");
  view.append(body);
  // Redrawn only when something changed, so what the reader unfolded or
  // scrolled stays put; ages tick on their own.
  let drawn = null;
  const load = async () => {
    let status;
    try {
      status = await api("/api/status");
    } catch (error) {
      drawn = null;
      throw error;
    }
    state.status = status;
    noteServerTime(status.now);
    const signature = JSON.stringify({ ...status, now: null, uptime_s: null });
    if (signature === drawn) return;
    drawn = signature;
    rerender(body, overviewContent(status, () => {
      drawn = null;
      return refresh();
    }));
  };
  const refresh = polled(body, load);
  refresh();
  every(5000, refresh);
}

function overviewContent(status, reload) {
  const lastReload = status.reloads[status.reloads.length - 1];
  const cards = h("div", { class: "cards" },
    card("Version", status.version, { small: true }),
    card("Uptime", since(status.started_at, "uptime")),
    card("Listening on", status.listen, { small: true }),
    card("Configuration", status.config_path || "built in memory", { small: true }),
    card("Statistics", status.stats ? `${status.stats.dir} (${kept(status.stats.retention)})` : "off", { small: true }),
    card("Body recording", status.body_log ? `${status.body_log.dir} (${kept(status.body_log.retention)})` : "off", { small: true }));

  const reloadButton = h("button", { type: "button" }, "Reload configuration");
  reloadButton.addEventListener("click", async () => {
    reloadButton.disabled = true;
    try {
      state.reloadNotice = await api("/api/reload", { method: "POST" });
    } catch (error) {
      if (error instanceof SignedOut) return;
      state.reloadNotice = { result: "failed", error: error.message };
    }
    await reload();
  });
  // The restart reloads the file first, as its gate: a file that does not
  // load leaves this router running and says why.
  const pending = lastReload.result === "applied" && lastReload.restart_needed.length;
  const restartButton = h("button", { type: "button", class: pending ? "primary" : null }, "Restart");
  const reloadResult = h("div", null, reloadBanner(state.reloadNotice));
  const say = (notice) => {
    state.reloadNotice = notice;
    replace(reloadResult, reloadBanner(notice));
  };
  restartButton.addEventListener("click", async () => {
    if (!confirm("Restart the router? The configuration file is reloaded first, and a file that does not load stops nothing. Requests in flight get up to 10 seconds to finish; Claude Code retries one that is cut.")) return;
    reloadButton.disabled = restartButton.disabled = true;
    let answer;
    try {
      answer = await api("/api/restart", { method: "POST" });
    } catch (error) {
      if (error instanceof SignedOut) return;
      state.reloadNotice = { result: "refused", error: error.message };
      await reload();
      return;
    }
    if (answer.listen !== status.listen) {
      say({ result: "moved", listen: answer.listen });
      return;
    }
    say({ result: "restarting" });
    say({ result: await restarted(status.started_at) ? "restarted" : "gone" });
    await reload();
  });

  const reloads = [...status.reloads].reverse().map((event) =>
    h("tr", null,
      h("td", { class: "nowrap" }, fmt.time(event.at), h("div", { class: "sub" }, rel(event.at))),
      h("td", null, kindBadge(event.trigger)),
      h("td", null, event.result === "applied" ? badge("applied", "ok") : badge("rejected", "err")),
      h("td", { class: "wrap-anywhere" },
        event.result === "applied"
          ? [`${event.backends} backend(s), ${event.models} model(s)`,
            event.restart_needed.length
              ? h("div", { class: "sub" }, `restart needed for: ${event.restart_needed.join(", ")}`)
              : null]
          : h("span", { class: "error-text" }, event.error))));

  const runChip = (run, detail) =>
    h("span", {
      class: `run ${run.error ? "failed" : ""}`,
      title: `${fmt.time(run.at)} · ${run.duration_ms} ms${run.error ? ` · ${run.error}` : detail ? ` · ${detail}` : ""}`,
    }, run.error ? `✗ ${run.duration_ms}ms` : `✓ ${run.duration_ms}ms`);

  // The headers a backend's command set on recent attempts: names only.
  const headerCommand = (command) => {
    if (!command) return null;
    const runs = command.runs.slice(-8).map((run) => runChip(run, run.headers.join(", ")));
    const last = command.runs[command.runs.length - 1];
    return h("div", { class: "sub" }, `header_command: ${command.source}`,
      runs.length ? h("div", { class: "runs" }, runs) : null,
      last && last.error ? h("div", { class: "error-text" }, last.error) : null);
  };

  const backends = status.backends.map((backend) => {
    const credential = backend.credential;
    const runs = credential.refreshes.slice(-8).map((run) => runChip(run));
    const lastRun = credential.refreshes[credential.refreshes.length - 1];
    return h("tr", null,
      h("td", null, h("strong", null, backend.name), h("div", { class: "sub" }, backend.kind)),
      h("td", { class: "wrap-anywhere" }, backend.url,
        backend.drop_fields.length ? h("div", { class: "sub" }, `drop_fields: ${backend.drop_fields.join(", ")}`) : null,
        backend.set_fields.length ? h("div", { class: "sub" }, `set_fields: ${backend.set_fields.join(", ")}`) : null,
        backend.drop_headers.length ? h("div", { class: "sub" }, `drop_headers: ${backend.drop_headers.join(", ")}`) : null,
        backend.anthropic_beta.length ? h("div", { class: "sub" }, `anthropic_beta: ${backend.anthropic_beta.join(", ")}`) : null,
        headerCommand(backend.header_command)),
      h("td", { class: "wrap-anywhere" }, credential.source),
      h("td", null, credential.masked ? h("code", null, credential.masked) : h("span", { class: "muted" }, credential.source === "none" ? "none" : "not cached")),
      h("td", { class: "nowrap" },
        credential.fetched_at ? h("div", null, "fetched ", rel(credential.fetched_at)) : null,
        credential.expires_at ? h("div", null, "expires ", rel(credential.expires_at)) : null,
        credential.refresh_at ? h("div", { class: "sub" }, "re-run ", rel(credential.refresh_at)) : null),
      h("td", null,
        runs.length ? h("div", { class: "runs" }, runs) : h("span", { class: "muted" }, "–"),
        lastRun && lastRun.error ? h("div", { class: "sub error-text" }, lastRun.error) : null));
  });

  const models = status.models.map((model) =>
    h("tr", null,
      h("td", null, h("strong", { class: "mono" }, model.id),
        model.id === status.default_model ? h("div", null, badge("default", "info")) : null),
      h("td", null, model.display_name),
      h("td", null, model.backend),
      h("td", { class: "mono wrap-anywhere" }, model.upstream_model),
      h("td", { class: "mono wrap-anywhere" }, model.aliases.length ? model.aliases.join(", ") : "–")));

  const names = status.names.map((name) =>
    h("tr", null,
      h("td", { class: "mono wrap-anywhere" }, name.name),
      h("td", { class: "num" }, fmt.int(name.unknown)),
      h("td", { class: "num" }, fmt.int(name.defaulted)),
      h("td", { class: "nowrap" }, rel(name.last_seen))));

  return [
    attentionPanel(status.health),
    panel("Router", null, cards),
    panel("Reloads", [reloadButton, restartButton], reloadResult,
      table(["When", "Trigger", "Result", "Detail"], reloads)),
    panel("Backends", null,
      table(["Backend", "URL", "Credential source", "Value", "Freshness", "Recent runs"], backends)),
    panel("Models", null,
      table(["Id", "Picker label", "Backend", "Upstream model", "Aliases"], models)),
    status.names.length ? panel("Model names nothing serves", null,
      h("p", { class: "note" },
        "Claude Code asked for these names. A 404 failed the request; a default sent it to ",
        h("code", null, status.default_model || "routing.default_model"),
        ". Add the names as aliases of a model to serve them on purpose."),
      table(["Name", ["404", "num"], ["Defaulted", "num"], "Last seen"], names),
      aliasesSnippet(status)) : null,
    panel("Configuration in force", null,
      h("p", { class: "note" }, "Secrets are redacted. ", h("code", null, "${ENV}"), " references are shown expanded."),
      h("details", null, h("summary", null, "Show"), h("pre", null, JSON.stringify(status.config, null, 2)))),
  ];
}

/// The account behind the header's pill. Absent when there is nothing to
/// say, so its presence is the news.
function attentionPanel(health) {
  if (!health || !health.problems.length) return null;
  return panel("Needs attention", null,
    health.problems.map((problem) =>
      h("div", { class: "problem" },
        badge(problem.backend || problem.kind, HEALTH_KIND[problem.level] || ""),
        h("div", null,
          problem.summary,
          problem.detail ? h("div", { class: "sub mono wrap-anywhere" }, problem.detail) : null),
        problem.kind === "errors"
          ? h("button", { type: "button", class: "small", onclick: () => { state.errorsOnly = true; go("requests"); } }, "Show the requests")
          : null)));
}

/// What the last reload or restart the console asked for came to.
function reloadBanner(notice) {
  if (!notice) return null;
  switch (notice.result) {
    case "applied":
      return banner(`Reloaded: ${notice.backends} backend(s), ${notice.models} model(s).${notice.restart_needed.length ? ` Restart to apply: ${notice.restart_needed.join(", ")}.` : ""}`, "info");
    case "refused":
      return banner(`Not restarted, the router runs on as it was: ${notice.error}`);
    case "restarting":
      return banner("Restarting…", "info");
    case "restarted":
      return banner("Restarted with the configuration file as it is now.", "info");
    case "gone":
      return banner(`The router did not answer within ${RESTART_WAIT_MS / 1000} seconds of the restart. Its log says why: journalctl --user -u anthroxy, or the terminal it runs in.`);
    case "moved":
      return banner(["Restarting on ", h("a", { href: movedTo(notice.listen) }, notice.listen), "; this page cannot follow it there."], "info");
    default:
      return banner(`Not reloaded, the running configuration stays: ${notice.error}`);
  }
}

/// How long the page waits for a restarted router to answer.
const RESTART_WAIT_MS = 30000;

/// Whether the router answered as a new process, started after `before`,
/// within [`RESTART_WAIT_MS`]. It answers nothing while it is down.
async function restarted(before) {
  const until = Date.now() + RESTART_WAIT_MS;
  while (Date.now() < until) {
    await new Promise((resolve) => setTimeout(resolve, 500));
    try {
      const status = await api("/api/status");
      if (status.started_at !== before) return true;
    } catch (error) {
      if (error instanceof SignedOut) throw error;
    }
  }
  return false;
}

/// The console at `listen`, reached by the host this page was opened on
/// when the router listens on every interface.
function movedTo(listen) {
  const at = listen.lastIndexOf(":");
  const host = listen.slice(0, at);
  const any = host === "0.0.0.0" || host === "[::]";
  return `${location.protocol}//${any ? location.hostname : host}:${listen.slice(at + 1)}/ui/`;
}

/// A retention as the configuration spells it; "0s" turns pruning off.
function kept(retention) {
  return retention === "0s" ? "kept indefinitely" : `kept for ${retention}`;
}

/// A stat tile: one label, one value, and a sub-line when the number needs
/// its denominator or a caveat. `small` is for a value that is a path or a
/// sentence rather than a number.
function card(label, value, { small, sub } = {}) {
  return h("div", { class: "card" },
    h("div", { class: "label" }, label),
    h("div", { class: `value ${small ? "small" : ""}` }, value),
    sub ? h("div", { class: "sub" }, sub) : null);
}

function aliasesSnippet(status) {
  const target = status.models.find((m) => m.id === status.default_model) || status.models[0];
  if (!target) return null;
  const aliases = [...new Set([...target.aliases, ...status.names.map((n) => n.name)])];
  const text = `# in the [[models]] entry with id = ${JSON.stringify(target.id)}\naliases = [${aliases.map((a) => JSON.stringify(a)).join(", ")}]`;
  return snippet(text);
}

// ---------------------------------------------------------------- requests

function requests(view, selected) {
  const filter = h("input", { type: "text", placeholder: "Filter by session (s3), status (503), prompt, tool, error, model, backend, effort or id", value: state.requestsFilter });
  const narrowTo = (session) => {
    filter.value = session;
    state.requestsFilter = session;
    draw();
  };
  const errorsOnly = h("input", { type: "checkbox" });
  errorsOnly.checked = state.errorsOnly;
  const inFlight = h("div", { class: "strip" });
  const recent = h("div");
  const detail = h("aside", { class: "detail" });
  const master = h("div", { class: "master" });
  let data = null;
  /// Outlives this view, so that coming back to the tab finds what was shown.
  const list = state.requestsList;
  /// Where the reader left the list, until the first reading is drawn.
  let resume = list.place;
  /// What Newer and Older lead to, and the buttons of the panel last drawn.
  let neighbours = { through: "" };
  let steps = [];

  /// What the filter and "Errors only" let through.
  const matcher = () => {
    const needle = filter.value.trim().toLowerCase();
    return (v) => {
      if (errorsOnly.checked && v.outcome !== "error") return false;
      return matchesFilter(needle, v, [v.id, v.requested_model, v.model, v.backend, v.upstream_model, v.peer, v.effort, v.prompt, v.step,
        v.source, outcomeLabel(v), v.error]);
    };
  };

  const rowProps = (v) => ({
    class: `clickable ${v.id === selected ? "selected" : ""}`,
    "data-key": v.id,
    "aria-label": rowLabel(v),
    "aria-current": v.id === selected ? "true" : null,
  });

  const drawFlight = () => {
    if (!data) return;
    const running = data.in_flight.filter(matcher());
    // Nothing in flight is the usual state, and a table header over an empty
    // row is a third of the first screen spent saying so.
    rerender(inFlight, running.length
      ? table(
        ["Started", ["Elapsed", "num"], ["Last byte", "num"], "Status", "Model", ["First token", "num"], ["Bytes", "num"]],
        running.map((v, i) =>
          openRow(rowProps(v), () => go("requests", v.id),
            h("td", railCell(v.session, running[i - 1] && running[i - 1].session, "flex"),
              fmt.clock(v.received_at),
              v.session ? h("span", { class: "sub" }, " · ", sessionMark(v.session, narrowTo)) : null,
              h("div", { class: "sub clamp", title: sends(v) }, sends(v))),
            h("td", { class: "num" }, since(v.received_at, "ms")),
            // An age that keeps growing is what a stalled stream looks like.
            h("td", { class: "num" }, v.last_byte_at ? rel(v.last_byte_at) : h("span", { class: "muted" }, "waiting")),
            h("td", null, statusBadge(v.status)),
            h("td", { class: "mono model flex" }, modelCell(v), backendLine(v), pathNote(v)),
            h("td", { class: "num" }, fmt.ms(v.ttfb_ms)),
            h("td", { class: "num" }, fmt.bytes(v.bytes)))))
      : data.in_flight.length
        ? h("p", { class: "idle" }, badge("in flight", "info"), ` ${fmt.int(data.in_flight.length)} in flight, hidden by the filter.`)
        : h("p", { class: "idle" }, badge("idle", "ok"),
          // One flex item, or the gap splits the sentence around its age.
          h("span", null, "Nothing in flight.",
            data.recent.length ? [" The last request finished ", rel(endOf(data.recent[0])), "."] : null)));
  };

  const drawList = () => {
    if (!data) return;
    const matches = matcher();
    const filtered = Boolean(filter.value.trim()) || errorsOnly.checked;
    const rows = [];
    // Beside an open detail the list has two thirds of the width, and the
    // detail has both numbers.
    const wide = !selected;
    const columns = ["Ended", "Result", "Model", wide && ["First token", "num"], ["Duration", "num"], ["Prompt / output", "num"], wide && ["Cache read", "num"]].filter(Boolean);
    let day = null;
    const matching = data.recent.filter(matches);
    const at = matching.findIndex((v) => v.id === selected);
    list.shown = Math.max(list.shown, at + 1);
    // Through the list as filtered, or the whole one when the filter hides
    // the open request.
    const whole = at < 0 ? data.recent.findIndex((v) => v.id === selected) : -1;
    neighbours = whole < 0
      ? { newer: matching[at - 1], older: matching[at + 1], through: filtered ? " (filtered)" : "" }
      : { newer: data.recent[whole - 1], older: data.recent[whole + 1], through: "" };
    aimSteps();
    let above = null;
    let room = list.shown;
    // Cut into turns before it is cut to length, so that a turn the end of
    // the list runs through still counts all its requests.
    for (const run of turnRuns(matching)) {
      if (room <= 0) break;
      const head = run[0];
      // A clock alone is ambiguous once the router has run past midnight, and
      // a date on every row is the same date seventeen times.
      const date = new Date(endOf(head)).toDateString();
      if (date !== day) {
        day = date;
        // `above` is left alone: a day bar between two rows of one session is
        // not a break in the session.
        rows.push(h("tr", { class: "daybar", "data-key": `day:${date}` }, h("td", { colspan: columns.length }, dayLabel(endOf(head)))));
      }
      const barred = hasTurn(head);
      if (barred) {
        rows.push(turnBar(run, above && above.session, columns.length, narrowTo));
        above = head;
      }
      for (const v of run.slice(0, room)) {
        const effort = v.effort && (!barred || v.effort !== head.effort) ? h("span", { class: "muted" }, ` · ${v.effort}`) : null;
        rows.push(openRow(rowProps(v), () => go("requests", v.id),
          h("td", railCell(v.session, above && above.session, "flex"),
            fmt.clock(endOf(v)),
            barred
              ? turnStep(v)
              : h("div", { class: "sub" }, rel(endOf(v)), v.session ? [" · ", sessionMark(v.session, narrowTo)] : null)),
          h("td", { class: "flex result" }, exchangeStatus(v), v.attempts > 1 ? [" ", attemptsCell(v.attempts)] : null, " ", outcomeBadge(v),
            v.hint_count ? [" ", badge(`${v.hint_count} hint`, "warn")] : null,
            // The detail has the error with its type.
            v.error ? h("div", { class: "sub clamp", title: v.error }, briefError(v.error)) : null),
          h("td", { class: "mono model flex" }, modelCell(v, effort), backendLine(v), pathNote(v),
            v.source === "console" ? h("div", null, kindBadge("console")) : null),
          wide ? h("td", { class: "num" }, fmt.ms(v.ttfb_ms)) : null,
          h("td", { class: "num" }, fmt.ms(v.duration_ms)),
          h("td", { class: "num" }, v.usage ? `${fmt.int(promptTokens(v.usage))} / ${fmt.int(v.usage.output)}` : "–",
            v.output_tokens_per_second ? h("div", { class: "sub" }, fmt.rate(v.output_tokens_per_second)) : null),
          wide ? h("td", { class: "num" }, v.usage && cacheKnown(v.usage) ? fmt.int(v.usage.cache_read) : "–",
            cacheShare(v.usage) ? h("div", { class: "sub" }, cacheShare(v.usage)) : null) : null));
        above = v;
      }
      room -= run.length;
    }
    const hidden = matching.length - Math.min(list.shown, matching.length);
    const more = h("button", { type: "button", class: "small", "data-key": "more" },
      `Show ${fmt.int(Math.min(LIST_PAGE, hidden))} more of ${fmt.int(hidden)} not shown`);
    more.addEventListener("click", () => {
      const drawn = recent.querySelectorAll("tr.clickable").length;
      list.shown += LIST_PAGE;
      draw();
      // Where the button was, not after the rows it brought.
      recent.querySelectorAll("tr.clickable")[drawn]?.focus({ preventScroll: true });
    });
    rerender(recent,
      filtered && data.recent.length ? h("p", { class: "note" }, `${fmt.int(matching.length)} of ${fmt.int(data.recent.length)} finished request(s) match.`) : null,
      table(columns, rows,
        { empty: filtered ? "No finished request matches." : "No finished request since the router started." }),
      hidden ? h("p", { class: "note" }, more) : null);
  };

  /// Has the buttons lead to the neighbours the list last drawn gives.
  const aimSteps = () => {
    const { newer, older, through } = neighbours;
    for (const [i, [label, to]] of [["Newer", newer], ["Older", older]].entries()) {
      if (!steps[i]) continue;
      steps[i].textContent = label + through;
      steps[i].disabled = !to;
      steps[i].title = to ? rowLabel(to) : "";
      steps[i].onclick = () => go("requests", to.id);
    }
  };

  /// Fresh buttons for a panel about to be drawn. Those of the panel it takes
  /// the place of stay in it, where a redraw looks for the focus.
  const drawSteps = () => {
    steps = [0, 1].map(() => h("button", { type: "button", class: "small" }));
    aimSteps();
    return steps;
  };

  const draw = () => {
    drawFlight();
    drawList();
  };

  /// Whether the open request's last read failed for a reason another read
  /// can mend; one the router no longer holds is not asked for again.
  let detailMissed = false;
  const readDetail = async (id, opening) => {
    const error = await showRequest(detail, id, { opening, steps: drawSteps, wanted: () => id === selected && detail.isConnected });
    if (id === selected) detailMissed = Boolean(error);
  };

  // Elapsed times tick in the page; only real changes redraw. A stream in
  // flight changes its bytes on every poll, which redraws its strip and not
  // the finished list beside it.
  let drawnFlight = null;
  let drawnRecent = null;
  const load = async () => {
    let fresh;
    try {
      fresh = await api("/api/requests");
    } catch (error) {
      drawnFlight = drawnRecent = null;
      throw error;
    }
    noteServerTime(fresh.now);
    // An answer that lands after the reader left the tab scrolls nothing and
    // leaves the list as it was left.
    if (!recent.isConnected) return;
    const flight = JSON.stringify(fresh.in_flight.map(({ elapsed_ms, ...rest }) => rest));
    const recentNow = JSON.stringify(fresh.recent);
    // An exchange still running keeps changing, so its detail is read again
    // with the list until the read that sees how it ended; a finished one
    // does not change again, and is read again only after a read that failed.
    if (selected && (detailMissed || (data && data.in_flight.some((v) => v.id === selected)))) readDetail(selected, false);
    if (recentNow !== drawnRecent) {
      // What a reader is looking at stays drawn when others come in above it.
      const arrived = fresh.recent.slice(0, Math.max(0, fresh.recent.findIndex((v) => v.id === list.newest)));
      if (selected || resume || window.scrollY > 0) list.shown += arrived.filter(matcher()).length;
      list.newest = fresh.recent.length ? fresh.recent[0].id : null;
      const first = !data;
      data = fresh;
      draw();
      if (first) settle();
    } else if (flight !== drawnFlight) {
      data = fresh;
      drawFlight();
    }
    drawnFlight = flight;
    drawnRecent = recentNow;
  };
  filter.addEventListener("input", () => { state.requestsFilter = filter.value; draw(); });
  errorsOnly.addEventListener("change", () => { state.errorsOnly = errorsOnly.checked; draw(); });

  replace(master,
    panel("Recent", h("span", { class: "muted" }, "last ended first; kept in memory until restart"),
      h("div", { class: "controls" }, clearable(filter), h("label", null, errorsOnly, " Errors only")),
      recent),
    detail);
  view.append(inFlight, master);

  /// Whether the detail is below the list, as on a narrow window.
  const stacked = () => getComputedStyle(detail).position === "static";

  /// Puts a list the reader comes back to where they left it, the open
  /// request on screen.
  const settle = () => {
    resumePlace(recent, resume);
    resume = null;
    if (!selected) return;
    if (stacked()) {
      if (detail.hasChildNodes()) reveal(detail);
      return;
    }
    const row = keyed(view, selected);
    if (row && !onScreen(row.getBoundingClientRect())) row.scrollIntoView({ block: "center" });
  };

  keepPlace(recent, list);

  /// Opens `id` beside the list, or closes what is open for null. The row
  /// opened or closed stays where it is on screen, or is brought there; the
  /// focus goes back to it from a detail that closes.
  const open = (id) => {
    const key = id || selected;
    const before = key && keyed(view, key)?.getBoundingClientRect();
    const active = document.activeElement;
    const returning = !id && (active === document.body || detail.contains(active));
    selected = id;
    master.classList.toggle("open", Boolean(id));
    draw();
    if (id) readDetail(id, true);
    else replace(detail);
    const row = key && keyed(view, key);
    if (!row) return;
    if (before && onScreen(before)) window.scrollBy(0, row.getBoundingClientRect().top - before.top);
    // Below the list the detail is what is brought on screen, once it is read.
    else if (!id || !stacked()) row.scrollIntoView({ block: "center" });
    if (returning) row.focus({ preventScroll: true });
  };

  const refresh = polled(recent, load, inFlight);
  refresh();
  every(2000, refresh);
  open(selected);
  return open;
}

/// "Today", "Yesterday", or the date.
function dayLabel(at) {
  const day = new Date(at);
  const today = new Date(serverNow());
  const days = Math.round((today.setHours(0, 0, 0, 0) - new Date(day).setHours(0, 0, 0, 0)) / 86400000);
  const date = day.toLocaleDateString([], { weekday: "short", month: "short", day: "numeric" });
  if (days === 0) return `Today — ${date}`;
  if (days === 1) return `Yesterday — ${date}`;
  return date;
}

/// When the last byte came, unless the answer completed with it: a stream that
/// stood still before its client left or a timeout ended it.
function lastByte(v) {
  if (!v.outcome) return [", last byte ", rel(v.last_byte_at)];
  const still = new Date(endOf(v)) - new Date(v.last_byte_at);
  return v.outcome !== "complete" && still >= 1000 ? `, last byte ${fmt.ms(still)} before the end` : null;
}

/// The whole prompt: what the backend read anew, from its cache, and into it.
/// Null for a backend that reported none of them.
function promptTokens(usage) {
  if (usage.input === null && !cacheKnown(usage)) return null;
  return usage.input + usage.cache_read + usage.cache_creation;
}

/// How much of the prompt the backend read from its cache, which is the
/// number the raw count is usually being compared against. A backend that
/// said nothing about caching gets no number: it is not a backend that
/// cached nothing, and saying 0% would be an answer it never gave.
function cacheShare(usage) {
  if (!usage) return null;
  if (!cacheKnown(usage)) return h("span", { class: "faint", title: "The backend reported no cache counters, as LiteLLM does when nothing was read from the cache" }, "not reported");
  const prompt = promptTokens(usage);
  return prompt ? fmt.pct(usage.cache_read / prompt) : null;
}

/// Whether anything is known about caching, by the same rule the router
/// uses: a line written before the flag existed answers with its counts.
function cacheKnown(usage) {
  return Boolean(usage.cache_reported || usage.cache_read > 0 || usage.cache_creation > 0);
}

/// Where the request went, under the name it was asked for by.
function backendLine(v) {
  if (!v.backend) return null;
  const line = `${v.backend} · ${v.upstream_model}`;
  return h("div", { class: "sub", title: line }, line);
}

/// Everything but a Messages request says what it was.
function pathNote(v) {
  return v.path === "/v1/messages" ? null : h("div", { class: "sub" }, v.path);
}

/// What a screen reader hears for a row: what tells it from the others first,
/// and last the session, whose rail is a colour.
function rowLabel(v) {
  return [outcomeLabel(v), v.status, v.requested_model, sends(v), v.session && `session ${sessionNumber(v.session)}`]
    .filter(Boolean).join(", ");
}

/// `after` follows the name the client sent, on its line. A recording does not
/// say how the name `matched`.
function modelCell(v, after = null) {
  if (!v.requested_model) return "–";
  if (!v.model) return [v.requested_model, after, h("div", { class: "sub" }, "no route")];
  if (v.model === v.requested_model) return [v.model, after];
  return [v.requested_model, after, h("div", { class: "sub" }, `→ ${v.model}${v.matched ? ` (${v.matched})` : ""}`)];
}

/// When a finished request ended, which is what the list is ordered by.
function endOf(v) {
  return new Date(new Date(v.received_at).getTime() + v.duration_ms).toISOString();
}

/// What a request is about in one line: what it answers its turn with, or the
/// prompt or notice that opened it.
function sends(v) {
  return (v.answers && v.step) || v.prompt || v.step || "no prompt of its own";
}

/// Whether a request says which turn it belongs to: a session or a prompt.
/// One with neither is a row of its own, as the list drew it before turns.
function hasTurn(v) {
  return Boolean(v.session || v.prompt);
}

/// The list, last ended first, cut into runs of adjacent rows of one turn: one
/// session and prompt, every row below the newest answering the one under
/// it. A turn another session's requests interleave is drawn as several
/// runs, each under its own bar. `answers` is the router's, by the rule the
/// Recordings list groups by.
function turnRuns(list) {
  const runs = [];
  let run = null;
  for (const v of list) {
    const newer = run && run[run.length - 1];
    const carries = newer && hasTurn(v) && hasTurn(newer)
      && newer.answers && v.session === newer.session && v.prompt === newer.prompt
      && new Date(endOf(v)).toDateString() === new Date(endOf(newer)).toDateString();
    if (carries) run.push(v);
    else runs.push(run = [v]);
  }
  return runs;
}

/// The row above a run: its session, the prompt of its turn, the effort its
/// newest request asked for and how many requests the run holds. A turn a
/// notice opened has no prompt, and the notice stands in for it.
function turnBar(run, previous, columns, narrowTo) {
  const head = run[0];
  const opener = run[run.length - 1];
  const label = head.prompt
    ? h("span", { class: "turn-prompt", title: head.prompt }, head.prompt)
    : h("span", { class: "turn-prompt muted" }, !opener.answers && opener.step ? opener.step : "no prompt of its own");
  const facts = [
    head.effort ? `effort ${head.effort}` : null,
    run.length > 1 ? `${run.length} requests` : null,
    rel(endOf(head)),
  ].filter(Boolean);
  // Keyed by the request that opened the turn, which the run keeps as it grows.
  return h("tr", { class: "turnbar", "data-key": `turn:${opener.id}` },
    h("td", { ...railCell(head.session, previous), colspan: columns },
      h("div", { class: "turn-line" },
        head.session ? sessionMark(head.session, narrowTo) : null,
        label,
        h("span", { class: "sub" }, facts.flatMap((fact, i) => (i ? [" · ", fact] : [fact]))))));
}

/// What a request in a turn sends, under its time: the tool results it
/// returns. The request that opens the turn sends what the bar above already
/// shows, its prompt or the notice that woke the model.
function turnStep(v) {
  if (!v.answers || !v.step) return h("div", { class: "sub" }, "opens the turn");
  return h("div", { class: "sub mono clamp", title: v.step }, v.step);
}

/// Draws request `id` in `target`, headed by the buttons `steps` makes for
/// going to its neighbours.
/// `opening` brings the panel on screen and the focus to its heading; without
/// it an open panel is only drawn anew. An answer that is no longer `wanted`,
/// because the reader went on to another request or tab, is dropped.
async function showRequest(target, id, { opening, steps, wanted }) {
  const show = (drawn) => {
    drawn.querySelector("h2").tabIndex = -1;
    rerender(target, drawn);
    if (!opening) return;
    target.scrollTop = 0;
    // The line held was one of the request shown before.
    reading.place = readingPlace();
    reveal(target);
    target.querySelector("h2").focus({ preventScroll: true });
  };
  return guarded(target, async () => {
    const close = h("button", { type: "button", class: "small", onclick: () => go("requests") }, "Close");
    let v;
    try {
      v = await api(`/api/requests/${encodeURIComponent(id)}`);
    } catch (error) {
      if (!wanted()) return;
      if (error.status !== 404) throw error;
      show(forgotten(id, close));
      return;
    }
    if (!wanted()) return;
    const recording = v.recording
      ? h("button", { type: "button", class: "small", onclick: () => go("recordings", v.recording) }, "Open recording")
      : null;
    const p = v.params;
    show(panel(`Request ${v.id}`, [steps(), recording, close],
      h("div", { class: "form-row" }, v.status === null ? null : exchangeStatus(v), outcomeBadge(v)),
      v.error ? [h("h3", null, v.outcome === "asked_to_resend" ? "Reason" : "Error"), h("pre", null, v.error)] : null,
      v.hints.length ? [h("h3", null, "Hints"), v.hints.map((hint) =>
        h("div", { class: "hint" }, hint.summary, hint.snippet ? snippet(hint.snippet) : null))] : null,
      h("h3", null, "Client"),
      h("dl", { class: "facts" },
        fact("Received", `${fmt.time(v.received_at)} from ${v.peer || "–"}${v.source === "console" ? " (console test)" : ""}`),
        v.session ? fact("Session", sessionFact(v.session)) : null,
        fact("Client", v.client ? h("span", { class: "wrap-anywhere" }, v.client) : unset()),
        fact("Betas", v.betas.length ? v.betas.map((flag) => h("div", { class: "mono wrap-anywhere" }, flag)) : unset("none"))),
      h("h3", null, "Asked"),
      h("dl", { class: "facts" },
        v.prompt ? fact("Turn", v.prompt) : null,
        v.step ? fact("Step", v.step) : null,
        fact("Request", `${v.method} ${v.path}, ${fmt.bytes(p.bytes)}${v.stream ? ", stream" : ""}`),
        fact("Model", v.requested_model ? `${v.requested_model}${v.model ? ` → ${v.model} (${v.matched})` : " (no route)"}` : "–"),
        fact("Effort", v.effort || unset()),
        fact("Thinking", p.thinking ? `${p.thinking}${p.thinking_budget !== null ? `, budget ${fmt.int(p.thinking_budget)}` : ""}` : unset()),
        fact("Max tokens", p.max_tokens !== null ? fmt.int(p.max_tokens) : unset()),
        fact("Context", `${fmt.int(p.messages)} message(s) · ${fmt.int(p.tools)} tool(s)${p.mcp_tools ? `, ${fmt.int(p.mcp_tools)} from MCP` : ""} · ${fmt.int(p.system_blocks)} system block(s)`)),
      h("h3", null, "Answer"),
      h("dl", { class: "facts" },
        fact("Backend", v.backend ? `${v.backend} (${v.kind}), upstream model ${v.upstream_model}` : "–"),
        fact("Status", v.status === null ? "–" : `${v.status}${v.attempts ? ` after ${v.attempts} attempt(s)` : ""}${v.credential_refreshed ? ", one re-sent with a re-acquired credential" : ""}`),
        fact("Timing", [`headers ${fmt.ms(v.latency_ms)}, first token ${fmt.ms(v.ttfb_ms)}, `,
          v.outcome ? `total ${fmt.ms(v.duration_ms)}` : ["running for ", since(v.received_at, "ms")],
          v.last_byte_at ? lastByte(v) : null]),
        v.stop_reason ? fact("Stop reason", h("span", { class: "mono" }, v.stop_reason)) : null,
        fact("Tokens", v.usage ? tokenFacts(v.usage) : v.outcome ? "not reported" : "not read yet"),
        // Measured only on streamed answers that complete.
        v.output_tokens_per_second ? fact("Output speed", fmt.rate(v.output_tokens_per_second)) : null,
        fact("Body", `${fmt.bytes(v.bytes)} sent to the client`)),
      v.error_body ? [h("h3", null, "Upstream error body"), h("pre", null, prettyJson(v.error_body))] : null));
  });
}

/// The panel for a request the router no longer holds. Its recording, if one
/// was made, is on disk and outlives it.
function forgotten(id, close) {
  const search = () => {
    state.recordingsFilter = id;
    go("recordings");
  };
  return panel(`Request ${id}`, [close],
    h("p", null, "The router no longer holds this request: it keeps the last 200 finished ones, until it restarts."),
    h("p", null, h("button", { type: "button", class: "link", onclick: search }, "Look for its recording")));
}

function headerBottom() {
  return document.querySelector("header.top").getBoundingClientRect().bottom;
}

/// Whether any of a box shows between the sticky header and the window's end.
function onScreen({ top, bottom }) {
  return bottom > headerBottom() && top < window.innerHeight;
}

/// Scrolls the page so `target` starts just below the sticky header, unless
/// it already starts in the upper half of the window. `scrollIntoView` lines
/// up the bottom of a panel taller than the window.
function reveal(target) {
  const header = headerBottom();
  const top = target.getBoundingClientRect().top;
  if (top >= header && top < window.innerHeight / 2) return;
  const gap = parseFloat(getComputedStyle(document.documentElement).getPropertyValue("--space-4")) || 0;
  window.scrollTo({ top: window.scrollY + top - header - gap });
}

function fact(label, value) {
  // Keyed for `rerender`: a refresh can add lines above one being read.
  const key = typeof label === "string" ? `fact:${label}` : null;
  return [h("dt", { "data-key": key }, label), h("dd", null, value)];
}

/// A setting the request left out, said so rather than drawn as a dash.
function unset(text = "not set") {
  return h("span", { class: "muted" }, text);
}

/// Prompt and output, then where the prompt came from: the prompt is what a
/// context window holds, which the uncached input alone does not say.
function tokenFacts(usage) {
  const prompt = promptTokens(usage);
  return [`prompt ${fmt.int(prompt)}, output ${fmt.int(usage.output)}`,
    h("div", { class: "sub" }, cacheKnown(usage)
      ? `${fmt.int(usage.input)} new · ${fmt.int(usage.cache_read)} read from cache${prompt ? ` (${fmt.pct(usage.cache_read / prompt)})` : ""} · ${fmt.int(usage.cache_creation)} written`
      : "the backend reported no cache counters, as LiteLLM does when nothing was read from the cache")];
}

/// JSON laid out in lines with every value as it was written, which a parse
/// and a re-print does not keep: 1.0 becomes 1, a large integer is rounded.
/// Text that is not JSON is returned as it is.
function prettyJson(text) {
  try {
    JSON.parse(text);
  } catch {
    return text;
  }
  const out = [];
  let depth = 0;
  let opened = false;
  const line = () => `\n${"  ".repeat(depth)}`;
  for (let i = 0; i < text.length; i++) {
    const c = text[i];
    if (" \n\r\t".includes(c)) continue;
    if (c === "}" || c === "]") {
      depth--;
      out.push(opened ? c : line() + c);
      opened = false;
      continue;
    }
    if (opened) out.push(line());
    opened = c === "{" || c === "[";
    if (opened) {
      depth++;
      out.push(c);
    } else if (c === ",") {
      out.push(c, line());
    } else if (c === ":") {
      out.push(": ");
    } else {
      let end = i + 1;
      if (c === '"') {
        while (text[end] !== '"') end += text[end] === "\\" ? 2 : 1;
        end++;
      } else {
        while (end < text.length && !", \n\r\t]}".includes(text[end])) end++;
      }
      out.push(text.slice(i, end));
      i = end - 1;
    }
  }
  return out.join("");
}

// ---------------------------------------------------------------- statistics

function stats(view) {
  const ranges = h("span", { class: "segmented", role: "group", "aria-label": "Range" });
  const body = h("div", { "data-key": "statistics" });
  const drawRanges = () => replace(ranges, [["1d", "24 hours"], ["7d", "7 days"], ["30d", "30 days"], ["all", "All kept"]].map(([id, label]) =>
    h("button", {
      type: "button",
      "aria-pressed": state.statsRange === id ? "true" : "false",
      onclick: () => { state.statsRange = id; drawRanges(); refresh.reset(); },
    }, label)));
  let drawn = null;
  const load = async () => {
    const range = state.statsRange;
    let data;
    try {
      data = await api(`/api/stats?range=${range}`);
    } catch (error) {
      drawn = null;
      throw error;
    }
    // Asked before the range changed: the load the change queued draws it.
    if (range !== state.statsRange) return;
    const signature = JSON.stringify({ ...data, report: data.report && { ...data.report, since: null } });
    if (signature === drawn) return;
    drawn = signature;
    body.querySelectorAll(".chart .plot").forEach((plot) => chartObserver.unobserve(plot));
    rerender(body, statsContent(data));
  };
  const refresh = polled(body, load);
  drawRanges();
  view.append(panel("Statistics", ranges, body));
  refresh();
  every(30000, refresh);
}

function statsContent(data) {
  if (!data.enabled) {
    return banner(["Statistics are off. Remove ", h("code", null, "enabled = false"), " from ", h("code", null, "[stats]"), " to record them."], "info");
  }
  const report = data.report;
  const total = report.total;
  const errorRate = total.requests ? total.errors / total.requests : null;
  const cards = h("div", { class: "cards" },
    card("Requests", fmt.int(total.requests)),
    card("Errors", `${fmt.int(total.errors)} (${fmt.pct(errorRate)})`),
    card("Fallbacks", fmt.int(total.defaulted)),
    card("Credential re-sends", fmt.int(total.credential_refreshed)),
    card("Input tokens", fmt.int(total.input_tokens)),
    card("Output tokens", fmt.int(total.output_tokens)),
    card("Cache hit rate", fmt.pct(total.cache_hit_rate), {
      sub: total.cache_silent
        ? `${fmt.int(total.cache_silent)} request(s) reported no cache counters`
        : null,
    }),
    card("Output speed", fmt.rate(total.output_tokens_per_second)));
  const compare = h("div", { class: "compare" });
  const picks = [];
  const drawCompare = () => {
    markCompared(report, picks);
    rerender(compare, comparePanel(report, drawCompare));
  };
  const modelRows = report.models.map((row) => {
    const cells = [h("td", null, h("strong", { class: "mono" }, row.key), h("div", { class: "sub" }, row.backend || ""))];
    if (row.key === UNROUTED) return statsRow(row, ...cells);
    const tr = statsRow(row, ...cells, {
      class: "clickable",
      role: "button",
      onclick: () => { toggleCompared(report, row.key); drawCompare(); },
    });
    picks.push({ key: row.key, tr });
    return tr;
  });
  const dayRows = report.days.map((row) => statsRow(row, h("td", { class: "nowrap mono" }, row.key)));
  const headers = (...first) => [...first, ["Requests", "num"], ["Errors", "num"], ["Retried", "num"], ["Left", "num"],
    ["First token p50 / p95", "num"], ["Duration p50 / p95", "num"], ["Input", "num"], ["Output", "num"],
    ["Cache read", "num"], ["Cache write", "num"], ["Cache hit", "num"], ["Speed", "num"]];
  drawCompare();
  return [
    cards,
    report.series.length
      ? [h("h3", null, `Over time, per ${BUCKET_WORDS[report.bucket] || report.bucket}`), statsCharts(report), seriesTable(report)]
      : null,
    h("h3", null, "By model"),
    h("p", { class: "note" }, `Pick up to ${COMPARED_MAX} models to draw them against one another.`),
    table(headers("Model"), modelRows, { empty: "No request in this range." }),
    compare,
    report.fallbacks.length
      ? [h("h3", null, "Names no route serves"),
        h("p", { class: "note" }, "Claude Code asked for these names. The default model served them, or nothing did and the request failed with 404. Give a model the name as an alias to serve it on purpose."),
        table(["Requested", "Served by", ["Requests", "num"], "Last seen"], report.fallbacks.map((f) =>
          h("tr", null,
            h("td", { class: "mono wrap-anywhere" }, f.requested),
            h("td", { class: "mono" }, f.model || h("span", { class: "error-text" }, "nothing (404)")),
            h("td", { class: "num" }, fmt.int(f.requests)),
            h("td", { class: "nowrap" }, rel(f.last_seen)))))]
      : null,
    h("h3", null, "By day (UTC)"),
    table(headers("Date"), dayRows, { empty: "No request in this range." }),
    h("p", { class: "note" },
      "Latency percentiles count successful, complete requests only; speed is output tokens over the time after the first token of streamed answers. ",
      "A hit rate counts only what a backend said of its cache: once it has reported cached tokens of a model, a later whole answer without cache counters counts as a miss. vLLM ships with prefix caching on and ",
      h("code", null, "--enable-prompt-tokens-details"), " off, and SGLang with ",
      h("code", null, "--enable-cache-report"), " off, so a silent backend is not one that never hit. Files: ",
      h("code", null, data.dir), "."),
  ];
}

/// How many models the charts can hold apart at once: the series palette was
/// validated as a set of three, and a fourth line would be a colour nobody
/// checked against the rest.
const COMPARED_MAX = 3;
/// Requests no route served are a group, not a model: their latency is a
/// 404's, so they are not offered for comparison.
const UNROUTED = "(unrouted)";

/// Models picked for the comparison, in the order picked, dropping any the
/// range no longer holds.
function compared(report) {
  const has = new Set(report.models.map((row) => row.key));
  state.statsCompared = state.statsCompared.filter((key) => has.has(key));
  return state.statsCompared;
}

/// How a model's row says it is in the comparison, and which line in there
/// is its own. A column of checkboxes would say the same and cost the width
/// of one, which a table of thirteen columns does not have; the row itself is
/// how this console has always let one be picked.
function markCompared(report, rows) {
  const picked = compared(report);
  const full = picked.length >= COMPARED_MAX;
  for (const { key, tr } of rows) {
    const at = picked.indexOf(key);
    tr.classList.toggle("selected", at >= 0);
    for (let i = 1; i <= COMPARED_MAX; i++) tr.classList.toggle(`compared-${i}`, at === i - 1);
    const barred = at < 0 && full;
    tr.setAttribute("aria-pressed", at >= 0 ? "true" : "false");
    tr.setAttribute("aria-disabled", barred ? "true" : "false");
    tr.title = barred
      ? `Comparing ${COMPARED_MAX} models at a time; drop one first`
      : at >= 0
        ? `Stop comparing ${key}`
        : `Compare ${key}`;
  }
}

/// Picks a model, or drops it. A pick past the third is refused rather than
/// pushing one out: which one left would be the reader's guess.
function toggleCompared(report, key) {
  const picked = compared(report);
  if (picked.includes(key)) {
    state.statsCompared = picked.filter((one) => one !== key);
  } else if (picked.length < COMPARED_MAX) {
    state.statsCompared = [...picked, key];
  }
}

/// Measures that are one number a bucket, which is what can be drawn for
/// several models on one axis. A composition, such as the token split, is
/// not among them: stacked bars for three models read as nine. Every measure
/// here is a line, bars included: stacking three models would add them up,
/// which answers a question nobody asked of a comparison.
const COMPARE_CHARTS = [
  { title: "Requests", kind: "lines", integer: true, axis: "count", format: "int", of: (row) => row.requests },
  { title: "Error rate", kind: "lines", axis: "pct", format: "pct", of: (row) => (row.requests ? row.errors / row.requests : null) },
  { title: "Time to first token", subtitle: "p50", kind: "lines", axis: "ms", format: "ms", of: (row) => row.ttfb_p50_ms },
  { title: "Output speed", subtitle: "tokens per second of streamed answers", kind: "lines", axis: "rate", format: "rate", of: (row) => row.output_tokens_per_second },
];

/// The models picked, drawn against one another. Colour means the model in
/// here and nowhere else on the page, so the block says which models it
/// holds and closes around them; the dashes carry the same apart for a
/// reader the colours do not.
function comparePanel(report, redraw) {
  const picked = compared(report);
  if (!picked.length) return null;
  const keys = report.series.map((row) => row.key);
  const series = picked.map((key, i) => ({
    label: key,
    cls: `s${i + 1}`,
    dash: i,
    values: (report.model_series[key] || []).map((row) => row),
  }));
  const clear = h("button", { type: "button", class: "small" ,
    onclick: () => { state.statsCompared = []; redraw(); } }, "Clear");
  return panel(picked.length > 1 ? "Models compared" : `Model ${picked[0]}`, clear,
    h("div", { class: "charts" }, COMPARE_CHARTS.map((measure) => chart({
      title: measure.title,
      subtitle: measure.subtitle,
      kind: measure.kind,
      integer: measure.integer,
      axis: axisFormat[measure.axis],
      format: fmt[measure.format],
      keys,
      bucket: report.bucket,
      series: series.map((one) => ({
        label: one.label,
        cls: one.cls,
        dash: one.dash,
        values: one.values.map(measure.of),
      })),
    }))));
}

/// `first` is the leading cell or cells; a trailing object is the row's own
/// props, for a row that can be picked.
function statsRow(row, ...first) {
  const props = typeof first.at(-1) === "object" && !(first.at(-1) instanceof Node) ? first.pop() : null;
  const errorRate = row.requests ? row.errors / row.requests : null;
  const tr = props && props.onclick
    ? openRow(props, props.onclick, ...cellsOf(row, first, errorRate))
    : h("tr", props, ...cellsOf(row, first, errorRate));
  return tr;
}

function cellsOf(row, first, errorRate) {
  return [
    first,
    h("td", { class: "num" }, fmt.int(row.requests)),
    h("td", { class: "num" }, row.errors ? h("span", { class: "error-text" }, `${fmt.int(row.errors)} (${fmt.pct(errorRate)})`) : "0"),
    h("td", { class: "num" }, fmt.int(row.retried)),
    h("td", { class: "num" }, fmt.int(row.disconnects)),
    h("td", { class: "num" }, `${fmt.ms(row.ttfb_p50_ms)} / ${fmt.ms(row.ttfb_p95_ms)}`),
    h("td", { class: "num" }, `${fmt.ms(row.duration_p50_ms)} / ${fmt.ms(row.duration_p95_ms)}`),
    h("td", { class: "num" }, fmt.int(row.input_tokens)),
    h("td", { class: "num" }, fmt.int(row.output_tokens)),
    h("td", { class: "num" }, fmt.int(row.cache_read_tokens)),
    h("td", { class: "num" }, fmt.int(row.cache_creation_tokens)),
    h("td", { class: "num" }, fmt.pct(row.cache_hit_rate),
      row.cache_silent ? h("div", { class: "sub" }, `${fmt.int(row.cache_silent)} silent`) : null),
    h("td", { class: "num" }, fmt.rate(row.output_tokens_per_second)),
  ];
}

// ---------------------------------------------------------------- charts

const SVG_NS = "http://www.w3.org/2000/svg";
const PLOT_HEIGHT = 140;
/// Room above the bars and lines of a chart, and below them for the times.
const PLOT_ABOVE = 8;
const PLOT_BELOW = 22;
const BUCKET_WORDS = { "1h": "hour", "6h": "6 hours", "1d": "day (UTC)" };

/// Charts draw at their card's width, and again when it changes.
const chartObserver = new ResizeObserver((entries) => {
  for (const entry of entries) {
    if (entry.target.redraw) entry.target.redraw();
  }
});

function svg(tag, attrs) {
  const el = document.createElementNS(SVG_NS, tag);
  for (const [key, value] of Object.entries(attrs || {})) {
    if (value !== null && value !== undefined) el.setAttribute(key, String(value));
  }
  return el;
}

function present(value) {
  return value !== null && value !== undefined;
}

const axisFormat = {
  count: (v) => Number(v).toLocaleString(),
  compact: (v) => (v >= 1e6 ? `${(v / 1e6).toFixed(v >= 1e7 ? 0 : 1)}M` : v >= 1e3 ? `${(v / 1e3).toFixed(v >= 1e4 ? 0 : 1)}K` : String(Math.round(v))),
  ms: (v) => (v >= 1000 ? `${(v / 1000).toFixed(v % 1000 ? 1 : 0)} s` : `${Math.round(v)} ms`),
  rate: (v) => (v < 10 && v % 1 ? v.toFixed(1) : String(Math.round(v))),
  pct: (v) => `${(v * 100).toFixed(v < 0.1 ? 1 : 0)}%`,
};

/// Four ticks or so on clean numbers from zero.
function niceScale(max, integer) {
  if (!(max > 0)) return integer ? { top: 4, step: 1 } : { top: 1, step: 0.25 };
  const rough = max / 4;
  const power = 10 ** Math.floor(Math.log10(rough));
  const multiples = integer ? [1, 2, 5, 10] : [1, 2, 2.5, 5, 10];
  let step = multiples.map((m) => m * power).find((candidate) => candidate >= rough);
  if (integer) step = Math.max(1, Math.round(step));
  return { top: Math.ceil(max / step) * step, step };
}

/// A bucket as an axis label, or with its span for a readout. Days are UTC
/// dates, as the statistics files are; hours are the viewer's local time.
function bucketLabel(key, bucket, long) {
  const start = new Date(key);
  const day = (d, options = {}) => d.toLocaleDateString([], { month: "short", day: "numeric", ...options });
  const time = (d) => d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  const hour = (d) => d.toLocaleTimeString([], { hour: "numeric" });
  if (bucket === "1d") return `${day(start, { timeZone: "UTC" })}${long ? " (UTC)" : ""}`;
  const hours = bucket === "6h" ? 6 : 1;
  const end = new Date(start.getTime() + hours * 3600 * 1000);
  if (!long) return bucket === "6h" ? `${day(start)} ${hour(start)}` : hour(start);
  return `${day(start)} ${time(start)}–${time(end)}`;
}

const measuring = document.createElement("canvas").getContext("2d");

/// Rendered width of axis text, so labels are placed by what they occupy.
function textWidth(text, font) {
  measuring.font = font;
  return measuring.measureText(text).width;
}

function columnPath(x, y, width, height, radius) {
  const r = Math.min(radius, width / 2, height);
  return `M${x},${y + height}V${y + r}Q${x},${y} ${x + r},${y}H${x + width - r}Q${x + width},${y} ${x + width},${y + r}V${y + height}Z`;
}

function statsCharts(report) {
  const rows = report.series;
  const keys = rows.map((row) => row.key);
  const bucket = report.bucket;
  return h("div", { class: "charts" },
    chart({
      title: "Requests",
      kind: "bars",
      integer: true,
      axis: axisFormat.count,
      format: fmt.int,
      keys,
      bucket,
      series: [
        { label: "OK", cls: "s1", values: rows.map((row) => row.requests - row.errors) },
        { label: "Errors", cls: "crit", values: rows.map((row) => row.errors) },
      ],
      extra: (i) => (rows[i].disconnects ? [["client left", fmt.int(rows[i].disconnects)]] : []),
    }),
    chart({
      title: "Tokens",
      kind: "bars",
      integer: true,
      axis: axisFormat.compact,
      format: fmt.int,
      keys,
      bucket,
      series: [
        { label: "Prompt", cls: "s1", values: rows.map((row) => row.input_tokens + row.cache_creation_tokens) },
        { label: "Prompt from cache", cls: "s2", values: rows.map((row) => row.cache_read_tokens) },
        { label: "Output", cls: "s3", values: rows.map((row) => row.output_tokens) },
      ],
    }),
    chart({
      title: "Time to first token",
      kind: "lines",
      axis: axisFormat.ms,
      format: fmt.ms,
      keys,
      bucket,
      series: [
        { label: "p50", cls: "s1", values: rows.map((row) => row.ttfb_p50_ms) },
        { label: "p95", cls: "s2", values: rows.map((row) => row.ttfb_p95_ms) },
      ],
    }),
    chart({
      title: "Output speed",
      subtitle: "tokens per second of streamed answers",
      kind: "lines",
      axis: axisFormat.rate,
      format: fmt.rate,
      keys,
      bucket,
      series: [{ label: "tok/s", cls: "s1", values: rows.map((row) => row.output_tokens_per_second) }],
    }));
}

function chart(spec) {
  const legend = spec.series.length > 1
    ? h("span", { class: "legend" }, spec.series.map((series) =>
      h("span", null, h("span", { class: `legend-key ${spec.kind === "lines" ? "line" : ""} bg-${series.cls}` }), series.label)))
    : h("span", { class: "legend" }, spec.subtitle || "");
  const plot = h("div", { class: "plot" });
  // It is drawn once it has a width; until then the page keeps its length.
  plot.style.minHeight = `${PLOT_ABOVE + PLOT_HEIGHT + PLOT_BELOW}px`;
  const tip = h("div", { class: "chart-tip", hidden: true, role: "status" });
  const figure = h("figure", { class: "chart" }, h("figcaption", null, h("span", null, spec.title), legend), plot, tip);
  let width = 0;
  plot.redraw = () => {
    const next = Math.floor(plot.clientWidth);
    if (!next || next === width) return;
    width = next;
    drawChart(plot, tip, spec, width);
  };
  chartObserver.observe(plot);
  return figure;
}

function drawChart(plot, tip, spec, width) {
  const n = spec.keys.length;
  const stackTotals = spec.keys.map((_, i) => spec.series.reduce((sum, series) => sum + (series.values[i] || 0), 0));
  const samples = spec.series.flatMap((series) => series.values.filter(present));
  const max = spec.kind === "bars" ? Math.max(0, ...stackTotals) : Math.max(0, ...samples);
  const { top, step } = niceScale(max, spec.integer);
  const ticks = [];
  for (let v = 0; v <= top + step / 2; v += step) ticks.push(v);
  const font = `11px ${getComputedStyle(plot).fontFamily}`;
  const left = Math.ceil(Math.max(...ticks.map((v) => textWidth(spec.axis(v), font)))) + 10;
  const right = 10;
  const plotWidth = Math.max(10, width - left - right);
  const above = PLOT_ABOVE;
  const height = above + PLOT_HEIGHT + PLOT_BELOW;
  const band = plotWidth / n;
  const y = (v) => above + PLOT_HEIGHT - (v / top) * PLOT_HEIGHT;
  const cx = (i) => left + band * i + band / 2;

  const root = svg("svg", {
    width,
    height,
    viewBox: `0 0 ${width} ${height}`,
    role: "img",
    tabindex: 0,
    "aria-label": `${spec.title} per ${BUCKET_WORDS[spec.bucket] || spec.bucket}. Arrow keys read each point; the table below has every value.`,
  });

  const grid = svg("g", { class: "grid" });
  const axis = svg("g", { class: "axis" });
  for (const v of ticks) {
    const ty = Math.round(y(v)) + 0.5;
    grid.append(svg("line", { x1: left, x2: left + plotWidth, y1: ty, y2: ty }));
    const label = svg("text", { x: left - 6, y: ty + 3.5, "text-anchor": "end" });
    label.textContent = spec.axis(v);
    axis.append(label);
  }
  // Time labels at a regular stride from the latest bucket, each kept inside
  // the chart and clear of its right-hand neighbour; the latest has none.
  const labels = spec.keys.map((key) => bucketLabel(key, spec.bucket, false));
  const widths = labels.map((text) => textWidth(text, font));
  const stride = Math.max(1, Math.ceil((Math.max(...widths) + 12) / band));
  let room = width + 8;
  for (let i = n - 1; i >= 0; i -= stride) {
    const x = Math.max(0, Math.min(cx(i) - widths[i] / 2, width - widths[i]));
    if (x + widths[i] > room - 8) continue;
    const label = svg("text", { x: x.toFixed(1), y: height - 6, "text-anchor": "start" });
    label.textContent = labels[i];
    axis.append(label);
    room = x;
  }

  const hover = svg("rect", { class: "hover-band", x: 0, y: above, width: Math.max(1, band), height: PLOT_HEIGHT, visibility: "hidden" });
  const marks = svg("g");
  if (spec.kind === "bars") {
    const barWidth = Math.max(1, Math.min(24, band - 2));
    spec.keys.forEach((_, i) => {
      const parts = spec.series.map((series) => [series, series.values[i] || 0]).filter(([, v]) => v > 0);
      let base = y(0);
      parts.forEach(([series, v], j) => {
        const gap = j > 0 ? 2 : 0;
        const size = Math.max(1, (v / top) * PLOT_HEIGHT - gap);
        const yTop = base - gap - size;
        const x = cx(i) - barWidth / 2;
        marks.append(j === parts.length - 1
          ? svg("path", { class: `fill-${series.cls}`, d: columnPath(x, yTop, barWidth, size, 4) })
          : svg("rect", { class: `fill-${series.cls}`, x, y: yTop, width: barWidth, height: size }));
        base = yTop;
      });
    });
  } else {
    for (const series of spec.series) {
      let d = "";
      series.values.forEach((v, i) => {
        if (!present(v)) return;
        const joined = i > 0 && present(series.values[i - 1]);
        d += `${joined ? "L" : "M"}${cx(i).toFixed(1)},${y(v).toFixed(1)}`;
        if (!joined && !(i < n - 1 && present(series.values[i + 1]))) {
          marks.append(svg("circle", { class: `dot fill-${series.cls}`, cx: cx(i), cy: y(v), r: 4 }));
        }
      });
      if (d) marks.prepend(svg("path", { class: `line stroke-${series.cls}${series.dash ? ` dash-${series.dash}` : ""}`, d }));
    }
  }

  const cross = svg("line", { class: "crosshair", x1: 0, x2: 0, y1: above, y2: above + PLOT_HEIGHT, visibility: "hidden" });
  const pointer = svg("g");
  root.append(grid, hover, marks, cross, pointer, axis);
  if (!stackTotals.some((total) => total > 0) && !samples.length) {
    const empty = svg("text", { class: "empty", x: left + plotWidth / 2, y: above + PLOT_HEIGHT / 2, "text-anchor": "middle" });
    empty.textContent = spec.kind === "bars" ? "No requests in this range" : "No samples in this range";
    root.append(empty);
  }

  let active = null;
  const show = (i) => {
    active = i;
    if (spec.kind === "bars") {
      hover.setAttribute("x", left + band * i);
      hover.setAttribute("visibility", "visible");
    } else {
      cross.setAttribute("x1", cx(i));
      cross.setAttribute("x2", cx(i));
      cross.setAttribute("visibility", "visible");
      pointer.replaceChildren(...spec.series.filter((series) => present(series.values[i])).map((series) =>
        svg("circle", { class: `dot fill-${series.cls}`, cx: cx(i), cy: y(series.values[i]), r: 4 })));
    }
    const rows = [...spec.series].reverse().map((series) => h("div", { class: "row" },
      h("span", { class: `tip-key bg-${series.cls}` }),
      h("strong", null, present(series.values[i]) ? series.format ? series.format(series.values[i]) : spec.format(series.values[i]) : "–"),
      series.label));
    const extra = spec.extra ? spec.extra(i).map(([label, value]) =>
      h("div", { class: "row" }, h("span", { class: "tip-key" }), h("strong", null, value), label)) : [];
    replace(tip, h("div", { class: "when" }, bucketLabel(spec.keys[i], spec.bucket, true)), rows, extra);
    tip.hidden = false;
    const figureWidth = plot.parentElement.clientWidth;
    let x = plot.offsetLeft + cx(i) + 12;
    if (x + tip.offsetWidth > figureWidth) x = plot.offsetLeft + cx(i) - 12 - tip.offsetWidth;
    tip.style.left = `${Math.max(0, x)}px`;
    tip.style.top = `${plot.offsetTop + above}px`;
  };
  const hide = () => {
    active = null;
    hover.setAttribute("visibility", "hidden");
    cross.setAttribute("visibility", "hidden");
    pointer.replaceChildren();
    tip.hidden = true;
  };

  const hits = svg("g");
  spec.keys.forEach((_, i) => {
    const hit = svg("rect", { class: "hit", x: left + band * i, y: 0, width: Math.max(1, band), height: above + PLOT_HEIGHT, "data-bucket": i });
    hit.addEventListener("pointerenter", () => show(i));
    hits.append(hit);
  });
  root.append(hits);
  root.addEventListener("pointerleave", hide);
  root.addEventListener("focus", () => show(active === null ? n - 1 : active));
  root.addEventListener("blur", hide);
  root.addEventListener("keydown", (event) => {
    const moves = { ArrowLeft: -1, ArrowRight: 1, Home: -n, End: n };
    if (!(event.key in moves)) return;
    event.preventDefault();
    show(Math.min(n - 1, Math.max(0, (active === null ? n - 1 : active) + moves[event.key])));
  });
  tip.hidden = true;
  plot.replaceChildren(root);
}

/// Every charted value, for reading without hovering.
function seriesTable(report) {
  return h("details", { class: "chart-table" },
    h("summary", null, "Chart data as a table"),
    table(["When", ["Requests", "num"], ["Errors", "num"], ["Prompt", "num"], ["From cache", "num"], ["Output", "num"], ["First token p50 / p95", "num"], ["Speed", "num"]],
      [...report.series].reverse().map((row) => h("tr", null,
        h("td", { class: "nowrap" }, bucketLabel(row.key, report.bucket, true)),
        h("td", { class: "num" }, fmt.int(row.requests)),
        h("td", { class: "num" }, fmt.int(row.errors)),
        h("td", { class: "num" }, fmt.int(row.input_tokens + row.cache_creation_tokens)),
        h("td", { class: "num" }, fmt.int(row.cache_read_tokens)),
        h("td", { class: "num" }, fmt.int(row.output_tokens)),
        h("td", { class: "num" }, `${fmt.ms(row.ttfb_p50_ms)} / ${fmt.ms(row.ttfb_p95_ms)}`),
        h("td", { class: "num" }, fmt.rate(row.output_tokens_per_second))))));
}

// ---------------------------------------------------------------- intercept

function intercept(view) {
  const body = h("div");
  view.append(body);
  let drawn = null;
  const load = async () => {
    const data = await api("/api/intercept");
    // The guide names the configuration file and a model to try.
    const status = state.status || await api("/api/status");
    const signature = JSON.stringify(data);
    if (signature === drawn) return;
    drawn = signature;
    rerender(body, interceptContent(data, status, () => {
      drawn = null;
      return refresh();
    }));
  };
  const refresh = polled(body, load);
  refresh();
  every(5000, refresh);
}

/// What a model list's last answer came to.
const LIST_LABEL = {
  bootstrap: ["Claude Code's picker", "api.anthropic.com/api/claude_cli/bootstrap"],
  app_start: ["Desktop app's picker", "claude.ai/edge-api/bootstrap/…/app_start"],
};

/// One step of the setup guide: where it stands, what it is, and what to do.
function setupStep(standing, title, ...content) {
  const mark = {
    done: () => badge("done", "ok"),
    check: () => badge("check", "warn"),
    todo: () => badge("to do"),
    optional: () => kindBadge("optional"),
    note: () => kindBadge("note"),
  }[standing]();
  return h("div", { class: "problem" }, mark, h("div", null, h("strong", null, title), content));
}

/// The guide before there is a listener: the table, the CA, a restart.
function interceptAbsent(status) {
  const file = status.config_path;
  return panel("Setup", null,
    h("p", { class: "note" },
      "The intercepting listener lets Claude Code keep its subscription while a [[models]] model takes its route, ",
      "and puts those models in Claude Code's and the desktop app's pickers. This router has none yet."),
    setupStep("todo", "Add the listener to the configuration",
      h("p", { class: "note" }, file ? ["In ", h("code", null, file), ":"] : "In the configuration file:"),
      snippet([
        "[intercept]",
        'listen = "127.0.0.1:8788"        # this machine only',
        '# listen = "0.0.0.0:8788"        # or the LAN too, with',
        '# allow = ["192.168.1.0/24"]     # the machines it serves',
      ].join("\n"))),
    setupStep("todo", "Create its certificate authority",
      h("p", { class: "note" }, "On this machine, once:"),
      snippet(file ? `anthroxy --config ${file} intercept init` : "anthroxy intercept init")),
    setupStep("todo", "Restart the router",
      h("p", { class: "note" },
        "The listener is bound at start: Restart on the Overview tab, or ",
        h("code", null, "systemctl --user restart anthroxy"),
        ". This tab then walks through the rest.")));
}

/// A button that saves the CA's certificate, saying in `failed` when it cannot.
function caDownload(failed) {
  return fileDownload("ca.pem", "/api/intercept/ca.pem", "anthroxy-intercept-ca.pem", failed);
}

/// A button that saves `path`'s answer as `file`, saying in `failed` when it cannot.
function fileDownload(label, path, file, failed) {
  const button = h("button", { type: "button", class: "small" }, `Download ${label}`);
  button.addEventListener("click", async () => {
    try {
      const res = await api(path, { raw: true });
      const url = URL.createObjectURL(await res.blob());
      const link = h("a", { href: url, download: file, class: "offscreen" });
      document.body.append(link);
      link.click();
      link.remove();
      setTimeout(() => URL.revokeObjectURL(url), 1000);
    } catch (error) {
      if (!(error instanceof SignedOut)) replace(failed, banner(`Could not download: ${error.message}`));
    }
  });
  return button;
}

/// The guide with a listener: each step judged by what the listener saw.
function interceptSetup(data, status, failed) {
  const seen = data.seen;
  const colon = data.listen.lastIndexOf(":");
  const port = data.listen.slice(colon + 1);
  const host = data.listen.slice(0, colon).replace(/^\[|\]$/g, "");
  const loopback = host === "::1" || host.startsWith("127.");
  // Every interface: the address this page was opened on reaches it too,
  // unless that is loopback, which another machine cannot use.
  const page = location.hostname;
  const pageLoopback = page === "localhost" || page === "[::1]" || page.startsWith("127.");
  const everyInterface = host === "0.0.0.0" || host === "::";

  const others = seen.peers.map((peer) => peer.ip).filter((ip) => ip !== "127.0.0.1" && ip !== "::1");
  let listener;
  if (!data.in_file) {
    listener = setupStep("check", "Listener",
      h("p", { class: "note" }, "[intercept] is gone from the configuration file. The listener runs until the router restarts; put the table back to keep it."));
  } else if (!loopback && !data.allow.length) {
    listener = setupStep("check", "Listener",
      h("p", { class: "note" },
        `Listening on ${data.listen}, open to every machine that reaches it, and it has no authentication. `,
        "Name the machines it serves in [intercept], then Reload on the Overview tab:"),
      snippet(`allow = [${(others.length ? others.map((ip) => `${ip}/32`) : ["192.168.1.0/24"]).map((range) => JSON.stringify(range)).join(", ")}]`));
  } else {
    listener = setupStep("done", "Listener",
      h("p", { class: "note" }, `Listening on ${data.listen}, `,
        loopback ? "for this machine only." : `for this machine and ${data.allow.join(", ")}.`));
  }

  const apiTerminated = seen.connections.terminated["api.anthropic.com"] || 0;
  // A connection is counted before the client has judged the certificate, and
  // Node judges it after the handshake: only a request says it was accepted.
  const apiServed = (seen.requests.relayed["api.anthropic.com"] || 0) + seen.requests.routed;
  // Both ways in stay on the page once one worked: the launcher is how a
  // further session is started without the settings, and the settings change
  // with [[models]].
  const launcher = [
    h("p", { class: "note" }, "One session at a time, without touching settings; it checks the listener and the CA first, and whatever follows goes to claude:"),
    snippet(data.launcher),
  ];
  const settings = [
    h("p", { class: "note" }, "Or for every session, in ", h("code", null, "~/.claude/settings.json"),
      " on this machine (for a desktop app's session over SSH or inside WSL, on that side):"),
    snippet(JSON.stringify(data.settings, null, 2)),
  ];
  let claudeCode;
  if (apiServed) {
    claudeCode = setupStep("done", "Claude Code",
      h("p", { class: "note" }, `${fmt.int(apiServed)} request(s) to api.anthropic.com came through here since the router started.`),
      launcher,
      h("details", null, h("summary", null, "Settings for every session, model windows included"), settings));
  } else if (apiTerminated) {
    claudeCode = setupStep("check", "Claude Code",
      h("p", { class: "note" },
        `${fmt.int(apiTerminated)} connection(s) to api.anthropic.com ended here without a request, as they do when the client does not trust the certificate: `,
        h("code", null, "NODE_EXTRA_CA_CERTS"), " has to name this router's ca.pem."),
      launcher, settings);
  } else {
    claudeCode = setupStep("todo", "Point Claude Code at it", launcher, settings);
  }

  const model = status.models[0] ? status.models[0].id : "<id>";
  const routed = seen.requests.routed
    ? setupStep("done", "A local model",
      h("p", { class: "note" }, `${fmt.int(seen.requests.routed)} request(s) took a [[models]] route.`))
    : setupStep("todo", "Use a local model",
      h("p", { class: "note" }, "In a session, or pick it in the picker once it lists it:"),
      snippet(`/model ${model}`));

  const appStart = seen.lists.app_start;
  const script = "anthroxy-desktop.ps1";
  const scriptDownload = () => fileDownload(script,
    `/api/intercept/desktop.ps1${everyInterface && !pageLoopback ? `?host=${encodeURIComponent(page)}` : ""}`, script, failed);
  const run = `powershell -ExecutionPolicy Bypass -File "$HOME\\Downloads\\${script}"`;
  // Stays once the step is done: that is when there is something to take back.
  const kept = [
    h("p", { class: "note" }, "If the Windows script set this up and [[models]] change, delete the old copy, save a new one and run that: ", scriptDownload()),
    h("p", { class: "note" }, "To take it back:"),
    snippet(`${run} -Undo`),
  ];
  let desktop;
  if (appStart && appStart.result === "rewritten") {
    desktop = setupStep("done", "The desktop app's picker",
      h("p", { class: "note" }, `It lists ${fmt.int(appStart.added)} [[models]] model(s), as of `, rel(appStart.at), "."),
      kept);
  } else if (appStart) {
    desktop = setupStep("check", "The desktop app's picker",
      h("p", { class: "note" }, appStart.result === "unchanged"
        ? "The app's model list came through, but gained no row: its shape was not the one expected, or it lists every model already."
        : `The app's model list answered HTTP ${appStart.status}; the picker keeps what it had.`),
      kept);
  } else {
    desktop = setupStep("optional", "Set up the desktop app on Windows",
      h("p", { class: "note" }, "Without this, ", h("code", null, `/model ${model}`),
        " works in a desktop session too, shown as an unsupported model. The script gives the app's picker named rows and its sessions the models' windows. On the Windows machine the app runs on, the host of a router in WSL2 included:"),
      h("p", { class: "note" }, "1. Save the script: ", scriptDownload()),
      h("p", { class: "note" }, "2. Run it in a PowerShell window, not one opened as administrator. It has Windows ask for administrator rights to trust the certificate authority and to send this one app through the listener:"),
      snippet(run),
      h("p", { class: "note" }, "3. Quit the app from its tray icon and open it again. This step is done once its model list comes through."),
      h("p", { class: "note" }, "The app's sessions inside WSL or over SSH do not get any of this: they need the Claude Code settings above on that side."),
      loopback
        ? h("p", { class: "note" }, "An app on another machine does not reach this loopback listener: set ", h("code", null, "listen"), " to a LAN address and ",
          h("code", null, "allow"), " to that machine, or keep ", h("code", null, `ssh -N -L ${port}:127.0.0.1:${port} <this machine>`), " running there.")
        : everyInterface && pageLoopback
          ? h("p", { class: "note" }, "For an app on another machine, download the script from this page opened at this machine's address.")
          : null,
      h("p", { class: "note" }, "Certificate and proxy hold for every account of that machine. To take it all back:"),
      snippet(`${run} -Undo`));
  }

  return panel("Setup", null,
    listener,
    claudeCode,
    routed,
    desktop,
    setupStep("note", "If something breaks",
      h("p", { class: "note" }, "Turn interception off below, or run ", h("code", null, "anthroxy intercept off"),
        ": every host is tunnelled untouched within a second, with no restart and no change to Claude Code's settings.")));
}

function interceptContent(data, status, reload) {
  if (!data.configured) return interceptAbsent(status);
  const seen = data.seen;
  const failed = h("div");
  const act = async (button, path, method, payload) => {
    button.disabled = true;
    try {
      await api(path, { method, body: payload });
      replace(failed);
    } catch (error) {
      if (error instanceof SignedOut) return;
      replace(failed, banner(`Not changed: ${error.message}`));
    }
    await reload();
  };

  const on = data.switch.on;
  const toggle = h("button", { type: "button", class: on ? null : "primary" }, on ? "Turn interception off" : "Turn interception on");
  toggle.addEventListener("click", () => {
    if (on && !confirm("Tunnel every host untouched? Sessions on a [[models]] model fail until it is on again; Anthropic's models keep working.")) return;
    act(toggle, "/api/intercept/switch", "POST", { on: !on });
  });
  const refused = data.switch.refused.map(({ host, peer }) => h("tr", null,
    h("td", { class: "mono" }, host),
    h("td", { class: "mono" }, peer),
    h("td", { class: "note" }, "It refused the certificate; tunnelled for this address until the router restarts.")));
  const clear = h("button", { type: "button", class: "small" }, "Terminate them again");
  clear.addEventListener("click", () => act(clear, "/api/intercept/refused", "DELETE"));

  const terminated = Object.entries(seen.connections.terminated);
  const terminatedTotal = terminated.reduce((sum, [, n]) => sum + n, 0);
  const relayed = Object.entries(seen.requests.relayed);
  const cards = h("div", { class: "cards" },
    card("Listening on", data.listen, { small: true }),
    card("Peers served", data.allow.length ? data.allow.join(", ") : "every peer", { small: true, sub: "loopback always" }),
    card("Terminated", fmt.int(terminatedTotal), { sub: terminated.map(([host, n]) => `${host} ${fmt.int(n)}`).join(" · ") || null }),
    card("Tunnelled", fmt.int(seen.connections.tunnelled)),
    card("Plain HTTP", fmt.int(seen.connections.plain)),
    card("Refused", fmt.int(seen.connections.refused), { sub: `${fmt.int(seen.connections.rejected)} not a proxy request · ${fmt.int(seen.connections.handshake_failed)} handshakes failed` }),
    card("Routed", fmt.int(seen.requests.routed), { sub: "to a [[models]] backend" }),
    card("Relayed", fmt.int(relayed.reduce((sum, [, n]) => sum + n, 0)), { sub: relayed.map(([host, n]) => `${host} ${fmt.int(n)}`).join(" · ") || null }));

  const lists = Object.entries(LIST_LABEL).map(([name, [label, where]]) => {
    const last = seen.lists[name];
    let result = h("span", { class: "muted" }, "not fetched since the router started");
    if (last) {
      result = last.result === "rewritten"
        ? badge(`${fmt.int(last.added)} added`, "ok")
        : last.result === "unchanged"
          ? badge("passed through unchanged", "warn")
          : badge(`HTTP ${last.status}`, "err");
    }
    return h("tr", null,
      h("td", null, label, h("div", { class: "sub mono" }, where)),
      h("td", null, result,
        last && last.result === "unchanged"
          ? h("div", { class: "sub" }, "Its shape was not the one expected, or it listed every model already.")
          : null),
      h("td", { class: "nowrap" }, last ? rel(last.at) : "–"));
  });

  const leaves = data.leaves.map((leaf) => h("tr", null,
    h("td", { class: "mono" }, leaf.host),
    h("td", { class: "nowrap" }, leaf.issued_on),
    h("td", { class: "nowrap" }, leaf.renew_on)));

  const peers = seen.peers.map((peer) => h("tr", null,
    h("td", { class: "mono" }, peer.ip),
    h("td", { class: "nowrap" }, rel(peer.last_seen)),
    h("td", { class: "num" }, fmt.int(peer.connections)),
    h("td", { class: "num" }, peer.refused ? badge(fmt.int(peer.refused), "err") : "0")));

  return [
    failed,
    interceptSetup(data, status, failed),
    panel("Switch", [toggle],
      h("p", null, on
        ? badge("on", "ok")
        : badge("off: every host tunnelled", "warn"),
        " ",
        h("span", { class: "note" }, on
          ? "api.anthropic.com and claude.ai are terminated; open connections close within a second of turning it off."
          : "Nothing is terminated; the router only tunnels.")),
      refused.length ? [table(["Host", "Client", "Why"], refused), clear] : null),
    panel("Listener", null, cards),
    panel("Model lists", null,
      h("p", { class: "note" }, "The [[models]] rows each picker gains, from its last answer."),
      table(["List", "Last answer", "When"], lists)),
    panel("Certificate authority", [caDownload(failed)],
      h("dl", { class: "facts" },
        fact("Directory", h("span", { class: "mono" }, data.ca.dir)),
        fact("SHA-256", h("span", { class: "mono" }, data.ca.sha256))),
      h("p", { class: "note" }, "Compare the fingerprint with the one a trust store shows after installing the file."),
      table(["Leaf", "Issued", "Replaced from"], leaves, { empty: "No leaf issued yet: nothing has been terminated since the router started." })),
    panel("Peers", null,
      table(["Address", "Last seen", ["Connections", "num"], ["Refused", "num"]], peers, { empty: "Nothing has connected since the router started." })),
  ];
}

// ---------------------------------------------------------------- tools

function tools(view) {
  const envBox = h("div");
  const probeBox = h("div");
  const smokeBox = h("div");
  view.append(
    h("div", { class: "grid-2" }, smokePanel(smokeBox), envPanel(envBox)),
    probePanel(probeBox));
  guarded(envBox, () => loadEnv(envBox));
  if (state.lastProbe) replace(probeBox, probeContent(state.lastProbe));
  if (state.lastSmoke) replace(smokeBox, smokeContent(state.lastSmoke));
}

function smokePanel(result) {
  const models = (state.status && state.status.models) || [];
  const model = h("select", { "aria-label": "Model" }, models.map((m) => h("option", { value: m.id }, `${m.id} (${m.backend})`)));
  const remembered = remembers.get(SMOKE_MODEL_KEY);
  if (models.some((m) => m.id === remembered)) model.value = remembered;
  model.addEventListener("change", () => remembers.set(SMOKE_MODEL_KEY, model.value));
  const prompt = h("input", { type: "text", placeholder: "Reply with one short sentence.", "aria-label": "Prompt" });
  const stream = h("input", { type: "checkbox" });
  stream.checked = true;
  const send = h("button", { class: "primary", type: "submit", disabled: !models.length }, "Send");
  const form = h("form", null,
    h("p", { class: "note" }, "Sends one short ", h("code", null, "/v1/messages"),
      " request through the model's route, as Claude Code would. It reaches the backend and costs tokens."),
    models.length ? null : h("p", { class: "note error-text" }, "The model list did not load. Reload the page to try again."),
    h("div", { class: "form-row" }, model, h("label", null, stream, " Stream"), send),
    h("div", { class: "form-row" }, prompt),
    result);
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    send.disabled = true;
    replace(result, h("p", { class: "muted" }, "Waiting for the answer…"));
    try {
      const body = { model: model.value, stream: stream.checked };
      if (prompt.value.trim()) body.prompt = prompt.value.trim();
      state.lastSmoke = await api("/api/smoke", { method: "POST", body });
      replace(result, smokeContent(state.lastSmoke));
    } catch (error) {
      if (!(error instanceof SignedOut)) replace(result, banner(error.message));
    } finally {
      send.disabled = false;
    }
  });
  return panel("Test request", null, form);
}

function smokeContent(s) {
  return [
    h("dl", { class: "facts" },
      fact("Status", [statusBadge(s.status), " ", h("button", { type: "button", class: "link", onclick: () => go("requests", s.request_id) }, s.request_id)]),
      fact("Route", s.backend ? `${s.model} → ${s.backend} / ${s.upstream_model}${s.stream ? " (stream)" : ""}` : s.model),
      fact("Timing", `first token ${fmt.ms(s.ttfb_ms)}, total ${fmt.ms(s.duration_ms)}${s.output_tokens_per_second ? `, ${fmt.rate(s.output_tokens_per_second)}` : ""}`),
      fact("Tokens", s.usage ? `input ${fmt.int(s.usage.input)}, output ${fmt.int(s.usage.output)}, cache read ${fmt.int(s.usage.cache_read)}` : "not reported")),
    s.text ? h("div", { class: "answer" }, s.text)
      : s.status < 400 && !s.error
        ? h("p", { class: "note" }, "The answer had no text. A reasoning model can spend the whole 128-token budget on thinking.")
        : null,
    s.error ? h("pre", { class: "error-text" }, s.error) : null,
    s.hints.map((hint) => h("div", { class: "hint" }, hint.summary, hint.snippet ? snippet(hint.snippet) : null)),
  ];
}

function envPanel(box) {
  return panel("Claude Code environment", null,
    h("p", { class: "note" }, "For the address this browser used to reach the router, which is what the Windows host can use as well."),
    box);
}

async function loadEnv(box) {
  const env = await api("/api/env");
  const formats = [["sh", "bash / zsh"], ["powershell", "PowerShell"], ["json", "settings.json"]];
  const shown = h("div");
  const switcher = h("span", { class: "segmented", role: "group", "aria-label": "Format" });
  const draw = () => {
    replace(switcher, formats.map(([id, label]) => h("button", {
      type: "button",
      "aria-pressed": state.envFormat === id ? "true" : "false",
      onclick: () => { state.envFormat = id; draw(); },
    }, label)));
    replace(shown, snippet(env[state.envFormat]));
  };
  draw();
  replace(box,
    h("div", { class: "controls" }, switcher),
    shown,
    h("p", { class: "note" }, "Or, on the router's machine, start Claude Code with them once the router answers; whatever follows goes to claude:"),
    snippet(env.launcher),
    h("p", { class: "note" }, `Base URL ${env.base_url}; this browser is ${env.viewer}. `,
      env.largest_context_window
        ? [h("code", null, "CLAUDE_CODE_MAX_CONTEXT_TOKENS"), " is the largest ", h("code", null, "context_window"), " declared on [[models]]."]
        : ["Declare ", h("code", null, "context_window"), " on a [[models]] entry to add ", h("code", null, "CLAUDE_CODE_MAX_CONTEXT_TOKENS"), " and the ", h("code", null, "modelSettings"), " fragment; the probe lists the windows backends report."]));
}

function probePanel(box) {
  const run = h("button", { type: "button", class: "primary" }, "Probe backends");
  run.addEventListener("click", async () => {
    run.disabled = true;
    replace(box, h("p", { class: "muted" }, "Probing every backend…"));
    try {
      state.lastProbe = await api("/api/probe", { method: "POST" });
      replace(box, probeContent(state.lastProbe));
    } catch (error) {
      if (!(error instanceof SignedOut)) replace(box, banner(error.message));
    } finally {
      run.disabled = false;
    }
  });
  return panel("Backend probe", run,
    h("p", { class: "note" }, "Acquires each credential and lists each backend's models from inside the running router, with its environment. ",
      "Use it when ", h("code", null, "anthroxy check"), " passes in a shell but the service fails."),
    box);
}

function probeContent(probe) {
  return [
    h("p", { class: "note" }, `Probed ${fmt.time(probe.at)}.`),
    probe.backends.map((backend) => {
      const models = backend.models;
      let modelLine;
      if (!models) modelLine = h("span", { class: "muted" }, "model list skipped: no credential");
      else if (models.skipped) modelLine = h("span", { class: "muted" }, `model list skipped: ${models.skipped}`);
      else if (models.error) modelLine = h("span", { class: "error-text" }, models.error);
      else modelLine = [statusBadge(models.status), ` in ${fmt.ms(models.latency_ms)}`, models.detail ? h("span", { class: "error-text" }, `: ${models.detail}`) : null];
      const listed = models && models.listed ? models.listed.map((m) => {
        const cell = h("td");
        const show = h("button", { type: "button", class: "small" }, "[[models]]");
        show.addEventListener("click", () => replace(cell, snippet(m.snippet)));
        cell.append(show);
        return h("tr", null,
          h("td", { class: "mono wrap-anywhere" }, m.id),
          h("td", { class: "num" }, m.context_length ? fmt.int(m.context_length) : "–"),
          h("td", { class: "mono" }, m.configured_as.length ? m.configured_as.join(", ") : h("span", { class: "muted" }, "not configured")),
          cell);
      }) : [];
      const sent = backend.request.headers;
      const received = models && models.headers ? models.headers : [];
      return h("div", null,
        h("h3", null, backend.name, " ", kindBadge(backend.kind), " ", h("span", { class: "muted mono" }, backend.url)),
        h("dl", { class: "facts" },
          fact("Credential", backend.credential.ok ? backend.credential.text : h("span", { class: "error-text" }, backend.credential.text)),
          fact("Route", backend.proxy ? ["through proxy ", h("code", null, backend.proxy)] : "direct"),
          fact(`GET ${backend.request.path}`, modelLine)),
        sent.length ? h("details", null, h("summary", null, `Request headers (${sent.length})`),
          h("p", { class: "note" }, "Every header the backend receives. Backend-forced values and the credential are masked."),
          table(["Header", "Value", "From"], sent.map((x) =>
            h("tr", null, h("td", { class: "mono" }, x.name), h("td", { class: "mono wrap-anywhere" }, x.value), h("td", null, kindBadge(x.source)))))) : null,
        received.length ? h("details", null, h("summary", null, `Response headers (${received.length})`),
          table(["Header", "Value"], received.map((x) =>
            h("tr", null, h("td", { class: "mono" }, x.name), h("td", { class: "mono wrap-anywhere" }, x.value))))) : null,
        listed.length ? table(["Upstream model", ["Context", "num"], "Configured as", "Snippet"], listed) : null);
    }),
  ];
}

// ---------------------------------------------------------------- start

state.token = loadToken();
if (state.token) renderShell();
else renderSignIn();
