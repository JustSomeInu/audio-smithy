/*
 * recovery.js — crash recovery for both modes. Once a second the work is compared with what
 * was last stored, and stored again if it changed; recovery.rs keeps the files. After a crash
 * the next start offers to restore it.
 *
 * Audio is stored as "roots", each written once in small blocks. A buffer is a layout: a list
 * of pieces of roots. Edits only add a root for the few samples they really changed
 * (AudioBufferUtils.derived), so a cut in an hour of audio costs a few hundred bytes.
 */
(function (global) {
  "use strict";

  const { L, Ln, decimal, dateTime, clockTime } = window.I18n;

  const AB = global.AudioBufferUtils;
  const { formatTime } = AB;
  const R = AE.recovery;

  const BLOCK = 1 << 18;        // samples per channel; the same in recovery.rs
  const TICK_MS = 1000;
  const RETRY_MS = 30000;       // after a failure, e.g. a full disk
  const UNDO_BYTES = 1e9;       // stored audio kept although only the history may still need it

  const $ = (id) => document.getElementById(id);
  const editor = global.editor;
  const advanced = global.Advanced;
  const flash = (text, kind) => (advanced.active ? advanced : editor).flash(text, kind);

  let on = false;
  let paused = true;            // until the user has answered the offer
  let saving = null;            // promise of the save in progress
  let started = false;          // there was work; from then on every state is stored
  let last = null;              // signature of the stored state
  let savedAt = null;
  let failure = null;           // why the last attempt failed
  let retryAt = 0;

  // ------------------------------------------------------------------------
  // Layouts
  // ------------------------------------------------------------------------

  let layouts = new WeakMap();  // AudioBuffer -> [{ root, from, frames }]
  let stored = new Map();       // id -> root, for roots on disk; least recently used first

  const weak = (o) => (global.WeakRef ? new WeakRef(o) : { deref: () => o });
  const newId = () => [...crypto.getRandomValues(new Uint8Array(16))].map((b) => b.toString(16).padStart(2, "0")).join("");
  const bytesOf = (root) => root.frames * root.channels * 4;

  /** Audio to be stored: `frames` samples of `buffer` from `at`. Never keeps the buffer alive. */
  const newRoot = (buffer, at, frames) =>
    ({ id: newId(), source: weak(buffer), at, frames, channels: buffer.numberOfChannels });
  const whole = (buffer) => [{ root: newRoot(buffer, 0, buffer.length), from: 0, frames: buffer.length }];

  function layoutOf(buffer) {
    let layout = layouts.get(buffer);
    if (!layout) layouts.set(buffer, (layout = whole(buffer)));
    return layout;
  }

  AB.onDerived = (out, parts) => {
    if (!on) return;
    const layout = [];
    let at = 0;
    for (const [source, from, to] of parts) {
      if (to <= from) continue;
      if (source) {
        let start = 0; // of the piece in `source`
        for (const p of layoutOf(source)) {
          const a = Math.max(from, start);
          const b = Math.min(to, start + p.frames);
          if (b > a) layout.push({ root: p.root, from: p.from + a - start, frames: b - a });
          start += p.frames;
        }
      } else {
        layout.push({ root: newRoot(out, at, to - from), from: 0, frames: to - from });
      }
      at += to - from;
    }
    if (at === out.length) layouts.set(out, layout);
  };

  async function upload(root, buffer) {
    for (let block = 0, from = 0; from < root.frames; block++, from += BLOCK) {
      const n = Math.min(BLOCK, root.frames - from);
      const data = new Float32Array(n * root.channels);
      for (let c = 0; c < root.channels; c++) {
        data.set(buffer.getChannelData(c).subarray(root.at + from, root.at + from + n), c * n);
      }
      await R.writeAudio(root.id, root, block, new Uint8Array(data.buffer)); // lets the UI breathe, too
      if (!on) throw new Error("turned off");
    }
    stored.set(root.id, root);
  }

  /** Make sure all audio of a buffer is on disk. Resolves to its layout. */
  async function store(buffer) {
    let todo = [];
    let layout = layoutOf(buffer);
    const collect = () => {
      const roots = new Set(layout.map((p) => p.root).filter((r) => !stored.has(r.id)));
      todo = [...roots].map((root) => [root, root.source && root.source.deref()]);
    };
    collect();
    const cost = todo.reduce((sum, [root]) => sum + root.frames, 0);
    // The older audio may be gone from memory, or be far more than what is left of it.
    if (todo.some(([, source]) => !source) || cost > 2 * buffer.length) {
      layouts.set(buffer, (layout = whole(buffer)));
      collect();
    }
    for (const [root, source] of todo) await upload(root, source);
    return layout;
  }

  // ------------------------------------------------------------------------
  // The state to store
  // ------------------------------------------------------------------------

  const keys = new WeakMap(); // AudioBuffer -> name in the project file
  let keyCount = 0;
  let opened = null;          // { buffer, name } as it was when Simple Mode's file was opened
  let firstTracks = null;     // Advanced Mode's tracks before any change

  function capture() {
    const s = editor.state;
    const a = advanced.state;
    const name = $("filename").value;
    const buffers = new Map();
    const key = (buffer) => {
      if (!keys.has(buffer)) keys.set(buffer, `a${++keyCount}`);
      buffers.set(keys.get(buffer), buffer);
      return keys.get(buffer);
    };
    const simple = s.buffer && { audio: key(s.buffer), source: s.sourceInfo, markers: s.markers, tags: s.tags };
    const tracks = a.tracks.map((t) => ({
      ...t,
      clips: t.clips.map(({ buffer, ...clip }) => ({ ...clip, audio: key(buffer) })),
    }));
    const mode = advanced.active ? "advanced" : "simple";
    const content = { mode, name, simple, advanced: tracks.length ? { tracks } : null };

    // Merely opening a file is no work yet.
    const list = JSON.stringify(tracks);
    if (s.buffer && !s.undoStack.length && !s.redoStack.length && (!opened || opened.buffer !== s.buffer)) {
      opened = { buffer: s.buffer, name };
    }
    if (!tracks.length) firstTracks = null;
    else if (firstTracks === null) firstTracks = list;
    const work =
      !!(s.buffer && (s.unsaved || s.undoStack.length || s.redoStack.length || (opened && opened.name !== name))) ||
      !!(tracks.length && (a.undo.length || a.redo.length || firstTracks !== list));
    started = started || work;
    return { content, buffers, signature: `${started} ${JSON.stringify(content)}` };
  }

  function describe({ content, buffers }) {
    const { mode, name, simple, advanced: adv } = content;
    const clips = adv ? adv.tracks.flatMap((t) => t.clips) : [];
    return {
      name,
      mode,
      savedAt: Date.now(),
      simple: simple && { seconds: buffers.get(simple.audio).duration, markers: simple.markers.length },
      advanced: adv && {
        tracks: adv.tracks.length,
        clips: clips.length,
        seconds: clips.reduce((end, c) => Math.max(end, c.start + c.duration), 0),
      },
    };
  }

  async function write(state) {
    const files = {};
    const audio = {};
    const used = new Set();
    const { content, buffers } = state;
    // Read now, with the content: storing the audio can take a while.
    const playheads = [editor.state.playhead, advanced.state.playhead];
    const { activeId, nextId } = advanced.state;
    for (const [key, buffer] of buffers) {
      const layout = await store(buffer);
      for (const { root } of layout) {
        files[root.id] = { channels: root.channels, frames: root.frames };
        used.add(root.id);
        stored.delete(root.id);
        stored.set(root.id, root); // most recently used
      }
      audio[key] = {
        channels: buffer.numberOfChannels,
        rate: buffer.sampleRate,
        frames: buffer.length,
        pieces: layout.map((p) => [p.root.id, p.from, p.frames]),
      };
    }
    if (!started) return;
    await R.save(JSON.stringify({
      empty: !content.simple && !content.advanced,
      summary: describe(state),
      files,
      audio,
      ...content,
      simple: content.simple && { ...content.simple, playhead: playheads[0] },
      advanced: content.advanced && { ...content.advanced, activeId, nextId, playhead: playheads[1] },
    }));
    savedAt = new Date();

    // Undo may bring older audio back, but not at any price.
    let spare = UNDO_BYTES;
    const keep = [...stored.values()].reverse().filter((r) => used.has(r.id) || (spare -= bytesOf(r)) >= 0);
    if (keep.length < stored.size) await prune(keep.map((r) => r.id));
  }

  /** Resolves to true if anything was deleted. */
  async function prune(keep) {
    const before = stored.size;
    const left = new Set(await R.prune(keep));
    for (const id of [...stored.keys()]) if (!left.has(id)) stored.delete(id);
    return stored.size < before;
  }

  async function save(state) {
    try {
      try {
        await write(state);
      } catch (e) {
        // Make room, and find out what is really there. Then try once more.
        if (!on || !(await prune([]))) throw e;
        await write(state);
      }
      last = state.signature;
      if (failure) flash(L("Crash recovery is working again"), "ok");
      failure = null;
    } catch (e) {
      if (!on) return;
      retryAt = Date.now() + RETRY_MS;
      if (!failure) {
        console.error(e);
        flash(L("Crash recovery is on hold: {e}. You can go on editing.", { e: e.message }), "error");
      }
      failure = e.message;
    }
  }

  async function tick(force = false) {
    if (saving && !force) return;
    while (saving) await saving;
    if (!on || (!force && (paused || Date.now() < retryAt))) return;
    // Halfway through an effect or a drag, the tracks are not in a state to go back to.
    if (!force && (!$("adv-busy").hidden || (advanced.state.drag && advanced.state.drag.before))) return;
    const state = capture();
    if (state.signature === last || (!state.buffers.size && !started)) return;
    await (saving = save(state).finally(() => (saving = null)));
  }

  // ------------------------------------------------------------------------
  // Restoring
  // ------------------------------------------------------------------------

  /** Restore a crashed session. Resolves to the seconds of audio that were damaged and are now silent. */
  async function restore(id, onProgress = () => {}) {
    const project = JSON.parse(await R.open(id)); // from here on it is this app's own copy
    try {
      const buffers = {};
      const found = new WeakMap();
      const roots = {};
      for (const [rootId, spec] of Object.entries(project.files)) roots[rootId] = { id: rootId, ...spec, uses: [] };
      for (const [key, a] of Object.entries(project.audio)) {
        const buffer = (buffers[key] = AB.makeBuffer(a.channels, a.frames, a.rate));
        let at = 0;
        for (const [rootId, from, frames] of a.pieces) {
          roots[rootId].uses.push({ buffer, at, from, frames });
          at += frames;
        }
        found.set(buffer, a.pieces.map(([rootId, from, frames]) => ({ root: roots[rootId], from, frames })));
      }

      const total = Object.values(roots).reduce((sum, r) => sum + bytesOf(r), 0);
      let read = 0;
      let lost = 0;
      for (const root of Object.values(roots)) {
        for (let block = 0, start = 0; start < root.frames; block++, start += BLOCK) {
          const n = Math.min(BLOCK, root.frames - start);
          const uses = root.uses.filter((u) => u.from < start + n && u.from + u.frames > start);
          let data = null;
          if (uses.length) data = await R.readAudio(root.id, block).then((d) => new Float32Array(d), () => null);
          for (const u of uses) {
            const a = Math.max(u.from, start);
            const b = Math.min(u.from + u.frames, start + n);
            if (!data) lost += (b - a) / u.buffer.sampleRate;
            else for (let c = 0; c < root.channels; c++) {
              u.buffer.getChannelData(c).set(data.subarray(c * n + a - start, c * n + b - start), u.at + a - u.from);
            }
          }
          read += n * root.channels * 4;
          onProgress(read / total);
        }
      }

      const { simple, advanced: adv } = project;
      const tracks = adv && adv.tracks.map((t) => ({
        ...t,
        clips: t.clips.map(({ audio, ...clip }) => ({ ...clip, buffer: buffers[audio] })),
      }));
      for (const root of Object.values(roots)) delete root.uses; // they would keep the buffers alive
      layouts = found;
      stored = new Map(Object.entries(roots));
      started = true;
      last = null;
      $("filename").value = project.name;
      if (tracks) advanced.show({ ...adv, tracks });
      if (simple) editor.show(buffers[simple.audio], simple);
      editor.state.unsaved = !!simple;
      advanced.setMode(project.mode, false);
      R.prune([]).catch(() => {}); // what the crash left half-written
      return lost;
    } catch (e) {
      await R.release().catch(() => {}); // still there for the next start
      throw e;
    }
  }

  // ------------------------------------------------------------------------
  // Dialogs
  // ------------------------------------------------------------------------

  const dlg = $("recovery-dialog");
  const size = (bytes) => (bytes >= 1e9 ? `${decimal((bytes / 1e9).toFixed(1))} GB` : bytes >= 1e6 ? `${Math.round(bytes / 1e6)} MB` : `${Math.ceil(bytes / 1e3)} KB`);
  const line = (parent, text, className = "") =>
    parent.appendChild(Object.assign(document.createElement("span"), { textContent: text, className }));

  /** Offer the sessions a crash left behind. Resolves when the dialog is closed. */
  function offer({ sessions, folder, recordings = [] }) {
    paused = true;
    dlg.innerHTML = `
      <form method="dialog">
        <div class="dlg-head">
          <h2 class="dlg-title">Restore Unsaved Work?</h2>
          <span class="dlg-target">The app did not close normally</span>
        </div>
        <div class="dlg-body">
          <div class="rc-list"></div>
          <p class="dlg-note" role="status"></p>
        </div>
        <div class="dlg-foot">
          <button type="submit" class="btn" title="Nothing is deleted. The next start asks again.">Decide later</button>
        </div>
      </form>`;
    window.I18n.translate(dlg);
    const list = dlg.querySelector(".rc-list");
    const note = dlg.querySelector(".dlg-note");
    const say = (text, kind = "") => {
      note.textContent = text;
      note.className = `dlg-note ${kind}`;
    };
    if (sessions.length) say(L("Kept in {folder}", { folder }));
    let busy = false;

    async function run(row, action) {
      busy = true;
      const buttons = [...dlg.querySelectorAll("button")];
      const enabled = buttons.filter((b) => !b.disabled);
      for (const b of enabled) b.disabled = true;
      try {
        return await action();
      } catch (e) {
        console.error(e);
        say(e.message, "error");
        global.Desktop.reportIn(dlg, e.english || e.message, "crash recovery");
        return null;
      } finally {
        busy = false;
        for (const b of enabled) b.disabled = false;
      }
    }

    /** Run the action of a "Discard" button on its second click. */
    function twice(button, action) {
      button.addEventListener("click", () => {
        if (button.dataset.sure) return action();
        button.dataset.sure = "1";
        button.textContent = L("Delete for good?");
        button.addEventListener("blur", () => {
          delete button.dataset.sure;
          button.textContent = L("Discard");
        }, { once: true });
      });
    }

    function somethingOpen() {
      const open = !!editor.state.buffer || advanced.state.tracks.some((t) => t.clips.length);
      if (open) say(L("Audio is already open here. Quit and start the app again to restore this work."), "error");
      return open;
    }

    sessions.sort((a, b) => ((b.summary || {}).savedAt || 0) - ((a.summary || {}).savedAt || 0));
    for (const s of sessions) {
      const row = document.createElement("div");
      row.className = "rc-row";
      row.innerHTML = `
        <div class="rc-text"><b></b></div>
        <button type="button" class="btn small" data-act="discard">Discard</button>
        <button type="button" class="btn small primary" data-act="restore">Restore</button>`;
      window.I18n.translate(row);
      const text = row.querySelector(".rc-text");
      const [discard, start] = row.querySelectorAll("button");
      const info = s.summary;
      text.firstChild.textContent = s.damaged ? L("Unreadable recovery file") : info.name || L("untitled");
      if (s.damaged) {
        line(text, L("It is damaged, so this work can't be restored."), "bad");
        line(text, `${s.path} · ${size(s.bytes)}`, "rc-path");
        start.disabled = true;
      } else {
        const { simple, advanced: adv } = info;
        if (simple) line(text, `${L("Simple")} · ${formatTime(simple.seconds)}${simple.markers ? ` · ${Ln(simple.markers, "{n} marker", "{n} markers")}` : ""}`);
        if (adv) line(text, `${L("Advanced")} · ${formatTime(adv.seconds)} · ${Ln(adv.tracks, "{n} track", "{n} tracks")}, ${Ln(adv.clips, "{n} clip", "{n} clips")}`);
        line(text, `${L("Saved {time}", { time: dateTime(info.savedAt) })} · ${size(s.bytes)}`);
        if (s.missing) line(text, Ln(s.missing, "{n} audio file missing or damaged. Those parts will be silent.", "{n} audio files missing or damaged. Those parts will be silent."), "bad");
      }
      twice(discard, async () => {
        if ((await run(row, () => R.discard(s.id).then(() => true))) === null) return;
        row.remove();
        if (!list.children.length) dlg.close();
      });
      start.addEventListener("click", async () => {
        if (somethingOpen()) return;
        const lost = await run(row, () => restore(s.id, (p) => say(L("Restoring… {pct}%", { pct: Math.round(p * 100) }))));
        if (lost === null) return;
        dlg.close();
        if (lost) flash(L("Restored, but {time} of audio was damaged and is silent now", { time: formatTime(lost) }), "error");
        else flash(L("Restored {name}", { name: info.name || L("untitled") }), "ok");
      });
      list.appendChild(row);
    }

    for (const r of recordings) {
      const row = document.createElement("div");
      row.className = "rc-row";
      row.innerHTML = `
        <div class="rc-text"><b>Recording</b></div>
        <button type="button" class="btn small" data-act="discard">Discard</button>
        <button type="button" class="btn small primary" data-act="restore">Restore</button>`;
      window.I18n.translate(row);
      const text = row.querySelector(".rc-text");
      const [discard, start] = row.querySelectorAll("button");
      line(text, `${L("Microphone")} · ${formatTime(r.frames / r.rate)}`);
      line(text, `${L("Saved {time}", { time: dateTime(r.saved_at) })} · ${size(r.frames * r.channels * 4)}`);
      twice(discard, async () => {
        if ((await run(row, () => AE.recording.discard(r.id).then(() => true))) === null) return;
        row.remove();
        if (!list.children.length) dlg.close();
      });
      start.addEventListener("click", async () => {
        if (somethingOpen()) return;
        say(L("Restoring…"));
        if ((await run(row, async () => {
          await global.Recorder.open(await AE.recording.claim(r.id));
          return true;
        })) === null) return;
        dlg.close();
        flash(L("Restored the recording"), "ok");
      });
      list.appendChild(row);
    }

    return new Promise((resolve) => {
      const stay = (e) => busy && e.preventDefault();
      dlg.addEventListener("cancel", stay);
      dlg.addEventListener("close", () => {
        dlg.removeEventListener("cancel", stay);
        paused = false;
        resolve();
      }, { once: true });
      dlg.showModal();
      (list.querySelector('[data-act="restore"]:not(:disabled)') || dlg.querySelector(".dlg-foot button")).focus();
    });
  }

  async function setOn(value) {
    on = value;
    AE.setPreferences({ crash_recovery: value }).catch(() => {});
    last = null;
    retryAt = 0;
    if (value) return;
    failure = null;
    savedAt = null;
    await saving;
    layouts = new WeakMap();
    stored = new Map();
    await R.clear();
  }

  async function openSettings() {
    dlg.innerHTML = `
      <form method="dialog">
        <div class="dlg-head">
          <h2 class="dlg-title">Crash Recovery</h2>
        </div>
        <div class="dlg-body">
          <label class="bt-check"><input type="checkbox" id="rc-on"> Keep a recovery copy of unsaved work</label>
          <p class="rc-text-block">If the app or the computer stops unexpectedly, the next start offers to restore what you were
            working on. The copy is deleted when you quit the app normally. It does not replace exporting.</p>
          <div class="rc-facts">
            <span>Kept in</span><span class="rc-path" data-f="folder"></span>
            <span>Now</span><span data-f="now"></span>
            <span>Space used</span><span data-f="space"></span>
            <span>Waiting</span><span data-f="waiting"></span>
          </div>
        </div>
        <div class="dlg-foot">
          <button type="button" class="btn" data-act="show" hidden>Show waiting work…</button>
          <button type="submit" class="btn primary">Close</button>
        </div>
      </form>`;
    window.I18n.translate(dlg);
    const fact = (name, text) => (dlg.querySelector(`[data-f="${name}"]`).textContent = text);
    const box = $("rc-on");
    const show = dlg.querySelector('[data-act="show"]');
    let listing = null;
    async function refresh() {
      if (!dlg.open) return;
      box.checked = on;
      fact("now", !on ? L("Off. Unsaved work is lost if the app stops unexpectedly.")
        : failure ? L("On hold: {e}", { e: failure })
        : savedAt ? L("Saved at {time}", { time: clockTime(savedAt) })
        : L("Nothing to save yet"));
      try {
        listing = await R.list();
        fact("folder", listing.folder);
        fact("space", L("{used} of at most {limit} GB", { used: size(listing.bytes), limit: Math.round(listing.limit / 2 ** 30) }));
        const n = listing.sessions.length;
        fact("waiting", n ? Ln(n, "{n} unfinished session, offered at the next start", "{n} unfinished sessions, offered at the next start") : L("None"));
        show.hidden = !n;
      } catch (e) {
        fact("waiting", e.message);
      }
    }
    box.addEventListener("change", async () => {
      box.disabled = true;
      await setOn(box.checked).catch((e) => flash(e.message, "error"));
      box.disabled = false;
      refresh();
    });
    show.addEventListener("click", () => {
      dlg.close();
      setTimeout(() => offer(listing), 0); // after this dialog's own close event
    });
    dlg.showModal();
    refresh();
    const timer = setInterval(refresh, 1000);
    dlg.addEventListener("close", () => clearInterval(timer), { once: true });
  }

  // ------------------------------------------------------------------------
  // Start
  // ------------------------------------------------------------------------

  async function start() {
    const prefs = await AE.getPreferences();
    on = prefs.crash_recovery !== false;
    const listing = await R.list(true);
    const recordings = await AE.recording.left().catch(() => []);
    if (listing.sessions.length || recordings.length) await offer({ ...listing, recordings });
    paused = false;
    setInterval(tick, TICK_MS);
  }

  /** Store the work now. Resolves to whether there is a complete copy of it. */
  async function saveNow() {
    await tick(true);
    return on && !failure && last !== null;
  }

  const ready = AE.available ? start().catch((e) => console.error("crash recovery:", e)) : Promise.resolve();

  global.Recovery = { openSettings, restore, ready, saveNow };
})(window);
