"use strict";

// The Recordings tab: the body log listed, and one exchange read either as
// sections or as its files exactly as recorded. Loaded before app.js; it only
// defines functions, which use app.js's helpers when they run.

/// Requests this far apart are never one request tried again.
const RETRY_WINDOW_MS = 10 * 60 * 1000;
/// Past this many characters a recorded response is folded only for the view
/// that shows it, not for the summary above it.
const SUMMARY_FOLD_CHARS = 1024 * 1024;
/// Characters of a recorded file the raw view draws at most.
const SHOWN_CHARS = 2 * 1024 * 1024;
/// Messages after the last prompt up to this size start unfolded.
const OPEN_BYTES = 4 * 1024;
/// Earlier recordings of the same session a request is compared with, and how
/// many of them are taken for asking the same thing.
const COMPARED = 5;
const COMPARED_IN_TURN = 3;
/// Items holding the Find text that start unfolded, per section.
const UNFOLDED_MATCHES = 10;
/// Occurrences of the Find text marked in one text.
const MARKS = 200;
/// Label the router writes before images it moves out of a tool result for a
/// Chat Completions backend.
const ROUTER_LABEL = /^Images? from tool call \S+:$/;
/// How a recorded outcome that failed upstream begins.
const UPSTREAM_ERROR = "upstream_error:";
/// Why a recording has no end though nothing is writing it.
const CUT_OFF = "the router went down first";
/// What a row says of a request that asked for no stream; most ask for one.
const WHOLE = "whole response";

const PARTS = [["request", "Request"], ["response", "Response"], ["meta", "Meta"]];
const VIEWS = [["sections", "Sections"], ["raw", "Raw"]];
const REMINDER = /<system-reminder>([\s\S]*?)<\/system-reminder>/g;
/// How a reminder carrying a message the user sent mid-turn begins.
const QUEUED = "The user sent a new message while you were working:";
/// Text blocks Claude Code adds to a user message when the user stops a turn.
const INTERRUPTED = ["[Request interrupted by user]", "[Request interrupted by user for tool use]"];
/// How user text Claude Code writes itself begins, and what it is. Matched at
/// the start only, so the user's own words that mention one stay text. The
/// router has the same table and a test of its own holds the two together.
const NOTICES = [
  ["<local-command-caveat>", "command output"],
  ["<local-command-stdout>", "command output"],
  ["<local-command-stderr>", "command output"],
  ["<bash-stdout>", "shell output"],
  ["<bash-stderr>", "shell output"],
  ["<task-notification>", "task notification"],
  ["<ide_opened_file>", "ide context"],
  ["<ide_selection>", "ide context"],
  ["Stop hook feedback:", "hook feedback"],
  ["Goal check-in:", "goal check-in"],
  ["A session-scoped Stop hook is now active", "goal set"],
  ["This session is being continued from a previous conversation", "compaction summary"],
  ["Base directory for this skill:", "skill"],
  ["Another Claude session sent a message:", "agent message"],
  ["Continue from where you left off.", "continue"],
  ["[Your previous response had no visible output.", "continue"],
  ["[Image: original ", "image note"],
];
/// The notices that wake the model with nothing typed, which starts a turn of
/// its own: the prompt above one belongs to the turn before it.
const WAKING = [
  "task notification",
  "hook feedback",
  "goal check-in",
  "goal set",
  "agent message",
  "continue",
];
/// Input fields that say what a call did, in order of preference, and how
/// much of one is kept: the router names a call by the same.
const HINTS = [
  "description",
  "file_path",
  "notebook_path",
  "path",
  "pattern",
  "url",
  "query",
  "command",
  "skill",
];
const HINT_CHARS = 60;

const utf8 = new TextEncoder();

// ---------------------------------------------------------------- list

/// Returns the function that opens entry `name`, or closes the open one for
/// null.
function recordings(view, opened) {
  const filter = h("input", { type: "text", placeholder: "Filter by prompt, tool, session, model, backend, id, status, outcome", value: state.recordingsFilter });
  const list = h("div");
  const inspector = h("div", { class: "inspector" });
  const refresh = h("button", { type: "button" }, "Refresh");
  const removeAll = h("button", { type: "button", class: "danger", disabled: true }, "Delete all");
  let data = null;
  /// Groups of attempts drawn at most.
  let limit = state.recordingsList.shown;
  const rows = new Map();
  /// Members of the groups whose earlier attempts are drawn.
  const unfolded = new Set();
  /// The recording the router last refused to delete, as `{ name, message }`.
  let refused = null;
  /// The first row of every group drawn, in order.
  let leads = [];
  /// The entry last opened, marked in the list, and how far down the window
  /// its row was when it was opened; null when it was not opened from there.
  let last = opened;
  let place = null;
  /// Where the reader left the list for another tab, until it is drawn again.
  let resume = opened ? null : state.recordingsList.place;

  const shown = () => {
    const needle = state.recordingsFilter.trim().toLowerCase();
    return data.entries.filter((e) => matchesFilter(needle, e, [e.name, e.prompt, e.step, e.requested_model, e.model, e.upstream_model, e.backend, e.path,
      e.stream === false ? WHOLE : null, recordedLabel(e)[0], upstreamReason(e) && e.outcome, failureReason(e)]));
  };

  /// Entries newest first as groups of attempts: a request Claude Code sent
  /// again byte for byte within [`RETRY_WINDOW_MS`] follows the one it
  /// repeats, so the newest stands for the group. Another session's requests
  /// in between do not break a group, since sessions sharing the router
  /// interleave. An entry in `standing` starts a group of its own: its row is
  /// on screen and does not go to fold under a newer one.
  const groups = (entries, standing) => {
    const open = new Map();
    const out = [];
    for (const e of entries) {
      // Without a session there is nothing saying one client sent both, and
      // without a hash nothing saying both are the same request.
      if (!e.session || !e.request_sha256) {
        out.push([e]);
        continue;
      }
      const id = JSON.stringify([e.session, e.model, e.path, e.request_sha256]);
      const group = open.get(id);
      if (group && !standing.has(e.name) && Math.abs(new Date(group[group.length - 1].at) - new Date(e.at)) <= RETRY_WINDOW_MS) {
        group.push(e);
        continue;
      }
      const started = [e];
      open.set(id, started);
      out.push(started);
    }
    return out;
  };

  /// The newest attempt of a group, then the ones it repeats while unfolded.
  const groupRows = (group, previous, view) => {
    const [newest, ...repeats] = group;
    if (!repeats.length) return [row(newest, previous, view)];
    const open = unfolded.has(newest.name);
    const toggle = h("button", {
      type: "button",
      class: "link small",
      "aria-expanded": open ? "true" : "false",
      onclick: (event) => {
        event.stopPropagation();
        for (const e of group) {
          if (open) unfolded.delete(e.name);
          else unfolded.add(e.name);
        }
        draw(true);
      },
    }, open ? "hide attempts" : `${group.length} attempts`);
    return [row(newest, previous, view, repeats, toggle),
      ...(open ? repeats : []).map((e) => {
        const tr = row(e, newest.session, view);
        tr.classList.add("attempt");
        return tr;
      })];
  };

  /// Why the recording in the row above was not deleted, below its Delete: a
  /// narrow window shows only a part of the table's width.
  const refusal = (message) => h("tr", null, h("td", { colspan: 3 }),
    h("td", { colspan: 4, class: "error-text", role: "alert" }, `Not deleted: ${message}`));

  /// Groups drawn in order, each told the session of the row above it, so a
  /// run of rows in one session draws as one rail. Every group holds one
  /// session, so the run carries over from the group before.
  const rowsFor = (list, view) => {
    let previous = null;
    let day = null;
    return list.flatMap((group) => {
      const drawn = groupRows(group, previous, view)
        .flatMap((tr) => (tr.dataset.key === refused?.name ? [tr, refusal(refused.message)] : [tr]));
      previous = group[0].session;
      const at = dayLabel(group[0].at);
      if (at === day) return drawn;
      day = at;
      return [h("tr", { class: "daybar" }, h("td", { colspan: 7 }, at)), ...drawn];
    });
  };

  /// Narrows the list to a session from the row of entry `name`, which stays
  /// where it is in the window.
  const narrowTo = (session, name) => {
    const { top } = rows.get(name).getBoundingClientRect();
    filter.value = session;
    refilter(name);
    settle(name, top);
  };

  /// Scrolls the row of entry `name` to `top` in the window, or to its middle
  /// for null, clear of the sticky header and of the window's end.
  const settle = (name, top) => {
    const box = rows.get(name).getBoundingClientRect();
    const header = document.querySelector("header.top").getBoundingClientRect().bottom;
    const wanted = Math.max(header, Math.min(top ?? window.innerHeight / 2, window.innerHeight - box.height));
    window.scrollBy(0, box.top - wanted);
  };

  /// `repeats` are the earlier attempts a group's newest row stands for, and
  /// `toggle` what unfolds them.
  const row = (e, previous, view, repeats = [], toggle = null) => {
    const turn = view.get(e.name);
    const remove = h("button", { type: "button", class: "small quiet danger" }, "Delete");
    remove.addEventListener("click", async (event) => {
      event.stopPropagation();
      const called = `"${entryName(e)}", ${fmt.time(e.at)}`;
      if (!confirm(repeats.length
        ? `Delete the newest of ${repeats.length + 1} attempts at ${called}? The earlier ${repeats.length} stay.`
        : `Delete the recording ${called}?`)) return;
      const focused = tr.contains(document.activeElement);
      const names = [...rows.keys()];
      const at = names.indexOf(e.name);
      // What takes its place once it is gone, the nearest first.
      const near = [...repeats.map((repeat) => repeat.name), ...names.slice(at + 1), ...names.slice(0, at).reverse()];
      remove.disabled = true;
      refused = null;
      try {
        await api(`/api/recordings/${encodeURIComponent(e.name)}`, { method: "DELETE" });
      } catch (error) {
        if (error instanceof SignedOut) return;
        // A 404 is a recording that is gone already.
        if (error.status !== 404) {
          refused = { name: e.name, message: error.message };
          draw(true);
          if (focused) rows.get(e.name)?.querySelector("button.danger").focus({ preventScroll: true });
          return;
        }
      }
      // Taken out here as well: a read leaves in what the router no longer
      // lists.
      data.entries = data.entries.filter((other) => other.name !== e.name);
      data.total -= 1;
      draw(true);
      if (focused) rows.get(near.find((name) => rows.has(name)))?.focus({ preventScroll: true });
      await poll();
      if (opened === e.name) go("recordings");
    });
    const tr = openRow({
      class: `clickable ${e.name === last ? "selected" : ""}`,
      "data-key": e.name,
      "aria-current": e.name === last ? "true" : null,
      "aria-label": [recordedLabel(e)[0], e.status, e.requested_model, entryName(e), e.session ? `session ${sessionNumber(e.session)}` : null]
        .filter(Boolean).join(", "),
    }, () => go("recordings", e.name),
      h("td", railCell(e.session, previous),
        fmt.clock(e.at),
        h("div", { class: "sub" },
          e.session ? sessionMark(e.session, (session) => narrowTo(session, e.name)) : null,
          // Where the request sits in its turn, which the absolute time of a
          // row among rows of other sessions does not say.
          turn.starts || turn.offset === null ? null : [e.session ? " · " : null, `+${fmt.ms(turn.offset)}`])),
      // The session's rail runs down the cell before this one; this one
      // carries the turn, neutral because a turn classifies rather than
      // judges. The row that opens a turn carries none, so a run of railed
      // rows and the bare one they meet is one turn.
      h("td", { class: `prompt-cell${turn.starts ? "" : " rail turn-rail"}` },
        entryPrompt(e, turn.repeatsPrompt),
        // The toggle is on the facts line, not the prompt above it: that one
        // is clipped, which would hide it.
        h("div", { class: "sub entry-facts" }, entryFacts(e, toggle))),
      h("td", { class: "mono nowrap" }, modelCell(e), h("div", { class: "sub" }, e.backend || "")),
      h("td", null, statusBadge(e.status)),
      h("td", null, entryOutcome(e)),
      h("td", { class: "num" }, fmt.bytes(e.bytes)),
      h("td", null, remove));
    rows.set(e.name, tr);
    return tr;
  };

  /// What the list leaves out, as a sentence; empty when it holds everything.
  const unlisted = () => {
    const older = data.total - data.entries.length;
    return older > 0 ? `Only the newest ${fmt.int(data.entries.length)} recordings are listed and searched; ${fmt.int(older)} older ${older === 1 ? "one is" : "ones are"} not.` : "";
  };

  /// `hold` keeps every row drawn before on the page and on its own; without
  /// it the list is drawn afresh. The row of entry `name` is drawn whatever
  /// `limit` and folds say, with a page of rows from it on so that it can sit
  /// anywhere in the window.
  const draw = (hold, name = null) => {
    if (!data) return;
    rows.clear();
    removeAll.disabled = !data.total;
    if (!data.dir) {
      replace(list, banner(["Body recording is off. Set ", h("code", null, "logging.body_dir"), " or pass ", h("code", null, "--body-dir"), " to record each exchange."], "info"));
      return;
    }
    const needle = state.recordingsFilter.trim();
    const entries = shown();
    const turns = turnsOf(data.entries);
    const grouped = groups(entries, new Set(hold ? leads : []));
    if (hold && leads.length) {
      const end = leads[leads.length - 1];
      limit = Math.max(limit, grouped.findIndex((group) => group[0].name === end) + 1);
    }
    const holding = grouped.findIndex((group) => group.some((e) => e.name === name));
    if (holding >= 0) {
      limit = Math.max(limit, holding + LIST_PAGE);
      if (grouped[holding][0].name !== name) unfolded.add(name);
    }
    // One unfolded member unfolds the group, whichever attempt leads it now.
    for (const group of grouped) {
      if (group.some((e) => unfolded.has(e.name))) group.forEach((e) => unfolded.add(e.name));
    }
    const drawn = grouped.slice(0, limit);
    leads = drawn.map((group) => group[0].name);
    // A turn's rail leads down to the row that opened it. Where the next row
    // is of another turn, or there is none, it leads elsewhere, so the row
    // says itself which prompt it belongs to.
    const lines = drawn.flatMap((group) => (unfolded.has(group[0].name) ? group : [group[0]]));
    const view = new Map(lines.map((e, i) => {
      const turn = turns.get(e.name);
      const below = lines[i + 1];
      return [e.name, { ...turn, repeatsPrompt: turn.head === e.name || !below || turns.get(below.name).head !== turn.head }];
    }));
    state.recordingsList.shown = limit;
    const hidden = grouped.length - drawn.length;
    // The rows can be fewer than the recordings twice over, so both say so.
    const folded = entries.length - grouped.length;
    rerender(list,
      h("p", { class: "note" }, `${fmt.int(data.total)} recording(s) in `, h("code", null, data.dir), `, ${kept(data.retention)}. They hold whole conversations.`,
        data.total > data.entries.length ? ` The newest ${fmt.int(data.entries.length)} are listed.` : "",
        needle ? ` ${fmt.int(entries.length)} match(es) the filter.` : "",
        folded ? ` ${fmt.int(folded)} grouped under a later attempt.` : ""),
      table(["Time", "Sends", "Model", "Status", "Outcome", ["On disk", "num"], ""], rowsFor(drawn, view),
        { empty: needle ? `No recording matches. ${unlisted()}` : "No recording yet." }),
      // A group is one row with its attempts; both counts are in groups, so
      // "50 more" adds 50 rows.
      hidden
        ? h("p", { class: "note" }, h("button", {
          type: "button",
          class: "small",
          "data-key": "more",
          onclick: () => { limit += LIST_PAGE; draw(true); },
        }, `Show ${fmt.int(Math.min(LIST_PAGE, hidden))} more of ${fmt.int(hidden)} not shown`))
        : drawn.length && unlisted() ? h("p", { class: "note" }, unlisted()) : null);
  };

  /// Applies the filter as it now stands, from the top of the list, with the
  /// row of entry `name` among what is drawn.
  const refilter = (name = null) => {
    state.recordingsFilter = filter.value;
    limit = LIST_PAGE;
    draw(false, name);
  };

  /// The buttons that step from the open entry, newer and older.
  let steps = [];

  /// Points the steps at the entries beside the open one, in the list as
  /// filtered or in the whole list when the filter hides the open entry.
  /// Returns the open entry as listed, if it is.
  const aim = () => {
    const filtered = shown();
    const within = filtered.some((e) => e.name === opened);
    const entries = within ? filtered : data.entries;
    const at = entries.findIndex((e) => e.name === opened);
    // Both step through the list as filtered, which is what a reader who
    // left a filter on has to be told before a gap reads as a lost recording.
    const needle = within ? state.recordingsFilter.trim() : "";
    const point = (button, label, entry, none) => {
      replace(button, needle ? `${label} (filtered)` : label);
      button.disabled = !entry;
      button.title = [entry ? entryName(entry) : none, needle ? `within the filter "${needle}"` : null].filter(Boolean).join(" · ");
      button.onclick = () => go("recordings", entry.name);
    };
    point(steps[0], "Newer", at < 0 ? null : entries[at - 1], null);
    point(steps[1], "Older", at < 0 ? null : entries[at + 1], unlisted() || "No older recording");
    return entries[at];
  };

  // A box per opening, so an earlier opening still loading fills nothing shown.
  const open = (name) => {
    const from = opened;
    if (name && !from) place = rows.get(name)?.getBoundingClientRect().top ?? null;
    opened = name;
    // The inspector needs the width the list is using, and a conversation
    // drawn above the list used to push it off the page entirely.
    listPanel.hidden = Boolean(opened);
    if (!opened || !data) {
      replace(inspector);
      box = null;
      if (from && !opened) back();
      return;
    }
    last = opened;
    // The box is kept while the same recording stays open: a recording still
    // being written is re-read every second, and a fresh box would leave
    // `inspect` nothing to carry the reader's place over from.
    if (!box || boxFor !== opened) {
      box = h("div");
      boxFor = opened;
      replace(inspector, box);
    }
    steps = [0, 1].map(() => h("button", { type: "button", class: "small" }));
    const entry = aim();
    inspect(box, opened, entry ? entry.files : null, steps, data.entries);
  };

  /// Shows the list again at the entry last open, as far down the window as
  /// the row the reader left it by, then reads what was recorded meanwhile,
  /// which moves nothing: the row has the focus.
  const back = () => {
    draw(true, last);
    if (rows.has(last)) {
      settle(last, place);
      rows.get(last).focus({ preventScroll: true });
    } else {
      window.scrollTo(0, 0);
    }
    poll();
  };

  let box = null;

  let boxFor = null;

  /// Whether rows are being read, which new ones then neither move nor fold.
  /// At the top of the page the reader watches rows arrive, unless one there
  /// has the focus.
  const held = () => Boolean(opened) || window.scrollY > 0 || rows.has(focusPlace(list)?.key);

  /// Reads the list. The router lists the newest only, so under rows being
  /// read the entries at hand that are older than its last stay listed, as many
  /// as it says there still are: the oldest are the first its retention deletes.
  const read = async () => {
    const fresh = await api("/api/recordings");
    const older = fresh.total - fresh.entries.length;
    if (data && older > 0 && held()) {
      const end = fresh.entries[fresh.entries.length - 1].name;
      fresh.entries.push(...data.entries.filter((e) => e.name < end).slice(0, older));
    }
    data = fresh;
  };

  let drawn = null;
  const load = async () => {
    await read();
    // An answer that lands after the reader left the tab scrolls nothing.
    if (!list.isConnected) return;
    // A redraw rebuilds the rows and reads the open recording's files again,
    // so a poll that found nothing new leaves the page alone.
    // The router's start is part of it: what was in progress before is not.
    const signature = JSON.stringify([state.status?.started_at, data]);
    if (signature === drawn) return;
    drawn = signature;
    // Numbered before the filter leaves any out, so it can name them all.
    for (const e of data.entries) if (e.session) sessionNumber(e.session);
    const focused = rows.get(focusPlace(list)?.key);
    // `rerender` holds nothing at the top of the page.
    const spot = focused && window.scrollY === 0
      ? { marks: [{ node: focused, within: null, top: focused.getBoundingClientRect().top, find: placeSelector(focused) }], y: 0 }
      : null;
    draw(held(), resume?.key);
    holdPlace(spot);
    resumePlace(list, resume);
    resume = null;
    // What the open recording shows is read from the entry as it now stands.
    if (opened) open(opened);
  };

  let typing = null;
  filter.addEventListener("input", () => {
    clearTimeout(typing);
    typing = setTimeout(refilter, 150);
  });
  refresh.addEventListener("click", () => poll());
  removeAll.addEventListener("click", async () => {
    const filtered = state.recordingsFilter.trim() ? `, not only the ${fmt.int(shown().length)} matching the filter` : "";
    if (!confirm(`Delete all ${fmt.int(data.total)} recording(s)${filtered}? Recordings still being written go too. This cannot be undone.`)) return;
    removeAll.disabled = true;
    try {
      const result = await api("/api/recordings", { method: "DELETE" });
      // Closed first: the open recording is one of the deleted ones, and a
      // reload would otherwise open it again to say it is not there.
      open(null);
      history.replaceState(null, "", "#recordings");
      state.arg = null;
      await load();
      replace(inspector, banner(`Deleted ${result.removed} recording(s).`, "info"));
    } catch (error) {
      if (!(error instanceof SignedOut)) replace(inspector, banner(error.message));
    } finally {
      removeAll.disabled = !data.total;
    }
  });

  const listPanel = panel("Recordings", [refresh, removeAll], h("div", { class: "controls" }, clearable(filter)), list);
  view.append(inspector, listPanel);
  keepPlace(list, state.recordingsList);
  /// Whether the open recording is one the router is still writing, which is
  /// what makes it worth re-reading.
  const openIsRunning = () => {
    const entry = opened && data ? data.entries.find((e) => e.name === opened) : null;
    return Boolean(entry) && beingWritten(entry);
  };
  /// Reads the list for the steps alone; false when there is nothing to show
  /// for it.
  const reread = async () => {
    try {
      await read();
    } catch {
      return false;
    }
    if (!opened) return false;
    aim();
    return true;
  };
  const poll = polled(list, load);
  poll();
  // Only while the list is what is on screen: re-reading it under a finished
  // recording would fetch that recording's files again for nothing. The
  // newest one waits for a newer to step to, which takes the list alone.
  every(5000, () => {
    if (!opened) poll();
    else if (steps.length && steps[0].disabled && !openIsRunning()) reread();
  });
  // A stream grows under the reader, so the one case worth re-reading is an
  // open recording still being written. Only its summary and body are drawn
  // again; the full redraw waits for the end, where it settles the result and
  // the sizes for good.
  let followed = null;
  every(1000, async () => {
    if (!openIsRunning()) {
      // The router that wrote it went down, which no reading of the list says.
      if (opened && followed === opened) poll();
      followed = null;
      return;
    }
    followed = opened;
    if (!await reread()) return;
    if (openIsRunning()) await live?.refresh(data.entries.find((e) => e.name === opened).files);
    else poll();
  });
  return open;
}

/// Whether the router is still writing a recording. One that began before the
/// router did and has no end gets none: the router it ran in went down.
function beingWritten(m) {
  return !m.outcome && !m.unreadable
    && !(state.status && new Date(m.at || m.received_at) < new Date(state.status.started_at));
}

/// How a recording ended: a relay that finished still failed the request when
/// the status did. The list and the open recording read it the same way.
function recordedOutcome(m) {
  return badge(...recordedLabel(m));
}

/// The badge's wording, which the filter matches as well, and its kind.
function recordedLabel(m) {
  if (m.unreadable) return ["unreadable", "warn"];
  if (!m.outcome) return beingWritten(m) ? ["in progress", "info"] : ["cut off", "err"];
  if (m.outcome.startsWith(UPSTREAM_ERROR)) return ["error", "err"];
  if (m.outcome === "client_disconnected") return ["client left", "warn"];
  if (m.status >= 400) return ["error", "err"];
  if (m.outcome === "complete") return ["complete", "ok"];
  return [m.outcome, "err"];
}

/// The badge, plus the reason for a failure on one line, as Requests draws it;
/// the open recording has it in full.
function entryOutcome(e) {
  const reason = failureReason(e);
  return [recordedOutcome(e), reason ? h("div", { class: "sub one-line", title: reason }, briefError(reason)) : null];
}

/// Why the upstream failed, for a recording that ended so.
function upstreamReason(m) {
  return m.outcome?.startsWith(UPSTREAM_ERROR) ? m.outcome.slice(UPSTREAM_ERROR.length).trim() : null;
}

/// Why the exchange failed, where its recording says; null otherwise.
function failureReason(m) {
  if (!m.outcome) return m.unreadable || beingWritten(m) ? null : CUT_OFF;
  return upstreamReason(m) || m.error || null;
}

/// What the entry sends: the prompt for the request that opens a turn, what
/// it answers instead for every request after it. `repeatsPrompt` is set on
/// the rows that have to name the turn's prompt again: the row that opens
/// the turn, and any row with another turn's under it.
function entryPrompt(e, repeatsPrompt) {
  if (e.step) {
    return [h("div", { class: "mono" }, e.step),
      repeatsPrompt && e.prompt ? h("div", { class: "sub one-line", title: e.prompt }, e.prompt) : null];
  }
  if (e.prompt) return h("div", { class: "clamp" }, e.prompt);
  return h("span", { class: "muted" }, e.messages === null ? e.request_id : "no prompt of its own");
}

/// What to call a recording in one line away from the list: what it sends,
/// else the prompt of its turn, else its id.
function entryName(e) {
  return e.step || e.prompt || e.request_id;
}

/// Which turn each entry belongs to: `{ starts, head, offset }` by entry
/// name, where `starts` marks the request that opens the turn, `head` names
/// the turn's oldest entry at hand and `offset` is the time since the turn
/// opened, null when the request that opened it is not among `entries`.
///
/// A turn opens with a request that carries its own prompt, or with one
/// Claude Code sent after waking the model with nothing typed. Every request
/// that answers tool calls while the prompt stays the same carries the turn
/// on, whatever else its session sent in between: a title or a sub-agent has
/// a prompt of its own. `answers` is the router's, not read back out of what
/// the row says.
function turnsOf(entries) {
  const turns = new Map();
  const open = new Map();
  // The list is newest first; a turn is read the way it happened.
  for (let i = entries.length - 1; i >= 0; i--) {
    const e = entries[i];
    const key = JSON.stringify([e.session || `entry:${e.name}`, e.prompt]);
    const at = new Date(e.at).getTime();
    const held = open.get(key);
    const carries = Boolean(held) && e.answers;
    // A step that answers nothing at hand belongs to a turn that opened
    // earlier; without a step the request carries its prompt itself.
    const starts = !carries && !(e.answers && e.step);
    const turn = carries ? held : { at: starts ? at : null, head: e.name };
    if (!carries) open.set(key, turn);
    turns.set(e.name, { starts, head: turn.head, offset: turn.at === null ? null : at - turn.at });
  }
  return turns;
}

/// Message count and what sets a request apart under an entry's prompt, with
/// the `toggle` of its attempts. The session is not among them: the row's
/// rail carries it.
function entryFacts(e, toggle) {
  const facts = [];
  if (e.messages !== null) facts.push(`${fmt.int(e.messages)} message${e.messages === 1 ? "" : "s"}`);
  if (e.stream === false) facts.push(WHOLE);
  if (e.path && !/^\/v1\/(messages|chat\/completions)(\?|$)/.test(e.path)) facts.push(h("span", { class: "mono" }, e.path));
  if (toggle) facts.push(toggle);
  return facts.flatMap((fact, i) => (i ? [" · ", fact] : [fact]));
}

// ---------------------------------------------------------------- inspector

/// `files` are the entry's files as listed; without them every known name is
/// tried. `steps` are the buttons to the entries beside this one;
/// `listed` is the whole list, where earlier requests of the session are found.
/// The open recording and how to read it again, while it is one the router
/// is still writing. Null whenever nothing is open or the open one is done.
let live = null;

async function inspect(target, name, files, steps, listed) {
  // What was read out of the request stands when the recording is opened again
  // at its end: a comparison takes as many files as it reads.
  const parsed = live?.name === name ? live.parsed : {};
  delete parsed.response;
  live = null;
  // Find text belongs to the recording it was typed in: carried into another
  // one it hides everything and reads as a recording with nothing in it.
  if (state.inspected !== name) {
    state.requestFind = "";
    state.inspected = name;
  }
  await guarded(target, async () => {
    const [meta, request, response] = await Promise.all([
      recordedFile(name, "meta.json"),
      recordedFile(name, "request.json"),
      recordedResponse(name, files),
    ]);
    const close = h("button", { type: "button", class: "small", onclick: () => go("recordings") }, "Back to the list");
    if (!meta && !request && !response) {
      replace(target, panel(`Recording ${name}`, [close],
        banner("There is no such recording: it was deleted, pruned after its retention, or recorded by another router.", "info")));
      return;
    }
    const exchange = {
      name,
      files: { meta, request, response },
      meta: meta ? parseJson(meta.text) : null,
      parsed,
    };
    if (exchange.meta instanceof Error) exchange.meta = null;
    // The body is read only when there is no path to go by: parsing a large
    // `request.json` is what the Request view is for.
    const recorded = exchange.meta && exchange.meta.path;
    exchange.dialect = recorded
      ? dialectOf(recorded)
      : dialectOf(null, request ? parseJson(request.text) : null);
    const session = exchange.meta && exchange.meta.session;
    const before = session ? listed.filter((e) => e.session === session && e.name < name) : [];
    exchange.earlier = comparable(exchange.meta, before);
    exchange.otherFormat = before.filter((e) => e.path && dialectOf(e.path) !== exchange.dialect).length;

    const body = h("div", { "data-key": "reading" });
    const facts = h("div");
    const drawFacts = () => rerender(facts, summaryFacts(exchange, drawFacts));
    const read = () => (state.recordingView === "raw"
      ? rawView(exchange, exchange.files[state.recordingPart])
      : sectionsView(exchange, state.recordingPart));
    // The summary after the body: a big response is folded for the view that
    // shows it, and the tokens it then knows belong up there.
    const draw = () => {
      replace(body, read());
      drawFacts();
    };
    // The buttons stay and only say which is pressed, so the focus stays too.
    const segmented = (label, key, options) => {
      const press = () => buttons.forEach((button, i) => button.setAttribute("aria-pressed", String(options[i][0] === state[key])));
      const buttons = options.map(([id, text]) => h("button", { type: "button", onclick: () => { state[key] = id; press(); draw(); } }, text));
      press();
      return h("span", { class: "segmented", role: "group", "aria-label": label }, buttons);
    };
    const title = exchange.meta ? exchange.meta.request_id : name;
    // Whole before it is handed over: `rerender` puts back what the reader
    // had open and where they were, which an empty body has no room for.
    draw();
    const whole = panel(`Recording ${title}`, [steps, close],
      facts,
      h("div", { class: "controls" }, segmented("File", "recordingPart", PARTS), segmented("View", "recordingView", VIEWS)),
      body);
    const heading = whole.querySelector("h2");
    heading.tabIndex = -1;
    const opening = !target.querySelector("h2");
    rerender(target, whole);
    // Only the response of a recording still being written grows, so only what
    // shows it is drawn again.
    live = {
      name,
      parsed: exchange.parsed,
      // `files` are its files now: a response has none before its headers.
      refresh: async (files) => {
        const grown = await recordedResponse(name, files);
        if (!grown || grown.text === exchange.files.response?.text) return;
        exchange.files.response = grown;
        delete exchange.parsed.response;
        if (state.recordingPart === "response") rerender(body, read());
        drawFacts();
      },
    };
    // Only on opening: doing it on every re-read would pull the page about.
    if (opening) {
      target.scrollIntoView({ block: "start" });
      heading.focus({ preventScroll: true });
    }
  });
}

/// The request format an upstream path speaks.
/// Which wire format the recorded files are in. `meta.json` names the path
/// the router sent; without it the body says, since a Chat Completions
/// request is the only one carrying `messages[].tool_calls` or a `tools[]`
/// whose entries wrap a `function`. Guessing wrong reads an `openai`
/// recording as Anthropic and drops every tool call from the view.
function dialectOf(path, body) {
  if (path) return String(path).startsWith("/v1/chat/completions") ? "openai" : "anthropic";
  const openai = body && typeof body === "object"
    && ((Array.isArray(body.tools) && body.tools.some((t) => t && t.function))
      || (Array.isArray(body.messages) && body.messages.some((m) => m && (m.tool_calls || m.role === "tool"))));
  return openai ? "openai" : "anthropic";
}

const RESPONSE_FILES = ["response.json", "response.sse", "response.bin"];

/// The entry's response, or null. `files` are the ones listed for it; without
/// them every name is tried.
async function recordedResponse(name, files) {
  for (const file of (files || RESPONSE_FILES).filter((file) => file.startsWith("response."))) {
    const found = await recordedFile(name, file);
    if (found) return found;
  }
  return null;
}

/// A recorded file as `{ name, text }`, or null when the entry has none.
async function recordedFile(name, file) {
  try {
    const res = await api(`/api/recordings/${encodeURIComponent(name)}/${encodeURIComponent(file)}`, { raw: true });
    // The bytes as recorded: a `response.bin` is not UTF-8, and decoding it
    // for display grows every byte the decoder cannot read into U+FFFD.
    const bytes = await res.arrayBuffer();
    return { name: file, text: new TextDecoder().decode(bytes), bytes: bytes.byteLength };
  } catch (error) {
    if (error.status === 404) return null;
    throw error;
  }
}

function parseJson(text) {
  try {
    return JSON.parse(text);
  } catch (error) {
    return error;
  }
}

/// Parses once per exchange; a parse failure is kept as the Error it threw.
function parsedOnce(exchange, key, parse) {
  if (!(key in exchange.parsed)) {
    try {
      exchange.parsed[key] = parse();
    } catch (error) {
      exchange.parsed[key] = error;
    }
  }
  return exchange.parsed[key];
}

function summaryFacts(exchange, redraw) {
  const m = exchange.meta;
  if (!m) return banner(`Recording ${exchange.name} has no readable meta.json.`, "info");
  const route = [m.requested_model];
  if (m.model && m.model !== m.requested_model) route.push(`→ ${m.model}`);
  if (m.upstream_model && m.upstream_model !== m.model) route.push(`→ ${m.upstream_model}`);
  // Folding a recorded stream costs a JSON.parse per event, too much to pay
  // for one line of a summary; a big one is folded for the view that reads
  // it, and the tokens wait for that. Once folded it stays folded.
  const file = exchange.files.response;
  const foldable = file && file.name !== "response.bin";
  const heavy = foldable
    && file.text.length > SUMMARY_FOLD_CHARS
    && !("response" in exchange.parsed);
  const response = foldable && !heavy ? parsedOnce(exchange, "response", () => foldResponse(file, exchange.dialect)) : null;
  const usage = response && !(response instanceof Error) && response.usage ? usageText(response.usage) : null;
  return h("dl", { class: "facts", "data-key": "facts" },
    fact("Request", `${m.method} ${m.path}${m.stream ? " (stream)" : ""}, ${fmt.time(m.received_at)}`),
    // The line the list draws this recording by, so what a reader clicked is
    // the first thing the panel says.
    m.step ? fact("Sends", h("span", { class: "mono" }, m.step)) : null,
    fact("Prompt", m.prompt
      ? h("div", { class: "clamp" }, m.prompt)
      : h("span", { class: "muted" }, m.step ? "none: the model was woken with nothing typed" : "none")),
    m.session ? fact("Session", sessionFact(m.session)) : null,
    fact("Route", [h("span", { class: "mono" }, route.join(" ")), ` on ${m.backend}`]),
    fact("Result", [statusBadge(m.status), " ", recordedOutcome(m), m.outcome && m.outcome !== "complete" ? ` ${m.outcome}` : "",
      m.outcome || beingWritten(m) ? "" : ` ${CUT_OFF}`,
      m.attempts > 1 ? `, ${m.attempts} attempts` : "",
      m.latency_ms !== undefined ? `, headers ${fmt.ms(m.latency_ms)}` : "",
      m.duration_ms !== undefined ? `, total ${fmt.ms(m.duration_ms)}` : ""]),
    fact("Size", `request ${fmt.bytes(exchange.files.request ? exchange.files.request.bytes : null)}, response ${fmt.bytes(m.response_bytes)}`),
    usage ? fact("Tokens", usage) : null,
    usage ? cacheFact(response.usage) : null,
    // Its lines stand before their counts do, so that these move nothing.
    usage || heavy || !beingWritten(m) ? null : [
      fact("Tokens", h("span", { class: "muted" }, "not reported yet")),
      fact("Prompt cache", h("span", { class: "muted" }, "not reported yet"))],
    heavy ? fact("Tokens", countTokens(exchange, redraw)) : null);
}

/// Folding a recorded stream costs a JSON.parse per event. Past
/// [`SUMMARY_FOLD_CHARS`] a reader asks for it rather than paying for it on
/// the way to something else.
function countTokens(exchange, redraw) {
  return askFirst(`${fmt.bytes(exchange.files.response.bytes)} of events to fold.`, "Count tokens", () => {
    parsedOnce(exchange, "response", () => foldResponse(exchange.files.response, exchange.dialect));
    redraw();
  });
}

/// What something costs, and the button that pays it: a reader asks for the
/// work rather than meeting it on the way past.
function askFirst(cost, label, run) {
  const button = h("button", { type: "button", class: "small", onclick: run }, label);
  return [h("span", { class: "muted" }, `${cost} `), button];
}

function rawView(exchange, file) {
  if (!file) return missingFile(exchange);
  const text = file.name.endsWith(".json") ? prettyJson(file.text) : file.text;
  // Cut by characters, said in characters: one byte count for the file is
  // enough, and a multibyte file would make two of them disagree.
  const cut = text.length > SHOWN_CHARS;
  return [
    h("p", { class: "note" }, h("code", null, file.name), `, ${fmt.bytes(file.bytes)}, `,
      text === file.text ? "exactly as recorded." : "every value as recorded; only the line breaks and spaces between them are the console's."),
    cut ? banner(`Showing the first ${fmt.int(SHOWN_CHARS)} of ${fmt.int(text.length)} characters.`, "info") : null,
    capPre(cut ? text.slice(0, SHOWN_CHARS) : text, ""),
  ];
}

function missingFile(exchange) {
  if (state.recordingPart === "response") {
    if (exchange.meta && !exchange.meta.outcome) {
      return banner(beingWritten(exchange.meta)
        ? "The backend has answered nothing yet: the exchange is in flight."
        : `No response was recorded: ${CUT_OFF}.`, "info");
    }
    return banner("No response was recorded: the client left before the headers, or the file was pruned.", "info");
  }
  return banner(`Recording ${exchange.name} has no ${state.recordingPart} file: it was deleted, pruned after its retention, or never written.`, "info");
}

function sectionsView(exchange, part) {
  const file = exchange.files[part];
  if (!file) return missingFile(exchange);
  if (part === "request") return requestView(exchange);
  if (part === "response") return responseView(exchange);
  return metaView(exchange);
}

// ---------------------------------------------------------------- request

function requestView(exchange) {
  const doc = parsedOnce(exchange, "request", () => readRequest(JSON.parse(exchange.files.request.text), exchange.dialect));
  if (doc instanceof Error) return banner(`request.json does not read as a request (${doc.message}); Raw shows it as recorded.`, "info");

  const prompt = parsedOnce(exchange, "prompt", () => lastPrompt(doc.messages));
  const sum = (items) => items.reduce((total, item) => total + item.bytes, 0);
  const matching = (items, needle) => (needle ? items.filter((item) => item.find.includes(needle)) : items);
  const sections = [
    // `filters: false`: Find reaches inside both of these, but their items
    // are counted under Messages, so they show their own count instead of a
    // second tally of the same hits.
    // Counted in items like every other section: a message index here read
    // as a count of prompts.
    { id: "prompt", label: "Turn", count: prompt ? doc.messages.length - prompt.position : "none", items: prompt ? doc.messages.slice(prompt.position) : [], filters: false, render: (ctx) => promptSection(exchange, doc, prompt, ctx) },
    // Second, not last: where this request stops repeating the one before it
    // is what decides whether the backend read the prompt from its cache.
    { id: "compare", label: "Cache prefix", count: "", items: [], sized: false, filters: false, render: (ctx) => compareSection(exchange, doc, ctx) },
    { id: "messages", label: "Messages", count: doc.messages.length, items: doc.messages, render: (ctx) => messagesSection(doc, matching(doc.messages, ctx.needle), ctx) },
    { id: "system", label: "System", count: doc.system.length, items: doc.system, render: (ctx) => systemSection(doc, matching(doc.system, ctx.needle), ctx) },
    { id: "tools", label: "Tools", count: doc.tools.length, items: doc.tools, render: (ctx) => toolsSection(doc, matching(doc.tools, ctx.needle), ctx) },
    { id: "params", label: "Parameters", count: doc.params.length, items: doc.params, render: (ctx) => paramsSection(matching(doc.params, ctx.needle), ctx) },
  ];
  const total = sum(doc.messages) + sum(doc.system) + sum(doc.tools) + sum(doc.params) || 1;
  const find = h("input", { type: "text", placeholder: "Find in this request", "aria-label": "Find in the request", value: state.requestFind });
  const found = h("span", { class: "muted" });

  const content = h("div", { class: "section-body" });
  const links = toolLinks(doc);
  // The buttons stay and only their count and state change, so the focus
  // stays too.
  const tabs = sections.map((s) => {
    const fill = h("span");
    fill.style.width = `${Math.min(100, (sum(s.items) / total) * 100)}%`;
    const count = h("span", { class: "count" });
    const button = h("button", { type: "button", onclick: () => show(s.id) },
      h("span", { class: "label" }, s.label),
      count,
      s.sized === false ? null : [h("span", { class: "size" }, fmt.bytes(sum(s.items))), h("span", { class: "bar" }, fill)]);
    return { section: s, button, count };
  });
  const show = (id, whole = false) => {
    state.requestSection = id;
    state.requestWhole = whole;
    const needle = lowered(state.requestFind.trim());
    const ctx = {
      ...links,
      needle,
      whole,
      reveal,
      inPlace: (index) => {
        show("messages", true);
        reveal(index, ".item-body mark");
      },
      openMessages: () => show("messages"),
    };
    replace(found, needle
      ? `${sections.reduce((n, s) => n + (s.filters === false ? 0 : matching(s.items, needle).length), 0)} matching item(s)`
      : "");
    for (const { section, button, count } of tabs) {
      const hits = needle && section.filters !== false ? matching(section.items, needle).length : null;
      count.textContent = hits === null ? String(section.count) : `${hits} found`;
      button.classList.toggle("empty", hits === 0);
      button.setAttribute("aria-current", String(section.id === id));
    }
    replace(content, sections.find((s) => s.id === id).render(ctx));
  };
  /// Opens message `index` and goes to it, or to the block in it that
  /// `selector` names.
  const reveal = (index, selector) => {
    const shownMessage = () => content.querySelector(`[data-message="${index}"]`);
    if (!shownMessage()) show("messages", true);
    const message = shownMessage();
    if (!message) return;
    message.open = true;
    // The browser says so only after this runs, and what the body holds has
    // to be there to be gone to.
    message.dispatchEvent(new Event("toggle"));
    const target = (selector && message.querySelector(selector)) || message;
    // The start of a message or a block, and what Find found with the lines
    // around it.
    target.scrollIntoView({ block: target.matches("mark") ? "center" : "start", behavior: "smooth" });
    // The way back from a block, and the message's own line otherwise.
    (target.querySelector("summary, button") || message.querySelector("summary")).focus({ preventScroll: true });
    target.classList.add("flash");
    setTimeout(() => target.classList.remove("flash"), 1500);
  };
  let typing = null;
  find.addEventListener("input", () => {
    // At once, for a redraw that comes before the pause.
    state.requestFind = find.value;
    clearTimeout(typing);
    typing = setTimeout(() => show(state.requestSection), 150);
  });
  // A request that answers tool calls has no turn to show, so it opens on
  // what it carries rather than on a section that would say only that.
  const wanted = !prompt && state.requestSection === "prompt" ? "messages" : state.requestSection;
  show(sections.some((s) => s.id === wanted) ? wanted : "prompt", state.requestWhole);
  return [h("div", { class: "controls" }, find, found), h("div", { class: "inspect" },
    h("nav", { class: "section-nav", "aria-label": "Request sections" }, tabs.map(({ button }) => button)), content)];
}

/// A Messages or Chat Completions body as parameters, system blocks, tools
/// and messages. Messages keep their index in the body's `messages`. Each
/// item carries its size and the lowercased text Find searches.
function readRequest(body, dialect) {
  if (!body || typeof body !== "object" || Array.isArray(body)) throw new Error("not a JSON object");
  const sectioned = new Set(["system", "tools", "messages"]);
  const params = Object.entries(body)
    .filter(([key]) => !sectioned.has(key))
    .map(([key, value]) => {
      const item = indexed({ key, value }, { [key]: value });
      item.find = `${lowered(key)}\n${item.find}`;
      return item;
    });
  // A message or a tool the client sent as null is still an entry of the
  // list; read as `{}` it shows as the empty thing it is, and the rest of
  // the document still reads.
  const object = (value) => (value && typeof value === "object" && !Array.isArray(value) ? value : {});
  const messages = (Array.isArray(body.messages) ? body.messages : []).map(object);
  const tools = (Array.isArray(body.tools) ? body.tools : []).map(object);
  if (dialect === "openai") {
    // Chat Completions carries the system text as leading system messages.
    let lead = 0;
    while (lead < messages.length && messages[lead].role === "system") lead++;
    return {
      params,
      system: messages.slice(0, lead).map((m, i) => indexed({ label: `messages[${i}]`, blocks: openaiContent(m.content) }, m)),
      tools: tools.map((t) => {
        const fn = t.function || {};
        return indexed({ name: fn.name || t.type || "?", description: fn.description || "", schema: fn.parameters, extra: omit(t, ["type", "function"]) }, t);
      }),
      messages: messages.slice(lead).map((m, i) => indexed({ index: lead + i, role: m.role, blocks: markNotices(m.role, openaiMessage(m)) }, m)),
    };
  }
  const system = typeof body.system === "string" ? [{ type: "text", text: body.system }] : Array.isArray(body.system) ? body.system : [];
  return {
    params,
    system: system.map((b, i) => indexed({ label: `system[${i}]`, blocks: [anthropicBlock(b)] }, b)),
    tools: tools.map((t) => indexed({ name: t.name || t.type || "?", description: t.description || "", schema: t.input_schema, extra: omit(t, ["name", "description", "input_schema"]) }, t)),
    messages: messages.map((m, i) => indexed({ index: i, role: m.role, blocks: markNotices(m.role, anthropicContent(m.content)) }, m)),
  };
}

function indexed(item, source) {
  item.source = source;
  item.bytes = byteSize(source);
  item.find = findText(source);
  return item;
}

/// Every string or scalar value under `value`, lowercased. Keys are left out,
/// since the same few ("type", "text") are in every item, and so are encoded
/// payloads (`data`, `signature`).
function findText(value) {
  const parts = [];
  const walk = (v) => {
    if (typeof v === "string") parts.push(v);
    else if (typeof v === "number" || typeof v === "boolean") parts.push(String(v));
    else if (Array.isArray(v)) v.forEach(walk);
    else if (v && typeof v === "object") {
      for (const [key, inner] of Object.entries(v)) {
        if (key !== "data" && key !== "signature") walk(inner);
      }
    }
  };
  walk(value);
  return lowered(parts.join("\n"));
}

/// `text` in lower case with every character where it was, so a place in one
/// is the place in the other: "İ" is the one character that lowercases to two.
function lowered(text) {
  return text.replaceAll("İ", "I").toLowerCase();
}

function omit(object, keys) {
  const rest = Object.fromEntries(Object.entries(object).filter(([key]) => !keys.includes(key)));
  return Object.keys(rest).length ? rest : null;
}

function anthropicContent(content) {
  if (typeof content === "string") return [{ kind: "text", text: content }];
  return Array.isArray(content) ? content.map(anthropicBlock) : [];
}

function anthropicBlock(b) {
  if (typeof b === "string") return { kind: "text", text: b };
  const cache = Boolean(b && b.cache_control);
  switch (b && b.type) {
    case "text": return { kind: "text", text: String(b.text ?? ""), cache };
    case "thinking": return { kind: "thinking", text: String(b.thinking ?? ""), cache };
    case "redacted_thinking": return { kind: "redacted_thinking", cache };
    case "tool_use":
    case "server_tool_use":
    case "mcp_tool_use":
      return { kind: "tool_use", id: b.id, name: b.name, input: b.input, cache };
    case "tool_result":
    case "mcp_tool_result":
      return { kind: "tool_result", id: b.tool_use_id, isError: Boolean(b.is_error), content: anthropicContent(b.content), cache };
    case "image": return { kind: "image", source: b.source, cache };
    case "document": return { kind: "document", title: b.title, source: b.source, cache };
    default: return { kind: "other", type: String((b && b.type) || typeof b), raw: b, cache };
  }
}

function openaiContent(content) {
  if (typeof content === "string") return [{ kind: "text", text: content }];
  if (!Array.isArray(content)) return [];
  const images = content.some((part) => part && part.type === "image_url");
  return content.map((part) => {
    if (part && part.type === "text") {
      const text = String(part.text ?? "");
      return images && ROUTER_LABEL.test(text) ? { kind: "router_label", text } : { kind: "text", text };
    }
    if (part && part.type === "image_url") return { kind: "image", url: part.image_url && part.image_url.url };
    return { kind: "other", type: String((part && part.type) || typeof part), raw: part };
  });
}

function openaiMessage(m) {
  const blocks = [];
  const reasoning = m.reasoning_content || m.reasoning;
  if (reasoning) blocks.push({ kind: "thinking", text: String(reasoning) });
  if (m.role === "tool") {
    blocks.push({ kind: "tool_result", id: m.tool_call_id, isError: false, content: openaiContent(m.content) });
    return blocks;
  }
  blocks.push(...openaiContent(m.content));
  for (const call of m.tool_calls || []) blocks.push(openaiCall(call));
  return blocks;
}

function openaiCall(call) {
  const fn = call.function || {};
  const input = parseJson(fn.arguments ?? "");
  return { kind: "tool_use", id: call.id, name: fn.name, input: input instanceof Error ? fn.arguments : input };
}

/// The user's last prompt as `{ position, text, queued }`: `position` in
/// `messages` of the last user message with text the user typed beside system
/// reminders and Claude Code's notices, or with a reminder through which
/// Claude Code delivers a message the user sent while the model was working
/// (`queued`); null when there is neither.
function lastPrompt(messages) {
  for (let position = messages.length - 1; position >= 0; position--) {
    if (messages[position].role !== "user") continue;
    let text = "";
    let queued = false;
    const { segments, wakes } = userSegments(messages[position].blocks);
    for (const segment of segments) {
      if (segment.reminder === undefined) {
        if (!segment.typed) continue;
        if (queued) text = "";
        queued = false;
        text += `${segment.typed}\n\n`;
      } else if (segment.reminder.startsWith(QUEUED) && segment.reminder.slice(QUEUED.length).trim()) {
        text = segment.reminder.slice(QUEUED.length).trim();
        queued = true;
      }
    }
    if (text.trim()) return { position, text: text.trim(), queued };
    // A notice that woke the model with nothing typed starts a turn of its
    // own, unless it rides along with tool results the running turn asked
    // for. The prompt above it belongs to the turn before this one.
    if (wakes && !messages[position].blocks.some((b) => b.kind === "tool_result")) return null;
  }
  return null;
}

/// What a trimmed stretch of user text outside reminders is: `{ prompt }` for
/// text the user typed, `{ prompt, command: true }` for a slash or shell
/// command read as typed, `{ notice }` for Claude Code's own; null when empty.
function classifyText(text) {
  if (!text) return null;
  if (INTERRUPTED.includes(text)) return { notice: "interrupted" };
  const found = NOTICES.find(([start]) => text.startsWith(start));
  if (found) return { notice: found[1], wakes: WAKING.includes(found[1]) };
  const name = text.startsWith("<command-name>") || text.startsWith("<command-message>") ? tagged(text, "command-name") : null;
  if (name !== null) return { prompt: `${name} ${tagged(text, "command-args") || ""}`.trim(), command: true };
  const shell = text.startsWith("<bash-input>") ? tagged(text, "bash-input") : null;
  if (shell !== null) return { prompt: `! ${shell}`, command: true };
  return { prompt: text };
}

/// `{ segments, wakes }`: a user message's text blocks read once, in order —
/// what the user typed (`typed`, null for a notice and for the text a slash
/// command expands to) and the reminders between those stretches (`reminder`,
/// trimmed) — and whether one of the notices wakes the model with nothing
/// typed. One pass: the reminder scan runs over text that reaches megabytes.
function userSegments(blocks) {
  const segments = [];
  let wakes = false;
  let command = false;
  for (const b of blocks) {
    if (b.kind !== "text") continue;
    let at = 0;
    for (const match of [...b.text.matchAll(REMINDER), null]) {
      const piece = classifyText(b.text.slice(at, match ? match.index : undefined).trim());
      // An empty stretch says nothing, and must not end a command either.
      if (!piece) segments.push({ typed: null });
      else if (piece.notice || (command && !piece.command)) {
        command = false;
        wakes = wakes || Boolean(piece.wakes);
        segments.push({ typed: null });
      } else {
        command = Boolean(piece.command);
        segments.push({ typed: piece.prompt });
      }
      if (!match) break;
      at = match.index + match[0].length;
      segments.push({ reminder: match[1].trim() });
    }
  }
  return { segments, wakes };
}

/// The trimmed text between the first `<tag>` and its closing tag, or null.
function tagged(text, tag) {
  const open = `<${tag}>`;
  const start = text.indexOf(open);
  if (start < 0) return null;
  const end = text.indexOf(`</${tag}>`, start + open.length);
  return end < 0 ? null : text.slice(start + open.length, end).trim();
}

/// Marks each text block of a user message that is one of Claude Code's
/// notices with its `notice`, and a slash or shell command with `command`;
/// blocks inside tool results are left alone.
function markNotices(role, blocks) {
  if (role !== "user") return blocks;
  let command = false;
  for (const b of blocks) {
    if (b.kind !== "text" || b.text.includes("<system-reminder>")) continue;
    const piece = classifyText(b.text.trim());
    if (!piece) continue;
    if (piece.notice) b.notice = piece.notice;
    else if (command && !piece.command) b.notice = "command text";
    else if (piece.command) b.command = true;
    command = Boolean(piece.command);
  }
  return blocks;
}

/// Where each tool call and its result sit, so either can lead to the other.
function toolLinks(doc) {
  const calls = new Map();
  const results = new Map();
  for (const m of doc.messages) {
    for (const b of m.blocks) {
      if (b.kind === "tool_use" && b.id) calls.set(b.id, { index: m.index, name: b.name, hint: callHint(b.input) });
      if (b.kind === "tool_result" && b.id) results.set(b.id, m.index);
    }
  }
  return { calls, results };
}

/// What a call's input says it did, as the router's list words it: the first
/// line of the first hint field that holds text, cut, a path to its last
/// segment.
function callHint(input) {
  for (const field of HINTS) {
    const value = input && input[field];
    const line = typeof value === "string" && value.split("\n").find((l) => l.trim());
    if (!line) continue;
    const said = field.endsWith("path") ? line.trim().replace(/[/\\]+$/, "").split(/[/\\]/).pop() : line;
    const text = said.trim().replace(/\s+/g, " ");
    const chars = [...text.slice(0, 2 * HINT_CHARS + 2)];
    return chars.length > HINT_CHARS ? `${chars.slice(0, HINT_CHARS).join("")}…` : text;
  }
  return "";
}

function promptSection(exchange, doc, prompt, ctx) {
  const woke = exchange.meta && exchange.meta.step;
  if (!prompt) {
    return h("p", { class: "note" }, woke
      ? `This turn started with nothing typed: the request sends ${woke}. Messages holds what it carries.`
      : "No user message carries a prompt.");
  }
  const m = doc.messages[prompt.position];
  const after = doc.messages.slice(prompt.position + 1);
  if (ctx.needle && ![m, ...after].some((item) => item.find.includes(ctx.needle))) {
    const elsewhere = doc.messages.filter((item) => item.find.includes(ctx.needle)).length;
    return h("p", { class: "note" }, "No message of this turn contains the text", elsewhere
      ? ["; ", h("button", { type: "button", class: "link", onclick: ctx.openMessages }, `${elsewhere} in Messages`), elsewhere > 1 ? " do." : " does."]
      : ", nor does any other message.");
  }
  const calls = after.reduce((n, next) => n + next.blocks.filter((b) => b.kind === "tool_use").length, 0);
  const reminders = m.blocks.reduce((n, b) => n + (b.kind === "text" ? (b.text.match(REMINDER) || []).length : 0), 0);
  const told = [`Message #${m.index} of ${doc.messages.length}`];
  if (prompt.queued) told.push("sent while the model was working, inside a system reminder");
  else if (reminders) told.push(`sent with ${reminders} system reminder(s)`);
  told.push(after.length ? `followed by ${after.length} message(s) with ${calls} tool call(s)` : "the last message");
  let unfolded = 0;
  const opens = (item, fallback) => {
    const open = ctx.needle ? item.find.includes(ctx.needle) : fallback;
    return open && unfolded++ < UNFOLDED_MATCHES;
  };
  return [
    capBlock((text) => h("div", { class: "prompt text" }, marked(text, ctx.needle)), prompt.text, ctx.needle),
    h("p", { class: "note" }, `${told.join(", ")}.`),
    messageItem(m, ctx, opens(m, prompt.queued && m.bytes <= OPEN_BYTES)),
    after.map((next) => messageItem(next, ctx, opens(next, next.bytes <= OPEN_BYTES))),
  ];
}

function messagesSection(doc, shown, ctx) {
  if (ctx.needle && ctx.whole) {
    return [
      h("p", { class: "note" }, `All ${doc.messages.length} message(s); ${shown.length} contain the text. `,
        h("button", { type: "button", class: "link small", onclick: ctx.openMessages }, "show only those")),
      doc.messages.map((m) => messageItem(m, ctx, false)),
    ];
  }
  return [
    ctx.needle ? h("p", { class: "note" }, matchNote(shown.length, `of ${doc.messages.length} message(s) contain the text`)) : null,
    shown.map((m, i) => messageItem(m, ctx, Boolean(ctx.needle) && i < UNFOLDED_MATCHES,
      ctx.needle ? h("button", { type: "button", class: "link small", onclick: () => ctx.inPlace(m.index) }, "show in place") : null)),
  ];
}

function matchNote(count, what) {
  return `${count} ${what}${count > UNFOLDED_MATCHES ? `; the first ${UNFOLDED_MATCHES} are unfolded` : ""}.`;
}

function systemSection(doc, shown, ctx) {
  if (!doc.system.length) return h("p", { class: "note" }, "The request has no system prompt.");
  if (!shown.length) return h("p", { class: "note" }, "No system block contains the text.");
  return shown.map((s, i) => {
    const text = s.blocks.filter((b) => b.kind === "text").map((b) => b.text).join("\n");
    return lazyDetails({ class: "item" },
      [h("span", { class: "mono muted" }, s.label), s.blocks.some((b) => b.cache) ? tag("cache") : null,
        h("span", { class: "preview" }, marked(firstLine(text), ctx.needle)), h("span", { class: "size" }, fmt.bytes(s.bytes))],
      () => s.blocks.map((b) => blockView(b, ctx)), Boolean(ctx.needle) && i < UNFOLDED_MATCHES);
  });
}

function toolsSection(doc, shown, ctx) {
  if (!doc.tools.length) return h("p", { class: "note" }, "The request offers no tools.");
  if (!shown.length) return h("p", { class: "note" }, "No tool contains the text.");
  const groups = new Map();
  for (const tool of shown) {
    const group = toolGroup(tool.name);
    if (!groups.has(group.label)) groups.set(group.label, { ...group, tools: [] });
    groups.get(group.label).tools.push(tool);
  }
  const ordered = [...groups.values()].sort((a, b) => a.order - b.order || a.label.localeCompare(b.label));
  // Groups start folded so every MCP server shows in one screen.
  const open = Boolean(ctx.needle) || ordered.length === 1;
  let unfolded = 0;
  return [
    ctx.needle ? h("p", { class: "note" }, matchNote(shown.length, `of ${doc.tools.length} tool(s) contain the text`)) : null,
    ordered.map((group) =>
      lazyDetails({ class: "item group" },
        [h("strong", null, group.label), h("span", { class: "kinds" }, `${group.tools.length} tool(s)`),
          h("span", { class: "preview" }, group.tools.map((t) => shortToolName(t, group.prefix)).join(", ")),
          h("span", { class: "size" }, fmt.bytes(group.tools.reduce((n, t) => n + t.bytes, 0)))],
        () => group.tools.map((tool) => toolItem(tool, group.prefix, ctx, Boolean(ctx.needle) && unfolded++ < UNFOLDED_MATCHES)), open)),
  ];
}

/// MCP tools are named `mcp__<server>__<tool>`.
function toolGroup(name) {
  const mcp = /^mcp__(.+?)__/.exec(name);
  if (mcp) return { label: `MCP ${mcp[1]}`, prefix: mcp[0], order: 1 };
  return { label: "Built-in", prefix: "", order: 0 };
}

function shortToolName(tool, prefix) {
  return prefix && tool.name.startsWith(prefix) ? tool.name.slice(prefix.length) : tool.name;
}

function toolItem(tool, prefix, ctx, open) {
  return lazyDetails({ class: "item" },
    [h("strong", { class: "mono", title: tool.name }, marked(shortToolName(tool, prefix), ctx.needle)),
      h("span", { class: "preview" }, marked(firstLine(tool.description), ctx.needle)),
      h("span", { class: "size" }, fmt.bytes(tool.bytes))],
    () => [
      tool.description ? h("div", { class: "text" }, marked(tool.description, ctx.needle)) : null,
      tool.schema !== undefined ? [h("h4", null, "Input schema"), jsonPre(tool.schema, ctx.needle)] : null,
      tool.extra ? [h("h4", null, "Other fields"), jsonPre(tool.extra, ctx.needle)] : null,
    ], open);
}

function paramsSection(shown, ctx) {
  return table(["Field", "Value"], shown.map((p) =>
    h("tr", null,
      h("td", { class: "mono nowrap" }, marked(p.key, ctx.needle)),
      h("td", { class: "mono wrap-anywhere" }, jsonValue(p.value, ctx.needle)))),
  { empty: ctx.needle ? "No field contains the text." : "The request has no other fields." });
}

// ---------------------------------------------------------------- compare

/// The entries of `before`, newest first, worth reading to find what the
/// request `meta` describes repeats, at most [`COMPARED`]. A session holds its
/// sub-agents' requests too, so the newest are not the ones: what went to the
/// same model comes first, then what asks the same thing, then what is nearest
/// in length, since a conversation only grows.
function comparable(meta, before) {
  const alike = (e) => e.backend === meta.backend && e.model === meta.model;
  const away = (e) => {
    const more = (meta.messages || 0) - (e.messages || 0);
    return more < 0 ? Infinity : more;
  };
  const near = (entries) => [...entries].sort((a, b) => (away(a) === away(b) ? 0 : away(a) - away(b)));
  const same = before.filter((e) => e.path === meta.path);
  const turn = near(same.filter((e) => alike(e) && e.prompt && e.prompt === meta.prompt)).slice(0, COMPARED_IN_TURN);
  const rest = same.filter((e) => !turn.includes(e));
  return [...turn, ...near(rest.filter(alike)), ...near(rest.filter((e) => !alike(e)))]
    .slice(0, COMPARED)
    .sort((a, b) => (a.name < b.name ? 1 : -1));
}

/// An earlier request of the same session set against this one in the order
/// a prompt cache reads them: tools, system, messages. The earlier request
/// that shares the longest prefix is chosen first, among those a cache could
/// be shared with when there are any.
function compareSection(exchange, doc, ctx) {
  const box = h("div");
  if (!exchange.earlier.length) {
    const format = { anthropic: "Messages", openai: "Chat Completions" };
    const other = exchange.dialect === "openai" ? "anthropic" : "openai";
    replace(box, h("p", { class: "note" }, exchange.otherFormat
      ? `The ${exchange.otherFormat} earlier recording(s) of this Claude Code session are ${format[other]} requests and this is a ${format[exchange.dialect]} one: they went to another backend, which shares no cache with this one.`
      : "No earlier recording of this Claude Code session to compare with. Where a request stops repeating the one before it is where the backend stops reading the prompt from its cache."));
    return box;
  }
  const compare = (earlier) => {
    if (!earlier.length) {
      replace(box, h("p", { class: "note" }, "The session's earlier recordings could not be read."));
      return;
    }
    // The choice outlives the section, which Find redraws.
    if (exchange.parsed.compareWith === undefined) {
      const better = (a, b) => (a.cacheable === b.cacheable ? b.diff.shared > a.diff.shared : b.cacheable);
      exchange.parsed.compareWith = earlier.indexOf(earlier.reduce((a, b) => (better(a, b) ? b : a)));
    }
    const picker = h("select", { "aria-label": "Earlier request" });
    for (const [i, e] of earlier.entries()) {
      const option = h("option", { value: String(i) },
        `${fmt.clock(e.entry.at)}, ${e.entry.messages ?? "?"} message(s), ${e.cacheable ? `shares ${fmt.pct(e.diff.shared / (e.diff.total || 1))}` : "shares no cache"}: ${entryName(e.entry)}`);
      option.selected = i === exchange.parsed.compareWith;
      picker.append(option);
    }
    const open = h("button", { type: "button", class: "small" }, "Open");
    const view = h("div");
    const draw = () => {
      const chosen = earlier[Number(picker.value)];
      open.onclick = () => go("recordings", chosen.entry.name);
      replace(view, diffView(doc, chosen, ctx));
    };
    picker.addEventListener("change", () => {
      exchange.parsed.compareWith = Number(picker.value);
      draw();
    });
    replace(box, h("div", { class: "controls" }, h("label", null, "Against ", picker), open), view);
    draw();
  };
  const read = () => {
    replace(box, h("p", { class: "note" }, "Reading the session's earlier requests…"));
    guarded(box, async () => {
      exchange.parsed.earlier = await exchange.parsed.earlier;
      compare(exchange.parsed.earlier);
    });
  };
  // Already read: drawn at once, so a redraw never passes through a page
  // without it.
  if (Array.isArray(exchange.parsed.earlier)) {
    compare(exchange.parsed.earlier);
    return box;
  }
  // The only section that reads more files. It says what that costs and waits
  // to be asked, so moving through the sections stays cheap.
  if (exchange.parsed.earlier) {
    read();
    return box;
  }
  replace(box, h("p", { class: "note" },
    askFirst(`Reads the ${exchange.earlier.length} earlier recording(s) of this session nearest to this request to find where it stops repeating them.`,
      "Compare",
      () => {
        exchange.parsed.earlier = earlierRequests(exchange, doc);
        read();
      })));
  return box;
}

/// Each entry read as `{ entry, doc, diff, model, cacheable }`: a recorded
/// body names the model the backend was asked for, and only the same model on
/// the same backend can have the prompt in its cache.
async function earlierRequests(exchange, doc) {
  const modelOf = (request) => request.params.find((p) => p.key === "model")?.value;
  const read = await Promise.all(exchange.earlier.map(async (entry) => {
    try {
      const file = await recordedFile(entry.name, "request.json");
      if (!file) return null;
      const before = readRequest(JSON.parse(file.text), dialectOf(entry.path));
      const model = modelOf(before);
      return {
        entry, doc: before, diff: requestDiff(doc, before), model,
        cacheable: entry.backend === exchange.meta.backend && model === modelOf(doc),
      };
    } catch (error) {
      if (error instanceof SignedOut) throw error;
      return null;
    }
  }));
  return read.filter(Boolean);
}

/// `value` as JSON without `cache_control`, which Claude Code moves to the
/// newest message each turn.
function comparedJson(value, indent) {
  return JSON.stringify(value, (name, inner) => (name === "cache_control" ? undefined : inner), indent);
}

/// Where `now` stops repeating `before`, both read in the order a prompt cache
/// reads them. `shared` counts the whole tools, system blocks, messages and,
/// in the first message that differs, content blocks before that place.
function requestDiff(now, before) {
  const key = (item) => comparedJson(item.source);
  const sum = (items) => items.reduce((n, item) => n + item.bytes, 0);
  const prefix = (a, b) => {
    let n = 0;
    while (n < a.length && n < b.length && key(a[n]) === key(b[n])) n++;
    return n;
  };
  const names = (tools) => new Map(tools.map((t) => [t.name, key(t)]));
  const nowTools = names(now.tools);
  const beforeTools = names(before.tools);
  const toolsKept = prefix(now.tools, before.tools);
  const tools = {
    same: now.tools.length === before.tools.length && toolsKept === now.tools.length,
    added: [...nowTools.keys()].filter((name) => !beforeTools.has(name)),
    removed: [...beforeTools.keys()].filter((name) => !nowTools.has(name)),
    changed: [...nowTools].filter(([name, k]) => beforeTools.has(name) && beforeTools.get(name) !== k).map(([name]) => name),
  };
  const system = prefix(now.system, before.system);
  const systemSame = system === now.system.length && system === before.system.length;
  const messages = prefix(now.messages, before.messages);
  const params = [...new Set([...now.params, ...before.params].map((p) => p.key))].filter((name) => {
    const a = now.params.find((p) => p.key === name);
    const b = before.params.find((p) => p.key === name);
    return !a || !b || key(a) !== key(b);
  });
  const at = (nowItems, beforeItems, n, label) => ({ label: label(nowItems[n] || beforeItems[n], n), now: nowItems[n]?.source, before: beforeItems[n]?.source });
  let shared = sum(now.tools.slice(0, toolsKept));
  let breaks = null;
  if (!tools.same) {
    breaks = at(now.tools, before.tools, toolsKept, (_, n) => `tools[${n}]`);
  } else {
    shared += sum(now.system.slice(0, system));
    if (!systemSame) {
      breaks = at(now.system, before.system, system, (item) => item.label);
    } else {
      shared += sum(now.messages.slice(0, messages));
      // Messages added after the earlier request's last are not a difference.
      if (messages < before.messages.length) breaks = at(now.messages, before.messages, messages, (item) => `message #${item.index}`);
    }
  }
  if (breaks && breaks.now && breaks.before) {
    const { content } = breaks.now;
    const earlier = breaks.before.content;
    if (breaks.now.role === breaks.before.role && Array.isArray(content) && Array.isArray(earlier)) {
      for (let n = 0; n < content.length && n < earlier.length && comparedJson(content[n]) === comparedJson(earlier[n]); n++) shared += byteSize(content[n]);
    }
    breaks.parts = parting(breaks.now, breaks.before, breaks.label);
  }
  return { tools, system, systemSame, messages, params, shared, total: sum(now.tools) + sum(now.system) + sum(now.messages), breaks };
}

/// The innermost place where two JSON values that differ part, as `{ path,
/// now, before }`: a string as it is, anything else as JSON, and undefined on
/// the side that has nothing there.
function parting(now, before, path) {
  const nested = (value) => value !== null && typeof value === "object";
  if (nested(now) && nested(before) && Array.isArray(now) === Array.isArray(before)) {
    for (const key of new Set([...Object.keys(now), ...Object.keys(before)])) {
      if (key === "cache_control" || comparedJson(now[key]) === comparedJson(before[key])) continue;
      return parting(now[key], before[key], Array.isArray(now) ? `${path}[${key}]` : `${path}.${key}`);
    }
  }
  const text = (value) => (typeof value === "string" ? value : comparedJson(value, 2));
  return { path, now: text(now), before: text(before) };
}

/// The lines around where two texts part, the stretch that differs marked.
function partingView({ path, now, before }) {
  const both = now !== undefined && before !== undefined;
  const least = both ? Math.min(now.length, before.length) : 0;
  let at = 0;
  while (at < least && now[at] === before[at]) at++;
  let tail = 0;
  while (tail < least - at && now[now.length - 1 - tail] === before[before.length - 1 - tail]) tail++;
  const side = (label, text) => {
    if (text === undefined) return [h("h4", null, label), h("p", { class: "note" }, "Nothing there.")];
    const cut = excerpt(text, at, 0);
    const [from, to] = [at - cut.from, text.length - tail - cut.from];
    return [h("h4", null, `${label}: ${cut.where}`),
      h("pre", null, both && to > from
        ? [cut.text.slice(0, from), h("mark", null, cut.text.slice(from, to)), cut.text.slice(to)]
        : cut.text)];
  };
  return [h("h3", null, "First difference: ", h("span", { class: "mono" }, path)), side("Earlier", before), side("Now", now)];
}

/// `against` is an earlier request as [`earlierRequests`] reads it.
function diffView(now, against, ctx) {
  const { doc: before, diff } = against;
  const changes = (label, list) => (list.length ? `${label} ${list.join(", ")}` : null);
  const toolText = diff.tools.same
    ? badge("same", "ok")
    : [badge("changed", "warn"), " ", [changes("added", diff.tools.added), changes("removed", diff.tools.removed), changes("changed", diff.tools.changed)].filter(Boolean).join("; ") || "reordered"];
  const systemText = diff.systemSame
    ? [badge("same", "ok"), ` ${now.system.length} block(s)`]
    : [badge("changed", "warn"), ` the first ${diff.system} of ${now.system.length} block(s) repeat; the earlier request had ${before.system.length}`];
  const repeated = diff.messages === 0 ? "none repeat"
    : diff.messages === 1 ? `#${now.messages[0].index} repeats`
    : `#${now.messages[0].index}–#${now.messages[diff.messages - 1].index} repeat`;
  const newer = now.messages.slice(diff.messages);
  const dropped = before.messages.length - diff.messages;
  // Nothing dropped and nothing new is the same list, not an extension of it.
  const messageLabel = dropped ? "changed" : newer.length ? "extended" : "same";
  const messageText = [badge(messageLabel, dropped ? "warn" : "ok"),
    ` ${repeated}, ${newer.length} new`, dropped ? `, ${dropped} of the earlier request's differ or are gone` : ""];
  return [
    h("dl", { class: "facts" },
      fact("Shared prefix", [
        against.cacheable ? null : [badge("no shared cache", "warn"), " the earlier request went to ",
          h("span", { class: "mono" }, against.model || "?"), ` on ${against.entry.backend}, and another backend or model shares no cache with this one. Of the text, `],
        `${fmt.bytes(diff.shared)} of ${fmt.bytes(diff.total)} (${fmt.pct(diff.shared / (diff.total || 1))}) repeats`,
        diff.breaks ? `, first difference in ${diff.breaks.label}` : ", the earlier request is a prefix of this one",
        h("div", { class: "sub" }, "Counted in whole tools, system blocks and content blocks. A cache reuses at most what stands before the first difference.")]),
      fact("Tools", toolText),
      fact("System", systemText),
      fact("Messages", messageText),
      fact("Parameters", diff.params.length ? [badge("changed", "warn"), ` ${diff.params.join(", ")}`] : badge("same", "ok"))),
    diff.breaks && diff.breaks.parts ? partingView(diff.breaks.parts) : null,
    // Only the first difference unfolds: a session's newest request adds a
    // whole turn, and unfolding all of it buries the summary above.
    newer.length ? [h("h3", null, `Messages after the repeated ones (${newer.length})`),
      newer.map((m, i) => messageItem(m, ctx, i === 0 && m.bytes <= OPEN_BYTES))] : null,
    dropped ? [h("h3", null, "The earlier request's messages from there"),
      before.messages.slice(diff.messages).map((m) => messageItem(m, { ...NO_CONTEXT, needle: ctx.needle, earlier: true }, false))] : null,
  ];
}

// ---------------------------------------------------------------- messages

/// `action` is a control at the end of the message's line. `data-message` is
/// for the messages of the open request alone: one of an earlier request has
/// the same index.
function messageItem(m, ctx, open, action) {
  const place = ctx.earlier ? { "data-key": `earlier:${m.index}` } : { "data-message": m.index };
  return lazyDetails({ class: `item message role-${m.role}`, ...place },
    [roleBadge(m.role), h("span", { class: "mono muted" }, `#${m.index}`),
      h("span", { class: "kinds" }, blockKinds(m.blocks, ctx)),
      h("span", { class: "preview" }, marked(messagePreview(m.blocks), ctx.needle)),
      action,
      h("span", { class: "size" }, fmt.bytes(m.bytes))],
    () => m.blocks.map((b) => blockView(b, ctx)), open);
}

function roleBadge(role) {
  const kind = { user: "info", assistant: "ok", system: "warn" }[role];
  return badge(String(role), kind);
}

function blockKinds(blocks, ctx) {
  const counts = new Map();
  for (const b of blocks) {
    let label = b.kind === "other" ? b.type : b.kind.replace("_", " ");
    // What the message does with the tool, said the way the list says it:
    // an arrow is a notation a reader has to be taught.
    if (b.kind === "tool_use") label = `calls ${b.name}`;
    if (b.kind === "tool_result") label = `returns ${(ctx.calls.get(b.id) || {}).name || "a result"}${b.isError ? " (error)" : ""}`;
    if (b.kind === "text" && b.text.includes("<system-reminder>")) label = b.text.replace(REMINDER, "").trim() ? "text + reminder" : "reminder";
    if (b.notice) label = b.notice;
    if (b.command) label = "command";
    counts.set(label, (counts.get(label) || 0) + 1);
  }
  return [...counts].map(([label, n]) => (n > 1 ? `${label} ×${n}` : label)).join(" · ");
}

function messagePreview(blocks) {
  for (const b of blocks) {
    if (b.kind === "text" && !b.notice) {
      const piece = classifyText(b.text.replace(REMINDER, "").trim());
      if (piece && piece.prompt) return firstLine(piece.prompt);
    }
  }
  const notice = blocks.find((b) => b.notice);
  if (notice) return firstLine(notice.text);
  const call = blocks.find((b) => b.kind === "tool_use");
  if (call) return firstLine(typeof call.input === "string" ? call.input : JSON.stringify(call.input));
  const result = blocks.find((b) => b.kind === "tool_result");
  if (result) return firstLine(result.content.filter((b) => b.kind === "text").map((b) => b.text).join(" "));
  return "";
}

/// A block rendering context carries `calls` and `results` from toolLinks,
/// the `reveal(index, selector)` that opens a message, and the Find `needle`
/// to mark; this one has none of them.
const NO_CONTEXT = { calls: new Map(), results: new Map(), reveal: null, needle: "" };

function blockView(b, ctx) {
  const needle = ctx.needle;
  const cache = b.cache ? tag("cache breakpoint") : null;
  switch (b.kind) {
    case "text":
      if (b.notice) {
        return lazyDetails({ class: "item notice" },
          [tag(b.notice), cache, h("span", { class: "preview" }, marked(firstLine(b.text), needle)), h("span", { class: "size" }, fmt.bytes(byteSize(b.text)))],
          () => h("div", { class: "text" }, marked(b.text, needle)), contains(b.text, needle));
      }
      return h("div", { class: "block" }, cache, textView(b.text, needle));
    case "thinking":
      return lazyDetails({ class: "item thinking" },
        [tag("thinking"), cache, h("span", { class: "preview" }, marked(firstLine(b.text), needle)), h("span", { class: "size" }, fmt.bytes(byteSize(b.text)))],
        () => h("div", { class: "text" }, marked(b.text, needle)), contains(b.text, needle));
    case "redacted_thinking":
      return h("div", { class: "block" }, tag("redacted thinking"), cache);
    case "router_label":
      return h("div", { class: "block" }, h("div", { class: "block-head" }, tag("added by the router"), h("span", { class: "muted" }, marked(b.text, needle))));
    case "tool_use": {
      const result = ctx.reveal ? ctx.results.get(b.id) : undefined;
      return h("div", { class: "block tool-use", "data-call": b.id },
        h("div", { class: "block-head" }, badge("tool call", "info"), h("strong", { class: "mono" }, marked(b.name || "?", needle)),
          h("span", { class: "mono muted" }, marked(b.id, needle)), cache,
          result !== undefined ? h("button", { type: "button", class: "link small", onclick: () => ctx.reveal(result, `[data-result="${CSS.escape(b.id)}"]`) }, `result in #${result}`) : null),
        inputView(b.input, needle));
    }
    case "tool_result": {
      const call = ctx.calls.get(b.id);
      return h("div", { class: `block tool-result ${b.isError ? "error" : ""}`, "data-result": b.id },
        h("div", { class: "block-head" }, badge(b.isError ? "tool error" : "tool result", b.isError ? "err" : "ok"),
          call ? h("strong", { class: "mono" }, call.name) : null, call && call.hint ? h("span", { class: "mono" }, call.hint) : null, h("span", { class: "mono muted" }, marked(b.id, needle)), cache,
          call && ctx.reveal ? h("button", { type: "button", class: "link small", onclick: () => ctx.reveal(call.index, `[data-call="${CSS.escape(b.id)}"]`) }, `call in #${call.index}`) : null),
        b.content.length ? b.content.map((inner) => blockView(inner, ctx)) : h("span", { class: "muted" }, "empty"));
    }
    case "image":
      return h("div", { class: "block" }, h("div", { class: "block-head" }, tag("image"), cache), imageView(b, needle));
    case "document":
      return h("div", { class: "block" }, h("div", { class: "block-head" }, tag("document"), marked(b.title, needle), cache,
        h("span", { class: "muted" }, b.source ? `${b.source.media_type || b.source.type || ""}, ${fmt.bytes(byteSize(b.source))}` : "")));
    default:
      return h("div", { class: "block" }, h("div", { class: "block-head" }, tag(b.type), cache), jsonPre(b.raw, needle));
  }
}

/// A call's input field by field, text as it was sent rather than escaped
/// into JSON: a script or a file's content reads and copies as itself.
function inputView(input, needle) {
  if (typeof input === "string") return capPre(input, needle);
  const fields = input && typeof input === "object" && !Array.isArray(input) ? Object.entries(input) : [];
  if (!fields.length) return jsonPre(input, needle);
  return h("dl", { class: "facts" }, fields.map(([name, value]) => fact(h("span", { class: "mono" }, name),
    typeof value !== "string" || !value ? h("span", { class: "mono" }, jsonValue(value, needle))
      : value.includes("\n") ? capPre(value, needle)
      : capBlock((text) => h("div", { class: "text mono" }, marked(text, needle)), value, needle))));
}

/// Past this a stretch of text is folded behind a control: one file a tool
/// read is otherwise taller than everything after it put together.
const CAP_LINES = 12;
const CAP_CHARS = 1200;
/// Lines and characters an excerpt keeps ahead of what it is about.
const LEAD_LINES = 3;
const LEAD_CHARS = 300;

/// `text` as it reads, cut short with a way to see the rest when it is long
/// enough to bury what follows it.
function capped(text, needle) {
  return capBlock((shown) => h("div", { class: "text" }, marked(shown, needle)), text, needle);
}

/// What `draw` makes of `text` when it is short. A long one is clipped with a
/// way to see the rest, and one holding `needle` is cut to the lines around
/// the first hit, since a clip would hide what Find says it found. Nothing
/// here is given a scrollbar of its own: a scroll inside a scroll takes the
/// wheel away from the page, and leaves the page's own scrollbar moving a
/// distance that means nothing.
///
/// `rerender` shows again in whole what was shown in whole: the box of a text
/// carries `data-cap`, and its button `data-expand` for as long as it is cut. A
/// short one carries it too, since one still being written can become long.
function capBlock(draw, text, needle) {
  const lines = occurrences(text, "\n") + 1;
  if (lines <= CAP_LINES && text.length <= CAP_CHARS) {
    const short = draw(text);
    short.dataset.cap = "";
    return short;
  }
  const lower = needle ? lowered(text) : "";
  const first = needle ? lower.indexOf(needle) : -1;
  const all = `Show all ${fmt.int(lines)} line(s) · ${fmt.bytes(byteSize(text))}`;
  const more = h("button", { type: "button", class: first < 0 ? "small" : "link", "data-expand": "" }, all);
  if (first < 0) {
    const fade = h("div", { class: "fade" }, more);
    const box = h("div", { class: "capped", "data-cap": "" }, draw(text), fade);
    more.addEventListener("click", () => {
      box.classList.remove("capped");
      fade.remove();
    });
    return box;
  }
  const cut = excerpt(text, first, needle.length);
  const box = h("div", { "data-cap": "" },
    h("p", { class: "note" }, `${cut.where}, ${fmt.int(occurrences(lower, needle))} hit(s) in all. `, more),
    draw(cut.text));
  const hitTop = () => box.querySelector("mark").getBoundingClientRect().top;
  more.addEventListener("click", (event) => {
    const top = hitTop();
    replace(box, draw(text));
    // The hit stays where the reader has it. A redraw expanding the box again
    // keeps the place itself.
    if (event.isTrusted) window.scrollBy(0, hitTop() - top);
  });
  return box;
}

/// The lines of `text` around `at`, at most [`CAP_LINES`] and, since one line
/// can be megabytes, [`CAP_CHARS`], but always the `length` characters from
/// `at`: `{ text, where, from }`, where `where` says which lines, and which
/// characters when a line is cut.
function excerpt(text, at, length) {
  const lineStart = (i) => (i > 0 ? text.lastIndexOf("\n", i - 1) + 1 : 0);
  let from = lineStart(at);
  for (let n = 0; n < LEAD_LINES && from > 0; n++) from = lineStart(from - 1);
  from = Math.max(from, at - LEAD_CHARS);
  let to = from;
  for (let n = 0; n < CAP_LINES && to < text.length; n++) {
    const next = text.indexOf("\n", to);
    to = next < 0 ? text.length : next + 1;
  }
  if (to < text.length) to--;
  to = Math.max(Math.min(to, from + CAP_CHARS), at + length);
  const first = occurrences(text.slice(0, from), "\n") + 1;
  const shown = text.slice(from, to);
  const last = first + occurrences(shown, "\n");
  const whole = from === lineStart(from) && (to === text.length || text[to] === "\n");
  const lines = `${first === last ? `Line ${fmt.int(first)}` : `Lines ${fmt.int(first)}–${fmt.int(last)}`} of ${fmt.int(occurrences(text, "\n") + 1)}`;
  return {
    text: shown,
    from,
    where: whole ? lines : `${lines}, characters ${fmt.int(from + 1)}–${fmt.int(to)} of ${fmt.int(text.length)}`,
  };
}

function occurrences(text, part) {
  let n = 0;
  for (let i = text.indexOf(part); i >= 0; i = text.indexOf(part, i + part.length)) n++;
  return n;
}

/// A `<pre>` that grows with its content rather than scrolling inside itself.
function capPre(text, needle) {
  return capBlock((shown) => h("pre", null, marked(shown, needle)), text, needle);
}

/// Text with each system reminder folded under its first line; a reminder
/// holding the Find needle starts unfolded.
function textView(text, needle) {
  const pieces = [];
  let at = 0;
  for (const match of text.matchAll(REMINDER)) {
    const before = text.slice(at, match.index);
    if (before.trim()) pieces.push(capped(before.replace(/^\n+|\n+$/g, ""), needle));
    const inner = match[1].replace(/^\n+|\n+$/g, "");
    pieces.push(lazyDetails({ class: "item reminder" },
      [tag("system reminder"), h("span", { class: "preview" }, marked(firstLine(inner), needle)), h("span", { class: "size" }, fmt.bytes(byteSize(match[0])))],
      () => h("div", { class: "text" }, marked(inner, needle)), contains(inner, needle)));
    at = match.index + match[0].length;
  }
  const rest = text.slice(at);
  if (rest.trim() || !pieces.length) pieces.push(capped(at ? rest.replace(/^\n+|\n+$/g, "") : rest, needle));
  return pieces;
}

function contains(text, needle) {
  return Boolean(needle) && lowered(text).includes(needle);
}

/// `text` with each case-insensitive occurrence of `needle` in a `<mark>`.
function marked(text, needle) {
  // A recording holds whatever the client sent: a tool without an `input`, a
  // name that is a number. Marking is for text, and the rest is shown as it
  // reads, rather than throwing and taking the whole panel with it.
  if (typeof text !== "string") return text === undefined || text === null ? "" : String(text);
  if (!needle) return text;
  const lower = lowered(text);
  const out = [];
  let at = 0;
  for (let i = lower.indexOf(needle); i >= 0 && out.length < 2 * MARKS; i = lower.indexOf(needle, at)) {
    if (i > at) out.push(text.slice(at, i));
    out.push(h("mark", null, text.slice(i, i + needle.length)));
    at = i + needle.length;
  }
  out.push(text.slice(at));
  return out;
}

function imageView(b, needle) {
  let src = null;
  if (b.source && b.source.type === "base64" && /^image\//.test(b.source.media_type || "")) src = `data:${b.source.media_type};base64,${b.source.data}`;
  else if (typeof b.url === "string" && b.url.startsWith("data:image/")) src = b.url;
  if (src) return h("img", { class: "thumb", src, alt: "image from the request" });
  const where = b.url || (b.source && (b.source.url || b.source.type)) || "";
  return h("span", { class: "mono muted wrap-anywhere" }, marked(where, needle));
}

// ---------------------------------------------------------------- response

function responseView(exchange) {
  const file = exchange.files.response;
  if (file.name === "response.bin") return h("p", { class: "note" }, "The response is neither JSON nor an event stream; Raw shows it as recorded.");
  const folded = parsedOnce(exchange, "response", () => foldResponse(file, exchange.dialect));
  if (folded instanceof Error) return banner(`${file.name} does not read as a response (${folded.message}); Raw shows it as recorded.`, "info");
  // An error document carries nothing else worth a line.
  const bare = folded.error && !folded.blocks.length && !folded.stop;
  return [
    // Its own lines: a backend's error can be a traceback.
    folded.error ? banner(h("div", { class: "text" }, `${folded.error.type || "error"}: ${folded.error.message || JSON.stringify(folded.error)}`)) : null,
    bare ? null : h("dl", { class: "facts" },
      folded.counted ? null : fact("Stop reason", folded.stop ? h("span", { class: "mono" }, folded.stop) : h("span", { class: "muted" }, "none")),
      folded.usage ? fact("Usage", usageText(folded.usage)) : null,
      folded.model ? fact("Model", h("span", { class: "mono" }, folded.model)) : null,
      folded.events ? fact("Events", [...folded.events].map(([type, n]) => `${type} ×${n}`).join(", ")) : null,
      folded.malformed ? fact("Unreadable frames", String(folded.malformed)) : null,
      folded.choices > 1 ? fact("Choices", `${folded.choices}; the first is the one the router relayed and the one shown`) : null),
    bare || folded.counted ? null : [
      h("h3", null, "Content"),
      h("div", { "data-key": "content" }, folded.blocks.length ? folded.blocks.map((b) => blockView(b, NO_CONTEXT)) : h("p", { class: "note" }, "No content.")),
    ],
    folded.counted ? h("p", { class: "note" }, "A token count carries no message.") : null,
  ];
}

/// The response folded into one message: content blocks, stop reason, usage
/// and error. A stream is replayed event by event.
function foldResponse(file, dialect) {
  const frames = file.name === "response.sse" ? sseData(file.text) : null;
  if (dialect === "openai") return frames ? foldOpenaiStream(frames) : openaiDocument(JSON.parse(file.text));
  return frames ? foldAnthropicStream(frames) : anthropicDocument(JSON.parse(file.text));
}

/// The `data` of each event, joined across lines, with its event name.
function sseData(text) {
  const frames = [];
  for (const chunk of text.split(/\r?\n\r?\n/)) {
    let event = "message";
    const data = [];
    for (const line of chunk.split(/\r?\n/)) {
      if (line.startsWith("event:")) event = line.slice(6).trim();
      else if (line.startsWith("data:")) data.push(line.slice(5).replace(/^ /, ""));
    }
    if (data.length) frames.push({ event, data: data.join("\n") });
  }
  return frames;
}

/// A content block's index as the key it is kept under: a backend that
/// numbers a block `0` and its deltas `"0"` means the same block.
function blockKey(index) {
  return String(index);
}

/// The counts of a stream's `usage` that say something, null for none, as the
/// router reads them: a null count leaves the one before it standing, and a
/// prompt of 0 tokens is a placeholder, as is an output of 0 beside it.
function reportedCounts(usage) {
  const said = Object.entries(usage).filter(([, count]) => count !== null);
  const prompt = said.filter(([key]) => key !== "output_tokens");
  const placeholder = usage.input_tokens === 0 && !nestedCreation(usage.cache_creation) && prompt.every(([, count]) => !(count > 0));
  const kept = placeholder ? said.filter(([key, count]) => key === "output_tokens" && count > 0) : said;
  return kept.some(([, count]) => typeof count === "number") ? Object.fromEntries(kept) : null;
}

function foldAnthropicStream(frames) {
  const out = { blocks: [], stop: null, usage: null, model: null, error: null, events: new Map(), malformed: 0 };
  // Keyed by the index the stream gives, which is whatever the backend sent:
  // an array would let one frame ask for four billion slots.
  const open = new Map();
  for (const frame of frames) {
    // Some Anthropic-compatible backends end the stream the OpenAI way. It
    // is not a frame that failed to read, and it is worth seeing that the
    // backend sends it.
    if (frame.data.trim() === "[DONE]") {
      out.events.set("[DONE]", (out.events.get("[DONE]") || 0) + 1);
      continue;
    }
    const d = parseJson(frame.data);
    if (d instanceof Error || !d) {
      out.malformed++;
      continue;
    }
    out.events.set(d.type, (out.events.get(d.type) || 0) + 1);
    if (d.type === "message_start" && d.message) {
      out.model = d.message.model || null;
      // As the router reads it: the output count here is a placeholder.
      const { output_tokens: _, ...prompt } = d.message.usage || {};
      out.usage = reportedCounts(prompt);
    } else if (d.type === "content_block_start") {
      open.set(blockKey(d.index), { ...d.content_block, partial: "" });
    } else if (d.type === "content_block_delta" && open.has(blockKey(d.index))) {
      const block = open.get(blockKey(d.index));
      const delta = d.delta || {};
      // A delta without its text is a frame that says nothing, not one that
      // says "undefined".
      if (delta.type === "text_delta" && typeof delta.text === "string") block.text = (block.text || "") + delta.text;
      else if (delta.type === "thinking_delta" && typeof delta.thinking === "string") block.thinking = (block.thinking || "") + delta.thinking;
      else if (delta.type === "input_json_delta" && typeof delta.partial_json === "string") block.partial += delta.partial_json;
    } else if (d.type === "content_block_stop" && open.has(blockKey(d.index))) {
      out.blocks.push(closeBlock(open.get(blockKey(d.index))));
      open.delete(blockKey(d.index));
    } else if (d.type === "message_delta") {
      if (d.delta && d.delta.stop_reason) out.stop = d.delta.stop_reason;
      const said = reportedCounts(d.usage || {});
      if (said) out.usage = { ...out.usage, ...said };
    } else if (d.type === "error") {
      out.error = d.error || d;
    }
  }
  // Blocks still open when the stream ended are shown as far as they got.
  for (const block of open.values()) out.blocks.push(closeBlock(block));
  return out;
}

function closeBlock(block) {
  const { partial, ...rest } = block;
  if (partial) {
    const input = parseJson(partial);
    rest.input = input instanceof Error ? partial : input;
  }
  return anthropicBlock(rest);
}

function anthropicDocument(doc) {
  if (doc && doc.type === "error") return { blocks: [], stop: null, usage: null, model: null, error: doc.error || doc };
  // `/v1/messages/count_tokens` answers with the count and nothing else; it
  // is a whole answer, not a message that came back empty.
  if (doc && doc.content === undefined && typeof doc.input_tokens === "number") {
    return { blocks: [], stop: null, usage: { input_tokens: doc.input_tokens }, model: null, error: null, counted: true };
  }
  return {
    blocks: anthropicContent(doc.content),
    stop: doc.stop_reason || null,
    usage: doc.usage || null,
    model: doc.model || null,
    error: doc.error || null,
  };
}

function foldOpenaiStream(frames) {
  const out = { blocks: [], stop: null, usage: null, model: null, error: null, events: new Map(), malformed: 0 };
  let reasoning = "";
  let content = "";
  // By index, and started once named, as the router's own decoder takes them.
  const calls = new Map();
  let last = null;
  /// Slot an unnumbered call goes in next; kept rather than found again,
  /// which a stream of thousands of them would pay for each time.
  let next = 0;
  for (const frame of frames) {
    if (frame.data.trim() === "[DONE]") {
      out.events.set("[DONE]", 1);
      continue;
    }
    const d = parseJson(frame.data);
    if (d instanceof Error || !d) {
      out.malformed++;
      continue;
    }
    out.events.set("chunk", (out.events.get("chunk") || 0) + 1);
    if (d.error) out.error = d.error;
    if (d.model) out.model = d.model;
    // vLLM gives the cached tokens in the first and the last count alone.
    if (d.usage) out.usage = { ...out.usage, ...Object.fromEntries(Object.entries(d.usage).filter(([, count]) => count !== null)) };
    for (const choice of d.choices || []) {
      const delta = choice.delta || {};
      reasoning += delta.reasoning_content || delta.reasoning || "";
      content += delta.content || "";
      for (const call of delta.tool_calls || []) {
        const fn = call.function || {};
        const id = typeof call.id === "string" ? call.id : null;
        const name = typeof fn.name === "string" ? fn.name : null;
        let slot = Number.isInteger(call.index) ? call.index : null;
        // Unnumbered: a delta with neither id nor name continues the latest
        // call; anything else is a new one after it.
        if (slot === null) slot = last !== null && id === null && name === null ? last : next;
        last = slot;
        if (Number.isInteger(slot) && slot >= next) next = slot + 1;
        if (!calls.has(slot)) calls.set(slot, { id: null, function: { name: null, arguments: "" } });
        const entry = calls.get(slot);
        if (entry.id === null) entry.id = id;
        if (entry.function.name === null) entry.function.name = name;
        if (typeof fn.arguments === "string") entry.function.arguments += fn.arguments;
      }
      if (choice.finish_reason) out.stop = choice.finish_reason;
    }
  }
  if (reasoning) out.blocks.push({ kind: "thinking", text: reasoning });
  if (content) out.blocks.push({ kind: "text", text: content });
  for (const slot of [...calls.keys()].sort((a, b) => a - b)) out.blocks.push(openaiCall(calls.get(slot)));
  return out;
}

function openaiDocument(doc) {
  const choices = Array.isArray(doc.choices) ? doc.choices : [];
  const choice = choices[0];
  return {
    blocks: choice && choice.message ? openaiMessage(choice.message) : [],
    stop: choice ? choice.finish_reason || null : null,
    usage: doc.usage || null,
    model: doc.model || null,
    error: doc.error || null,
    // The router relays the first choice, so that is the one shown; say when
    // the backend sent more.
    choices: choices.length,
  };
}

/// How much of the prompt the backend read from its cache, in the fields
/// either dialect names it by; nothing when it reported neither.
function cacheFact(usage) {
  const cache = cacheCounts(usage);
  if (!cache) return null;
  const { read, prompt } = cache;
  // A backend that contradicts itself is worth saying so about, rather than
  // quoting a share above the whole: vLLM has over-reported cached tokens
  // in disaggregated prefill/decode more than once.
  if (read > prompt) {
    return fact("Prompt cache", h("span", { class: "error-text" },
      `The backend reported ${fmt.int(read)} tokens read from cache out of a prompt of ${fmt.int(prompt)}, which cannot both be true.`));
  }
  return fact("Prompt cache", [
    h("strong", null, fmt.pct(read / prompt)),
    ` of the prompt was read from cache (${fmt.int(read)} of ${fmt.int(prompt)} tokens).`,
    " Cache prefix says where it stopped.",
  ]);
}

/// Cached and total prompt tokens out of a recorded `usage`, in whichever
/// dialect and under whichever name the backend wrote them; null when it
/// wrote none, which is not the same as a cache that never hit.
///
/// The two dialects disagree about the main count, and telling them apart is
/// the whole of this: Anthropic's `input_tokens` EXCLUDES what was cached,
/// while `prompt_tokens` everywhere else INCLUDES it — LiteLLM even sends
/// Anthropic's field names beside an inclusive `prompt_tokens`. The presence
/// of `input_tokens` is what decides, as LiteLLM's own reader does.
function cacheCounts(usage) {
  if (!usage || typeof usage !== "object") return null;
  const details = usage.prompt_tokens_details || {};
  const num = (...values) => {
    const found = values.filter((v) => typeof v === "number");
    return found.length ? Math.max(...found) : null;
  };
  const read = num(usage.cache_read_input_tokens, details.cached_tokens,
    usage.prompt_cache_hit_tokens, usage.cached_tokens);
  const write = num(usage.cache_creation_input_tokens, details.cache_write_tokens,
    details.created_cache_tokens, details.cache_creation_tokens,
    nestedCreation(usage.cache_creation));
  if (read === null && write === null) return null;
  if (typeof usage.input_tokens === "number") {
    // Anthropic: the parts are disjoint, so the prompt is their sum.
    const prompt = usage.input_tokens + (read || 0) + (write || 0);
    return prompt ? { read: read || 0, prompt, dialect: "anthropic" } : null;
  }
  // Everywhere else: the cached tokens are already inside prompt_tokens.
  const prompt = usage.prompt_tokens;
  return typeof prompt === "number" && prompt
    ? { read: read || 0, prompt, dialect: "openai" }
    : null;
}

/// The per-lifetime breakdown Anthropic sends beside the flat total.
function nestedCreation(creation) {
  if (!creation || typeof creation !== "object") return null;
  const counts = Object.values(creation).filter((v) => typeof v === "number");
  return counts.length ? counts.reduce((a, b) => a + b, 0) : null;
}

/// Usage fields as the backend named them; nested counts are dotted.
function usageText(usage) {
  const parts = [];
  const walk = (value, path) => {
    if (value !== null && typeof value === "object") {
      for (const [key, inner] of Object.entries(value)) walk(inner, path ? `${path}.${key}` : key);
    } else if (value !== null && value !== undefined) {
      parts.push(`${path} ${typeof value === "number" ? fmt.int(value) : value}`);
    }
  };
  walk(usage, "");
  return h("span", { class: "mono" }, parts.join(", "));
}

// ---------------------------------------------------------------- meta

function metaView(exchange) {
  const m = exchange.meta;
  if (!m) return banner("meta.json does not read as JSON; Raw shows it as recorded.", "info");
  const headers = (map) => table(["Header", "Value"], Object.entries(map || {}).map(([name, value]) =>
    h("tr", { "data-key": `response:${name}` }, h("td", { class: "mono nowrap" }, name), h("td", { class: "mono wrap-anywhere" }, value))),
  { empty: "None recorded." });
  const sent = table(["Header", "Value", "From"], (m.request_headers || []).map((x) =>
    h("tr", { "data-key": `sent:${x.name}` },
      h("td", { class: "mono nowrap" }, x.name),
      h("td", { class: "mono wrap-anywhere" }, x.value),
      h("td", null, kindBadge(x.source)))),
  { empty: "None recorded." });
  const shown = new Set(["request_headers", "dropped_headers", "response_headers"]);
  return [
    table(["Field", "Value"], Object.entries(m).filter(([key]) => !shown.has(key)).map(([key, value]) =>
      h("tr", { "data-key": `field:${key}` }, h("td", { class: "mono nowrap" }, key), h("td", { class: "mono wrap-anywhere" }, typeof value === "string" ? value : JSON.stringify(value))))),
    h("h3", null, "Request headers, as the backend received them"),
    h("p", { class: "note" }, "Every header the backend saw. ",
      h("code", null, "transport"), " is what the HTTP client frames the request with; ",
      h("code", null, "credential"), " and forced ", h("code", null, "backend"),
      " values may be secrets and are never written to disk."),
    sent,
    (m.dropped_headers || []).length ? [
      h("h3", null, "Headers the backend never saw"),
      h("p", { class: "note" }, "The client sent these; the backend saw none of them. What this backend's configuration decided comes first: ",
        h("code", null, "drop_headers"), ", a value its ", h("code", null, "headers"),
        " replaced, and what its ", h("code", null, "kind"),
        " does not take. The rest go on every request whatever the configuration says."),
      table(["Header", "Value", "Why"], [...m.dropped_headers].sort(byDropReason).map((x) =>
        h("tr", { "data-key": `dropped:${x.name}` },
          h("td", { class: "mono nowrap" }, x.name),
          h("td", { class: "mono wrap-anywhere" }, x.value),
          h("td", null, CHOSEN_DROPS.includes(x.reason) ? badge(dropLabel(x.reason), "info") : kindBadge(dropLabel(x.reason)))))),
    ] : null,
    h("h3", null, "Response headers"),
    headers(m.response_headers),
  ];
}

/// Drops a backend's configuration decided, which is what someone reading
/// this table came for; the others happen to every request.
const CHOSEN_DROPS = ["drop_headers", "overridden", "backend_kind"];

function byDropReason(a, b) {
  const rank = (x) => (CHOSEN_DROPS.includes(x.reason) ? CHOSEN_DROPS.indexOf(x.reason) : CHOSEN_DROPS.length);
  return rank(a) - rank(b) || a.name.localeCompare(b.name);
}

/// Why a header the client sent did not reach the backend. A reason this
/// console does not know yet is shown as `meta.json` names it.
function dropLabel(reason) {
  if (reason === "client_credential") return "client credential";
  if (reason === "backend_kind") return "backend kind";
  if (reason === "overridden") return "headers";
  return String(reason);
}

// ---------------------------------------------------------------- helpers

/// A `<details>` whose body is built the first time it opens.
function lazyDetails(props, summary, build, open) {
  const el = h("details", props, h("summary", null, summary));
  const body = h("div", { class: "item-body" });
  el.append(body);
  let built = false;
  const fill = () => {
    if (built || !el.open) return;
    built = true;
    append(body, [build()]);
  };
  el.addEventListener("toggle", fill);
  if (open) {
    el.open = true;
    fill();
  }
  return el;
}

/// Short values on one line, longer ones indented in a block.
function jsonValue(value, needle) {
  const line = JSON.stringify(value);
  if (line === undefined) return "";
  return line.length <= 100 ? marked(line, inJson(needle)) : jsonPre(value, needle);
}

function jsonPre(value, needle) {
  return capPre(JSON.stringify(value, null, 2) ?? "", inJson(needle));
}

/// The Find text as it reads inside a JSON string: Find searches the values,
/// where a quote or a backslash is not escaped.
function inJson(needle) {
  return JSON.stringify(needle).slice(1, -1);
}

function firstLine(text) {
  const line = String(text || "").split("\n").find((l) => l.trim()) || "";
  return line.length > 160 ? `${line.slice(0, 160)}…` : line;
}

function byteSize(value) {
  const text = typeof value === "string" ? value : JSON.stringify(value);
  return text === undefined ? 0 : utf8.encode(text).length;
}
