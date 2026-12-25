/*
 * advanced.js — Advanced Mode: multitrack timeline, clips (move / split /
 * fades), track mixer (mute, solo, gain, pan, colour), FFmpeg effects,
 * stereo meters and offline mixdown export.
 *
 * Simple Mode (editor.js) keeps its own state; this module only takes over
 * when the header toggle is set to ADVANCED.
 *
 * Model (all times in seconds on the project timeline):
 *   track = { id, name, color, mute, solo, gainDb, pan, clips: [clip] }
 *   clip  = { id, name, buffer, offset, duration, start, fadeIn, fadeOut }
 * A clip plays buffer[offset, offset + duration) at `start`. Buffers are never
 * mutated, so history snapshots only copy the small track/clip objects.
 */
(function () {
  "use strict";

  const { L, Ln, N, decimal } = window.I18n;

  const AB = window.AudioBufferUtils;
  const { clamp, formatTime } = AB;

  const HEADER_W = 216;
  const CLIP_BAR = 16;          // px: clip title strip (drag to move)
  const FADE_HIT = 7;           // px: fade handle hit radius
  const SNAP_PX = 6;
  const MICRO_FADE = 0.005;     // 5 ms click guard at splice points
  const HISTORY_LIMIT = 100;
  const MAX_PPS = 40000;        // px per second at full zoom
  const MAX_SCROLL_WIDTH = 4_000_000;
  const EPS = 1e-6;
  const EDGE = 0.001;           // 1 ms: treat closer edges as touching (avoids sub-ms slivers)
  const PALETTE = ["#35dc93", "#39e6f9", "#ff9f43", "#ff5fa2", "#9d8cff", "#dff939", "#f9e039", "#ff6b6b"];
  const TICK_STEPS = [
    0.001, 0.002, 0.005, 0.01, 0.02, 0.05, 0.1, 0.2, 0.5,
    1, 2, 5, 10, 15, 30, 60, 120, 300, 600, 900, 1800, 3600,
  ];

  // ------------------------------------------------------------------------
  // DOM
  // ------------------------------------------------------------------------

  const $ = (id) => document.getElementById(id);
  const el = {
    modeSimple: $("mode-simple"),
    modeAdvanced: $("mode-advanced"),
    filename: $("filename"),
    open: $("adv-open"),
    play: $("adv-play"),
    stop: $("adv-stop"),
    loop: $("adv-loop"),
    meter: $("adv-meter"),
    cut: $("adv-cut"),
    split: $("adv-split"),
    undo: $("adv-undo"),
    redo: $("adv-redo"),
    fx: $("adv-fx"),
    fxMenu: $("adv-fx-menu"),
    zoomIn: $("adv-zoom-in"),
    zoomOut: $("adv-zoom-out"),
    zoomFit: $("adv-zoom-fit"),
    zoomSel: $("adv-zoom-sel"),
    spectrogram: $("adv-spectrogram"),
    exportBtn: $("adv-export"),
    stage: $("adv-stage"),
    addTrack: $("adv-add-track"),
    ruler: $("adv-ruler"),
    tracks: $("adv-tracks"),
    empty: $("adv-empty"),
    hscroll: $("adv-hscroll"),
    hscrollContent: $("adv-hscroll-content"),
    playhead: $("adv-playhead"),
    busy: $("adv-busy"),
    busyText: $("adv-busy-text"),
    tPos: $("adv-t-pos"),
    tSelStart: $("adv-t-sel-start"),
    tSelEnd: $("adv-t-sel-end"),
    tSelLen: $("adv-t-sel-len"),
    tTotal: $("adv-t-total"),
    info: $("adv-info"),
    message: $("adv-message"),
    mixDialog: $("mix-dialog"),
  };

  // ------------------------------------------------------------------------
  // State
  // ------------------------------------------------------------------------

  const S = {
    active: false,
    ctx: null,
    master: null,
    meter: null,

    tracks: [],
    activeId: null,
    nextId: 1,

    pps: 50,        // pixels per second
    fit: true,
    viewStart: 0,   // seconds at the left edge of the lanes
    viewW: 1,       // lane width in CSS px

    playhead: 0,
    selection: null, // { start, end, trackIds: [] }

    playing: false,
    loop: false,
    spectrogram: false, // show the clips as spectrograms
    session: null,

    undo: [],
    redo: [],

    rows: new Map(), // trackId -> row elements
    drag: null,
    exportPrefs: { format: "wav", sampleRate: 48000, quality: window.Formats.firstQuality(), range: "project", tags: {} },
  };

  const uid = () => `n${S.nextId++}`;
  const getTrack = (id) => S.tracks.find((t) => t.id === id);
  const activeTrack = () => getTrack(S.activeId) || null;
  const clipEnd = (c) => c.start + c.duration;
  const projectEnd = () => S.tracks.reduce((m, t) => t.clips.reduce((n, c) => Math.max(n, clipEnd(c)), m), 0);
  const timeToX = (t) => (t - S.viewStart) * S.pps;
  const xToTime = (x) => S.viewStart + x / S.pps;
  const viewDuration = () => S.viewW / S.pps;
  const totalDuration = () => Math.max(projectEnd() * 1.1 + 5, viewDuration());
  const maxViewStart = () => Math.max(0, totalDuration() - viewDuration());
  const fitPps = () => clamp(S.viewW / Math.max(projectEnd() * 1.03, 10), 0.01, MAX_PPS);
  const minPps = () => Math.min(fitPps(), S.viewW / 3600);
  const dbToGain = (db) => Math.pow(10, db / 20);

  function hexA(hex, a) {
    const n = parseInt(hex.slice(1), 16);
    return `rgba(${(n >> 16) & 255}, ${(n >> 8) & 255}, ${n & 255}, ${a})`;
  }

  function effectiveGain(track, anySolo = S.tracks.some((t) => t.solo)) {
    if (track.mute || (anySolo && !track.solo)) return 0;
    return dbToGain(track.gainDb);
  }

  function isTyping() {
    const a = document.activeElement;
    return !!a && (a.tagName === "INPUT" || a.tagName === "TEXTAREA" || a.tagName === "SELECT" || a.isContentEditable);
  }

  let messageTimer = 0;
  function flash(text, kind = "") {
    window.Desktop.report(null);
    el.message.textContent = el.message.title = text;
    el.message.className = `message ${kind}`;
    el.info.classList.toggle("covered", !!text); // in a narrow window they share the place
    clearTimeout(messageTimer);
    if (text) messageTimer = setTimeout(() => flash(""), kind === "error" ? 8000 : 4000);
  }

  /** Something went wrong that is not the user's doing: say so and offer a report. */
  function fail(err, step) {
    console.error(err);
    const text = err.message || String(err);
    flash(text, "error");
    clearTimeout(messageTimer); // stays until the next message, like its button
    window.Desktop.report(err.english || text, step);
  }

  function setBusy(text) {
    el.busy.hidden = !text;
    if (text) el.busyText.textContent = text;
  }

  const peakCache = new WeakMap();
  function peaksFor(buffer) {
    let p = peakCache.get(buffer);
    if (!p) peakCache.set(buffer, (p = new AB.PeakCache(buffer)));
    return p;
  }

  function ensureContext() {
    if (!S.ctx) {
      const Ctx = window.AudioContext || window.webkitAudioContext;
      S.ctx = new Ctx({ latencyHint: "interactive" });
      S.master = S.ctx.createGain();
      S.master.connect(S.ctx.destination);
      S.meter = new window.StereoMeter(S.ctx, el.meter);
      S.master.connect(S.meter.input);
    }
    if (S.ctx.state === "suspended") S.ctx.resume().catch(() => {});
    return S.ctx;
  }

  // ------------------------------------------------------------------------
  // Model helpers
  // ------------------------------------------------------------------------

  function makeTrack(name) {
    const used = new Set(S.tracks.map((t) => t.color));
    const color = PALETTE.find((c) => !used.has(c)) || PALETTE[S.tracks.length % PALETTE.length];
    return { id: uid(), name, color, mute: false, solo: false, gainDb: 0, pan: 0, clips: [] };
  }

  function makeClip(buffer, start, name) {
    return { id: uid(), name, buffer, offset: 0, duration: buffer.duration, start, fadeIn: 0, fadeOut: 0 };
  }

  function sortClips(track) {
    track.clips.sort((a, b) => a.start - b.start);
  }

  function normalizeFades(c) {
    c.fadeIn = clamp(c.fadeIn, 0, c.duration);
    c.fadeOut = clamp(c.fadeOut, 0, c.duration - c.fadeIn);
  }

  /** Copy clip-local range [la, lb) seconds into a fresh AudioBuffer. */
  function extract(clip, la, lb) {
    const b = clip.buffer;
    const sr = b.sampleRate;
    const s0 = clamp(Math.round((clip.offset + la) * sr), 0, b.length);
    const s1 = clamp(Math.round((clip.offset + lb) * sr), s0, b.length);
    const out = AB.makeBuffer(b.numberOfChannels, Math.max(1, s1 - s0), sr);
    for (let c = 0; c < b.numberOfChannels; c++) out.getChannelData(c).set(b.getChannelData(c).subarray(s0, s1));
    if (s1 > s0) AB.derived(out, [[b, s0, s1]]);
    return out;
  }

  /** Linear 5 ms crossfade between original and processed audio at interior edges. */
  function blendEdges(orig, proc, atStart, atEnd) {
    if (orig.length !== proc.length || orig.numberOfChannels !== proc.numberOfChannels) return;
    const n = Math.min(Math.round(proc.sampleRate * MICRO_FADE), Math.floor(proc.length / 2));
    for (let c = 0; c < proc.numberOfChannels; c++) {
      const o = orig.getChannelData(c);
      const p = proc.getChannelData(c);
      for (let i = 0; i < n; i++) {
        const t = (i + 1) / (n + 1);
        if (atStart) p[i] = o[i] * (1 - t) + p[i] * t;
        if (atEnd) {
          const j = p.length - 1 - i;
          p[j] = o[j] * (1 - t) + p[j] * t;
        }
      }
    }
  }

  // ------------------------------------------------------------------------
  // History (structure + clips; live mixer settings are kept on undo)
  // ------------------------------------------------------------------------

  function cloneTracks(tracks) {
    return tracks.map((t) => ({ ...t, clips: t.clips.map((c) => ({ ...c })) }));
  }

  function snapshot() {
    return {
      tracks: cloneTracks(S.tracks),
      activeId: S.activeId,
      selection: S.selection && { ...S.selection, trackIds: [...S.selection.trackIds] },
      playhead: S.playhead,
    };
  }

  function restore(snap) {
    const current = new Map(S.tracks.map((t) => [t.id, t]));
    S.tracks = cloneTracks(snap.tracks).map((t) => {
      const live = current.get(t.id);
      if (!live) return t;
      const { name, color, mute, solo, gainDb, pan } = live;
      return { ...t, name, color, mute, solo, gainDb, pan };
    });
    S.activeId = snap.activeId;
    S.selection = snap.selection && { ...snap.selection, trackIds: [...snap.selection.trackIds] };
    S.playhead = snap.playhead;
    syncRows();
    refreshView();
  }

  /** Replace the whole project, with an empty history (crash recovery). */
  function show({ tracks, activeId, nextId, playhead }) {
    stopPlayback(true);
    Object.assign(S, { tracks, activeId, nextId, playhead, selection: null, undo: [], redo: [] });
    syncRows();
    if (S.active) zoomToFit();
    else S.fit = true;
  }

  function commit(before) {
    S.undo.push(before);
    if (S.undo.length > HISTORY_LIMIT) S.undo.shift();
    S.redo.length = 0;
  }

  function pushHistory() {
    commit(snapshot());
  }

  function undo() {
    if (!S.undo.length) return;
    stopPlayback(true);
    S.redo.push(snapshot());
    restore(S.undo.pop());
    flash(L("Undo"));
  }

  function redo() {
    if (!S.redo.length) return;
    stopPlayback(true);
    S.undo.push(snapshot());
    restore(S.redo.pop());
    flash(L("Redo"));
  }

  // ------------------------------------------------------------------------
  // Track rows (DOM)
  // ------------------------------------------------------------------------

  const fmtGain = (db) => `${db > 0 ? "+" : db < 0 ? "−" : "±"}${decimal(Math.abs(db).toFixed(1))} dB`;
  const fmtPan = (p) => (p === 0 ? "C" : p < 0 ? `L${Math.abs(p)}` : `R${p}`);

  function buildRow(track) {
    const root = document.createElement("div");
    root.className = "track";
    root.dataset.id = track.id;
    root.innerHTML = `
      <div class="track-header">
        <div class="th-row">
          <input type="color" class="track-color" aria-label="Track colour">
          <input type="text" class="track-name" spellcheck="false" aria-label="Track name">
          <button class="track-del" aria-label="Delete track" data-tip="Delete track">×</button>
        </div>
        <div class="th-row">
          <button class="ms-btn mute" aria-pressed="false" data-tip="Mute">M</button>
          <button class="ms-btn solo" aria-pressed="false" data-tip="Solo">S</button>
          <span class="th-info info"></span>
        </div>
        <div class="th-row">
          <span class="th-label">Gain</span>
          <input type="range" class="gain" min="-24" max="12" step="0.5" aria-label="Track gain">
          <span class="th-value gain-val"></span>
        </div>
        <div class="th-row">
          <span class="th-label">Pan</span>
          <input type="range" class="pan" min="-100" max="100" step="1" aria-label="Track pan">
          <span class="th-value pan-val"></span>
        </div>
      </div>
      <div class="track-lane"><canvas></canvas></div>`;
    window.I18n.translate(root);

    const q = (s) => root.querySelector(s);
    const row = {
      root,
      header: q(".track-header"),
      lane: q(".track-lane"),
      canvas: q("canvas"),
      color: q(".track-color"),
      name: q(".track-name"),
      del: q(".track-del"),
      mute: q(".mute"),
      solo: q(".solo"),
      info: q(".th-info"),
      gain: q(".gain"),
      gainVal: q(".gain-val"),
      pan: q(".pan"),
      panVal: q(".pan-val"),
    };
    const t = () => getTrack(track.id);

    row.header.addEventListener("pointerdown", (e) => {
      if (!e.target.closest("input, button")) setActive(track.id);
    });
    row.name.addEventListener("change", () => {
      const tr = t();
      if (tr) tr.name = row.name.value.trim() || tr.name;
      row.name.value = tr ? tr.name : row.name.value;
      drawAll();
    });
    row.name.addEventListener("keydown", (e) => {
      if (e.key === "Enter" || e.key === "Escape") row.name.blur();
    });
    row.color.addEventListener("input", () => {
      const tr = t();
      if (!tr) return;
      tr.color = row.color.value;
      updateRow(tr);
      drawAll();
    });
    row.color.addEventListener("change", () => row.color.blur());
    row.del.addEventListener("click", () => deleteTrack(track.id));
    row.mute.addEventListener("click", () => {
      const tr = t();
      tr.mute = !tr.mute;
      mixerChanged();
    });
    row.solo.addEventListener("click", () => {
      const tr = t();
      tr.solo = !tr.solo;
      mixerChanged();
    });
    row.gain.addEventListener("input", () => {
      t().gainDb = Number(row.gain.value);
      mixerChanged();
    });
    row.gain.addEventListener("dblclick", () => {
      t().gainDb = 0;
      mixerChanged();
    });
    row.pan.addEventListener("input", () => {
      t().pan = Number(row.pan.value);
      mixerChanged();
    });
    row.pan.addEventListener("dblclick", () => {
      t().pan = 0;
      mixerChanged();
    });
    // Hand the keyboard back to the editor after using a slider with the mouse.
    for (const r of [row.gain, row.pan]) r.addEventListener("pointerup", () => setTimeout(() => r.blur(), 0));

    return row;
  }

  function updateRow(track) {
    const row = S.rows.get(track.id);
    if (!row) return;
    const anySolo = S.tracks.some((t) => t.solo);
    row.root.style.setProperty("--track-color", track.color);
    row.header.style.setProperty("--track-color", track.color);
    row.root.classList.toggle("active", track.id === S.activeId);
    row.root.classList.toggle("silenced", effectiveGain(track, anySolo) === 0);
    if (document.activeElement !== row.name) row.name.value = track.name;
    row.color.value = track.color;
    row.mute.setAttribute("aria-pressed", String(track.mute));
    row.solo.setAttribute("aria-pressed", String(track.solo));
    row.gain.value = track.gainDb;
    row.gainVal.textContent = fmtGain(track.gainDb);
    row.pan.value = track.pan;
    row.panVal.textContent = fmtPan(track.pan);
    const first = track.clips[0];
    row.info.textContent = first
      ? `${Ln(track.clips.length, "{n} clip", "{n} clips")} · ${decimal((first.buffer.sampleRate / 1000).toFixed(1))}k`
      : L("empty");
  }

  /** Make the DOM rows match S.tracks (order, additions, removals). */
  function syncRows() {
    const ids = new Set(S.tracks.map((t) => t.id));
    for (const [id, row] of S.rows) {
      if (!ids.has(id)) {
        row.root.remove();
        S.rows.delete(id);
      }
    }
    for (const track of S.tracks) {
      let row = S.rows.get(track.id);
      if (!row) {
        row = buildRow(track);
        S.rows.set(track.id, row);
      }
      el.tracks.appendChild(row.root); // re-appending keeps order
      updateRow(track);
    }
    el.empty.hidden = S.tracks.length > 0;
    if (S.activeId && !getTrack(S.activeId)) S.activeId = S.tracks[0] ? S.tracks[0].id : null;
  }

  function setActive(id) {
    if (S.activeId === id) return;
    S.activeId = id;
    S.tracks.forEach(updateRow);
    drawAll();
  }

  function mixerChanged() {
    S.tracks.forEach(updateRow);
    const sess = S.session;
    if (sess) {
      const now = S.ctx.currentTime;
      const anySolo = S.tracks.some((t) => t.solo);
      for (const tr of S.tracks) {
        const n = sess.nodes.get(tr.id);
        if (!n) continue;
        n.gain.gain.setTargetAtTime(effectiveGain(tr, anySolo), now, 0.015);
        n.pan.pan.setTargetAtTime(tr.pan / 100, now, 0.015);
      }
    }
  }

  // ------------------------------------------------------------------------
  // Layout, scrolling, zoom
  // ------------------------------------------------------------------------

  function sizeCanvas(canvas, w, h) {
    const dpr = window.devicePixelRatio || 1;
    const pw = Math.max(1, Math.round(w * dpr));
    const ph = Math.max(1, Math.round(h * dpr));
    if (canvas.width !== pw || canvas.height !== ph) {
      canvas.width = pw;
      canvas.height = ph;
    }
  }

  function layout() {
    if (!S.active || !el.tracks.clientWidth) return;
    S.viewW = Math.max(1, el.tracks.clientWidth - HEADER_W);
    if (S.fit) S.pps = fitPps();
    S.pps = clamp(S.pps, minPps(), MAX_PPS);
    S.viewStart = clamp(S.viewStart, 0, maxViewStart());
    syncScrollbar();
    drawAll();
  }

  new ResizeObserver(() => layout()).observe(el.tracks);

  let syncingScroll = false;
  function syncScrollbar() {
    const w = Math.min(totalDuration() * S.pps, MAX_SCROLL_WIDTH);
    el.hscrollContent.style.width = `${Math.ceil(Math.max(w, el.hscroll.clientWidth))}px`;
    const maxScroll = el.hscroll.scrollWidth - el.hscroll.clientWidth;
    const mv = maxViewStart();
    const target = mv > 0 ? Math.round((S.viewStart / mv) * maxScroll) : 0;
    if (Math.abs(el.hscroll.scrollLeft - target) >= 1) {
      syncingScroll = true;
      el.hscroll.scrollLeft = target;
    }
  }

  el.hscroll.addEventListener("scroll", () => {
    if (syncingScroll) {
      syncingScroll = false;
      return;
    }
    const maxScroll = el.hscroll.scrollWidth - el.hscroll.clientWidth;
    S.viewStart = maxScroll > 0 ? (el.hscroll.scrollLeft / maxScroll) * maxViewStart() : 0;
    drawAll();
  });

  function setViewStart(v) {
    S.viewStart = clamp(v, 0, maxViewStart());
    syncScrollbar();
    drawAll();
  }

  function zoomAt(factor, anchorTime, anchorX) {
    const pps = clamp(S.pps * factor, minPps(), MAX_PPS);
    S.pps = pps;
    S.fit = Math.abs(pps - fitPps()) < 1e-9;
    S.viewStart = clamp(anchorTime - anchorX / pps, 0, maxViewStart());
    syncScrollbar();
    updateUI();
    drawAll();
  }

  function zoomButton(factor) {
    const px = timeToX(position());
    const anchorX = px >= 0 && px <= S.viewW ? px : S.viewW / 2;
    zoomAt(factor, xToTime(anchorX), anchorX);
  }

  function zoomToFit() {
    S.fit = true;
    S.pps = fitPps();
    S.viewStart = 0;
    syncScrollbar();
    updateUI();
    drawAll();
  }

  /** Fill 90% of the lane width with the selection. */
  function zoomToSelection() {
    const sel = S.selection;
    if (!sel || sel.end - sel.start <= EPS) return;
    S.pps = clamp((S.viewW * 0.9) / (sel.end - sel.start), minPps(), MAX_PPS);
    S.fit = false;
    S.viewStart = clamp((sel.start + sel.end - viewDuration()) / 2, 0, maxViewStart());
    syncScrollbar();
    updateUI();
    drawAll();
  }

  function onWheel(e, x) {
    const unit = e.deltaMode === 1 ? 16 : e.deltaMode === 2 ? S.viewW : 1;
    if (e.ctrlKey || e.metaKey) {
      e.preventDefault();
      zoomAt(Math.exp(-e.deltaY * unit * 0.01), xToTime(x), x);
    } else if (e.shiftKey || Math.abs(e.deltaX) > Math.abs(e.deltaY)) {
      e.preventDefault();
      const d = Math.abs(e.deltaX) > Math.abs(e.deltaY) ? e.deltaX : e.deltaY;
      setViewStart(S.viewStart + (d * unit) / S.pps);
    }
    // plain vertical wheel scrolls the track list natively
  }

  el.tracks.addEventListener("wheel", (e) => {
    const lane = e.target.closest && e.target.closest(".track-lane");
    if (!lane) return;
    onWheel(e, e.clientX - lane.getBoundingClientRect().left);
  }, { passive: false });

  el.ruler.addEventListener("wheel", (e) => {
    e.preventDefault();
    const x = e.clientX - el.ruler.getBoundingClientRect().left;
    if (!(e.ctrlKey || e.metaKey) && Math.abs(e.deltaY) > Math.abs(e.deltaX)) {
      setViewStart(S.viewStart + e.deltaY / S.pps); // vertical wheel on the ruler scrolls time
    } else {
      onWheel(e, x);
    }
  }, { passive: false });

  // ------------------------------------------------------------------------
  // Drawing
  // ------------------------------------------------------------------------

  let drawQueued = false;
  function drawAll() {
    if (drawQueued || !S.active) return;
    drawQueued = true;
    requestAnimationFrame(() => {
      drawQueued = false;
      drawRuler();
      window.Spectrogram.begin();
      for (const t of S.tracks) drawTrack(t);
      drawPlayhead();
      updateTimes();
    });
  }

  function refreshView() {
    S.tracks.forEach(updateRow);
    if (S.fit) S.pps = fitPps();
    S.viewStart = clamp(S.viewStart, 0, maxViewStart());
    syncScrollbar();
    updateUI();
    drawAll();
  }

  function fadeAt(c, t) {
    let g = 1;
    if (c.fadeIn > 0 && t < c.fadeIn) g = Math.min(g, t / c.fadeIn);
    if (c.fadeOut > 0 && t > c.duration - c.fadeOut) g = Math.min(g, (c.duration - t) / c.fadeOut);
    return clamp(g, 0, 1);
  }

  function selectionCovers(track) {
    return S.selection && S.selection.trackIds.includes(track.id);
  }

  function drawTrack(track) {
    const row = S.rows.get(track.id);
    if (!row) return;
    const w = row.lane.clientWidth;
    const h = row.lane.clientHeight;
    sizeCanvas(row.canvas, w, h);
    const g = row.canvas.getContext("2d");
    const dpr = row.canvas.width / Math.max(1, w);
    const W = row.canvas.width;
    const H = row.canvas.height;
    g.setTransform(1, 0, 0, 1, 0, 0);
    g.fillStyle = track.id === S.activeId ? "#121212" : "#0e0e0e";
    g.fillRect(0, 0, W, H);

    const sel = selectionCovers(track) ? S.selection : null;
    if (sel) {
      const a = Math.floor(timeToX(sel.start) * dpr);
      const b = Math.ceil(timeToX(sel.end) * dpr);
      g.fillStyle = "rgba(53, 220, 147, 0.10)";
      g.fillRect(a, 0, b - a, H);
    }

    for (const clip of track.clips) drawClip(g, track, clip, dpr, W, H, sel);

    if (sel) {
      g.fillStyle = "#35dc93";
      g.fillRect(Math.floor(timeToX(sel.start) * dpr), 0, Math.max(1, Math.round(dpr)), H);
      g.fillRect(Math.ceil(timeToX(sel.end) * dpr) - 1, 0, Math.max(1, Math.round(dpr)), H);
    }
  }

  function drawClip(g, track, clip, dpr, W, H, sel) {
    const x0 = timeToX(clip.start) * dpr;
    const x1 = timeToX(clipEnd(clip)) * dpr;
    if (x1 < 0 || x0 > W) return;
    const bar = CLIP_BAR * dpr;
    const color = track.color;
    const cw = Math.max(1, x1 - x0);

    g.fillStyle = hexA(color, 0.06);
    g.fillRect(x0, 0, cw, H);
    g.fillStyle = hexA(color, 0.26);
    g.fillRect(x0, 0, cw, bar);

    // name
    g.save();
    g.beginPath();
    g.rect(x0, 0, cw, bar);
    g.clip();
    g.fillStyle = color;
    g.font = `600 ${11 * dpr}px ui-monospace, "SF Mono", Menlo, monospace`;
    g.textBaseline = "middle";
    g.fillText(clip.name, Math.max(x0, 0) + 6 * dpr, bar / 2 + 0.5);
    g.restore();

    const b = clip.buffer;
    const bodyTop = bar;
    const sr = b.sampleRate;
    const sppDev = sr / (S.pps * dpr);
    const px0 = Math.max(0, Math.floor(x0));
    const px1 = Math.min(W, Math.ceil(x1));
    const selA = sel ? timeToX(sel.start) * dpr : 0;
    const selB = sel ? timeToX(sel.end) * dpr : 0;

    if (S.spectrogram) drawSpectrogram(g, clip, dpr, { px0, px1, y: bodyTop, H, selA, selB });

    // waveform (scaled by the fade envelope)
    const peaks = S.spectrogram ? null : peaksFor(b);
    const nCh = S.spectrogram ? 0 : b.numberOfChannels;
    const laneH = (H - bodyTop) / nCh;
    for (let ch = 0; ch < nCh; ch++) {
      const mid = bodyTop + ch * laneH + laneH / 2;
      const amp = laneH / 2 - 2 * dpr;
      g.fillStyle = hexA(color, 0.18);
      g.fillRect(px0, Math.round(mid), px1 - px0, Math.max(1, Math.round(dpr / 2)));
      const base = new Path2D();
      const hot = new Path2D();
      for (let px = px0; px < px1; px++) {
        const local = (px / dpr) / S.pps + S.viewStart - clip.start;
        if (local < 0 || local > clip.duration) continue;
        const s0 = (clip.offset + local) * sr;
        const r = peaks.range(ch, s0, s0 + Math.max(1, sppDev));
        if (!r) continue;
        const f = fadeAt(clip, local);
        const y0 = mid - clamp(r[1], -1, 1) * amp * f;
        const y1 = mid - clamp(r[0], -1, 1) * amp * f;
        (sel && px >= selA && px < selB ? hot : base).rect(px, y0, 1, Math.max(1, y1 - y0));
      }
      g.fillStyle = hexA(color, 0.62);
      g.fill(base);
      g.fillStyle = color;
      g.fill(hot);
    }

    // fade envelopes
    const xi = timeToX(clip.start + clip.fadeIn) * dpr;
    const xo = timeToX(clipEnd(clip) - clip.fadeOut) * dpr;
    g.fillStyle = "rgba(0, 0, 0, 0.45)";
    g.strokeStyle = hexA("#ffffff", 0.7);
    g.lineWidth = Math.max(1, dpr);
    if (clip.fadeIn > 0) {
      g.beginPath();
      g.moveTo(x0, bodyTop); g.lineTo(xi, bodyTop); g.lineTo(x0, H); g.closePath(); g.fill();
      g.beginPath(); g.moveTo(x0, H); g.lineTo(xi, bodyTop); g.stroke();
    }
    if (clip.fadeOut > 0) {
      g.beginPath();
      g.moveTo(x1, bodyTop); g.lineTo(xo, bodyTop); g.lineTo(x1, H); g.closePath(); g.fill();
      g.beginPath(); g.moveTo(x1, H); g.lineTo(xo, bodyTop); g.stroke();
    }

    // corner handles
    const hs = 7 * dpr;
    for (const hx of [xi, xo]) {
      g.fillStyle = "#0e0e0e";
      g.fillRect(hx - hs / 2 - dpr, bodyTop - hs / 2 - dpr, hs + 2 * dpr, hs + 2 * dpr);
      g.fillStyle = color;
      g.fillRect(hx - hs / 2, bodyTop - hs / 2, hs, hs);
    }

    // border
    g.strokeStyle = hexA(color, 0.55);
    g.lineWidth = Math.max(1, Math.round(dpr));
    g.strokeRect(x0 + 0.5 * dpr, 0.5 * dpr, cw - dpr, H - dpr);
  }

  function drawSpectrogram(g, clip, dpr, { px0, px1, y, H, selA, selB }) {
    const { sampleRate: sr } = clip.buffer;
    const height = H - y;
    if (px1 <= px0) return;
    const zero = clip.start - clip.offset - S.viewStart; // where the buffer begins, in the view
    const sampleAt = (px) => (px / dpr / S.pps - zero) * sr;
    g.save();
    g.beginPath();
    g.rect(px0, y, px1 - px0, height);
    g.clip();
    window.Spectrogram.draw(g, clip.buffer, {
      from: sampleAt(px0), to: sampleAt(px1), spp: sr / (S.pps * dpr), y, height,
      x: (sample) => (sample / sr + zero) * S.pps * dpr,
    });
    if (selB > selA) {
      g.fillStyle = "rgba(53, 220, 147, 0.18)";
      g.fillRect(selA, y, selB - selA, height);
    }
    // frequencies at the left edge
    if (px1 - px0 > 90 * dpr) {
      g.font = `${11 * dpr}px ui-monospace, "SF Mono", Menlo, monospace`;
      g.textBaseline = "middle";
      for (const [hz, label] of [[100, "100"], [1000, "1k"], [10000, "10k"]]) {
        if (hz > window.Spectrogram.top(sr)) continue;
        const at = Math.round(y + height * (1 - window.Spectrogram.place(hz, sr)));
        g.fillStyle = "rgba(255, 255, 255, 0.5)";
        g.fillRect(px0, at, 5 * dpr, Math.max(1, Math.round(dpr)));
        g.fillStyle = "rgba(14, 14, 14, 0.7)";
        g.fillRect(px0 + 6 * dpr, at - 7 * dpr, g.measureText(label).width + 6 * dpr, 14 * dpr);
        g.fillStyle = "#d8d8d8";
        g.fillText(label, px0 + 9 * dpr, at + 0.5);
      }
    }
    g.restore();
  }

  function setSpectrogram(on, persist = true) {
    S.spectrogram = on;
    el.spectrogram.setAttribute("aria-pressed", String(on));
    el.stage.classList.toggle("spectrogram", on);
    drawAll();
    if (persist) AE.setPreferences({ spectrogram: on }).catch(() => {});
  }
  window.Spectrogram.onTile = drawAll;

  function drawRuler() {
    const c = el.ruler;
    const dpr = window.devicePixelRatio || 1;
    const W = c.clientWidth;
    const H = c.clientHeight;
    sizeCanvas(c, W, H);
    const g = c.getContext("2d");
    g.setTransform(dpr, 0, 0, dpr, 0, 0);
    g.fillStyle = "#161616";
    g.fillRect(0, 0, W, H);

    if (S.selection) {
      const a = timeToX(S.selection.start);
      const b = timeToX(S.selection.end);
      g.fillStyle = "rgba(53, 220, 147, 0.18)";
      g.fillRect(a, 0, b - a, H);
    }

    const secPerPx = 1 / S.pps;
    const step = TICK_STEPS.find((s) => s / secPerPx >= 96) || TICK_STEPS[TICK_STEPS.length - 1];
    const lead = String(step).replace(/[0.]/g, "")[0];
    const minor = step / (lead === "2" ? 4 : 5);
    const t0 = S.viewStart;
    const t1 = t0 + W * secPerPx;

    g.fillStyle = "#3a3a3a";
    for (let i = Math.floor(t0 / minor); i * minor <= t1; i++) {
      g.fillRect(Math.round((i * minor - t0) / secPerPx), H - 6, 1, 6);
    }
    g.font = `11px ${getComputedStyle(document.body).getPropertyValue("--mono")}`;
    g.textBaseline = "top";
    for (let i = Math.floor(t0 / step); i * step <= t1; i++) {
      const x = Math.round((i * step - t0) / secPerPx);
      g.fillStyle = "#5a5a5a";
      g.fillRect(x, H - 13, 1, 13);
      g.fillStyle = "#8a8a8a";
      g.fillText(formatTime(i * step), x + 4, 5);
    }

    const px = timeToX(position());
    if (px >= -6 && px <= W + 6) {
      g.fillStyle = "#35dc93";
      g.beginPath();
      g.moveTo(px - 5, H - 8);
      g.lineTo(px + 5, H - 8);
      g.lineTo(px, H);
      g.closePath();
      g.fill();
    }
    g.fillStyle = "#2a2a2a";
    g.fillRect(0, H - 1, W, 1);
  }

  function drawPlayhead() {
    const x = timeToX(position());
    const visible = S.tracks.length > 0 && x >= 0 && x <= S.viewW;
    el.playhead.hidden = !visible;
    if (visible) el.playhead.style.transform = `translateX(${HEADER_W + Math.round(x)}px)`;
  }

  // ------------------------------------------------------------------------
  // Readouts & buttons
  // ------------------------------------------------------------------------

  function updateTimes() {
    el.tPos.textContent = formatTime(position());
    const sel = S.selection;
    for (const n of [el.tSelStart, el.tSelEnd, el.tSelLen]) n.classList.toggle("dim", !sel);
    if (sel) {
      el.tSelStart.textContent = formatTime(sel.start);
      el.tSelEnd.textContent = formatTime(sel.end);
      el.tSelLen.textContent = formatTime(sel.end - sel.start);
    } else {
      el.tSelStart.textContent = el.tSelEnd.textContent = el.tSelLen.textContent = decimal("--:--.---");
    }
    el.tTotal.textContent = formatTime(projectEnd());
  }

  function updateUI() {
    const has = projectEnd() > 0;
    el.cut.disabled = !S.selection;
    el.undo.disabled = !S.undo.length;
    el.redo.disabled = !S.redo.length;
    el.exportBtn.disabled = !has;
    el.split.disabled = !has;
    el.fx.disabled = !S.tracks.length;
    el.zoomFit.disabled = S.fit;
    el.zoomSel.disabled = !S.selection;
    el.play.classList.toggle("playing", S.playing);
    el.loop.setAttribute("aria-pressed", String(S.loop));
    const anySolo = S.tracks.some((t) => t.solo);
    const audible = S.tracks.filter((t) => effectiveGain(t, anySolo) > 0).length;
    el.info.textContent = S.tracks.length ? `${Ln(S.tracks.length, "{n} track", "{n} tracks")} · ${L("{n} audible", { n: audible })}` : "";
    updateTimes();
  }

  // ------------------------------------------------------------------------
  // Audio graph: shared by live playback and offline mixdown
  // ------------------------------------------------------------------------

  function buildTrackNodes(ctx, destination) {
    const anySolo = S.tracks.some((t) => t.solo);
    const nodes = new Map();
    for (const t of S.tracks) {
      const gain = ctx.createGain();
      gain.gain.value = effectiveGain(t, anySolo);
      const pan = ctx.createStereoPanner();
      pan.pan.value = t.pan / 100;
      gain.connect(pan).connect(destination);
      nodes.set(t.id, { gain, pan, audible: gain.gain.value > 0 });
    }
    return nodes;
  }

  function scheduleFades(param, c, la, lb, at) {
    param.setValueAtTime(fadeAt(c, la), at);
    const keys = [c.fadeIn, c.duration - c.fadeOut, c.duration]
      .filter((k) => k > la + EPS && k <= lb + EPS)
      .sort((a, b) => a - b);
    for (const k of keys) param.linearRampToValueAtTime(fadeAt(c, k), at + (k - la));
  }

  /** Schedule every clip overlapping [from, to) to start at context time `when`. */
  function scheduleRange(ctx, nodes, from, to, when, { skipSilent = false } = {}) {
    const sources = [];
    for (const track of S.tracks) {
      const node = nodes.get(track.id);
      if (!node || (skipSilent && !node.audible)) continue;
      for (const clip of track.clips) {
        const a = Math.max(from, clip.start);
        const b = Math.min(to, clipEnd(clip));
        if (b - a <= EPS) continue;
        const src = ctx.createBufferSource();
        src.buffer = clip.buffer;
        const g = ctx.createGain();
        src.connect(g).connect(node.gain);
        const at = when + (a - from);
        scheduleFades(g.gain, clip, a - clip.start, b - clip.start, at);
        src.start(at, clip.offset + (a - clip.start), b - a);
        src.onended = () => {
          src.ended = true;
          src.disconnect();
          g.disconnect();
        };
        sources.push(src);
      }
    }
    return sources;
  }

  // ------------------------------------------------------------------------
  // Transport
  // ------------------------------------------------------------------------

  function position() {
    const sess = S.session;
    if (!S.playing || !sess) return S.playhead;
    const ctx = S.ctx;
    const now = ctx.currentTime - (ctx.outputLatency || 0) - (ctx.baseLatency || 0);
    let seg = sess.segments[0];
    for (const s of sess.segments) if (s.ctxStart <= now) seg = s;
    const pos = seg.from + Math.max(0, now - seg.ctxStart);
    return Math.min(pos, sess.loop ? sess.regionEnd : sess.to);
  }

  function startPlayback() {
    const end = projectEnd();
    if (end <= 0) return;
    const ctx = ensureContext();
    const sel = S.selection;
    let regionStart = 0;
    let regionEnd = end;
    let from = S.playhead;
    if (sel) {
      regionStart = sel.start;
      regionEnd = sel.end;
      if (from < sel.start || from >= sel.end) from = sel.start;
    } else if (from >= end - 0.001) {
      from = 0;
    }
    if (regionEnd - from <= 0.001) return;

    const nodes = buildTrackNodes(ctx, S.master);
    const when = ctx.currentTime + 0.03;
    const sess = {
      nodes,
      sources: scheduleRange(ctx, nodes, from, regionEnd, when),
      segments: [{ ctxStart: when, from }],
      to: regionEnd,
      regionStart,
      regionEnd,
      loop: S.loop,
      returnTo: from,
      nextAt: when + (regionEnd - from),
    };
    S.session = sess;
    S.playing = true;
    sess.timer = setInterval(schedulerTick, 40);
    schedulerTick();
    S.meter.start();
    updateUI();
    tick();
  }

  function stopPlayback(keepPosition = true) {
    if (!S.playing) return;
    const sess = S.session;
    const pos = position();
    S.playing = false;
    S.session = null;
    clearInterval(sess.timer);
    for (const src of sess.sources) {
      src.onended = null;
      try { src.stop(); } catch { /* not started yet */ }
      src.disconnect();
    }
    for (const n of sess.nodes.values()) {
      n.gain.disconnect();
      n.pan.disconnect();
    }
    S.playhead = keepPosition ? clamp(pos, 0, Math.max(projectEnd(), pos)) : sess.returnTo;
    updateUI();
    drawAll();
  }

  function togglePlay() {
    if (S.playing) stopPlayback(true);
    else startPlayback();
  }

  function stopAndReturn() {
    if (S.playing) stopPlayback(false);
    else S.playhead = S.selection ? S.selection.start : 0;
    updateUI();
    drawAll();
  }

  function seek(t) {
    const was = S.playing;
    if (was) stopPlayback(true);
    S.playhead = Math.max(0, t);
    if (was) startPlayback();
    updateUI();
    drawAll();
  }

  function setLoop(on) {
    S.loop = on;
    if (S.playing) {
      const pos = position();
      const returnTo = S.session.returnTo;
      stopPlayback(true);
      S.playhead = pos;
      startPlayback();
      if (S.session) S.session.returnTo = returnTo;
    }
    updateUI();
  }

  /*
   * Audio scheduling runs on a timer (not requestAnimationFrame) so loops keep
   * going in background tabs, where rAF stops and timers drop to ~1 Hz.
   */
  const LOOKAHEAD = 1.5; // seconds of loop passes queued ahead

  function schedulerTick() {
    const sess = S.session;
    if (!S.playing || !sess) return;
    const ctx = S.ctx;
    if (sess.loop) {
      const span = sess.regionEnd - sess.regionStart;
      // gapless: each pass is queued exactly where the previous one ends
      while (span > 0.01 && ctx.currentTime > sess.nextAt - LOOKAHEAD) {
        sess.sources = sess.sources.filter((src) => !src.ended);
        sess.sources.push(...scheduleRange(ctx, sess.nodes, sess.regionStart, sess.regionEnd, sess.nextAt));
        sess.segments.push({ ctxStart: sess.nextAt, from: sess.regionStart });
        sess.nextAt += span;
      }
      while (sess.segments.length > 2 && sess.segments[1].ctxStart <= ctx.currentTime - 1) sess.segments.shift();
    } else if (ctx.currentTime >= sess.nextAt + (ctx.outputLatency || 0) + 0.02) {
      stopPlayback(false); // natural end: return to where playback started
    }
  }

  let ticking = false;
  function tick() {
    if (ticking) return;
    ticking = true;
    const frame = () => {
      const sess = S.session;
      if (!S.playing || !sess) {
        ticking = false;
        return;
      }
      const pos = position();
      const x = timeToX(pos);
      if (!S.drag && (x > S.viewW - 4 || x < 0)) setViewStart(pos - viewDuration() * 0.05);
      drawPlayhead();
      drawRuler();
      el.tPos.textContent = formatTime(pos);
      requestAnimationFrame(frame);
    };
    requestAnimationFrame(frame);
  }

  // ------------------------------------------------------------------------
  // Editing operations
  // ------------------------------------------------------------------------

  function selectedTracks() {
    if (!S.selection) return [];
    return S.tracks.filter((t) => S.selection.trackIds.includes(t.id));
  }

  /** Ripple-delete [s, e) from one track; splices inside a clip get the 5 ms crossfade. */
  function removeRange(track, s, e) {
    const len = e - s;
    const out = [];
    for (const c of track.clips) {
      const cs = c.start;
      const ce = clipEnd(c);
      if (ce <= s + EDGE) {
        out.push(c);
      } else if (cs >= e - EDGE) {
        c.start = Math.max(s, c.start - len);
        out.push(c);
      } else if (cs < s - EDGE && ce > e + EDGE) {
        // selection lies inside this clip: rebuild its audio with a crossfaded splice
        const seg = extract(c, 0, c.duration);
        const sr = seg.sampleRate;
        const buf = AB.rippleDelete(seg, Math.round((s - cs) * sr), Math.round((e - cs) * sr), MICRO_FADE * 1000);
        const nc = { ...c, buffer: buf, offset: 0, duration: buf.duration };
        normalizeFades(nc);
        out.push(nc);
      } else if (cs < s - EDGE) {
        c.duration = s - cs; // trimmed tail
        c.fadeIn = Math.min(c.fadeIn, c.duration);
        c.fadeOut = Math.min(Math.max(MICRO_FADE, 0), c.duration - c.fadeIn);
        out.push(c);
      } else if (ce > e + EDGE) {
        const cut = e - cs; // trimmed head
        c.offset += cut;
        c.duration -= cut;
        c.start = s;
        c.fadeOut = Math.min(c.fadeOut, c.duration);
        c.fadeIn = Math.min(MICRO_FADE, c.duration - c.fadeOut);
        out.push(c);
      }
      // else: entirely inside the selection -> removed
    }
    track.clips = out;
    sortClips(track);
  }

  function cutSelection() {
    const sel = S.selection;
    if (!sel || sel.end - sel.start <= EPS) return;
    const tracks = selectedTracks();
    if (!tracks.length) return;
    stopPlayback(true);
    pushHistory();
    for (const t of tracks) removeRange(t, sel.start, sel.end);
    S.selection = null;
    S.playhead = sel.start;
    refreshView();
    flash(Ln(tracks.length, "Cut {time} from {n} track", "Cut {time} from {n} tracks", { time: formatTime(sel.end - sel.start) }), "ok");
  }

  function splitClipAt(track, clip, t) {
    const cs = clip.start;
    const ce = clipEnd(clip);
    if (t <= cs + EPS || t >= ce - EPS) return false;
    const left = { ...clip, duration: t - cs, fadeOut: 0 };
    const right = { ...clip, id: uid(), start: t, offset: clip.offset + (t - cs), duration: ce - t, fadeIn: 0 };
    left.fadeIn = Math.min(clip.fadeIn, left.duration);
    right.fadeOut = Math.min(clip.fadeOut, right.duration);
    track.clips.splice(track.clips.indexOf(clip), 1, left, right);
    return true;
  }

  function splitAtPlayhead() {
    const t = position();
    const targets = S.selection ? selectedTracks() : activeTrack() ? [activeTrack()] : S.tracks;
    const before = snapshot();
    let count = 0;
    for (const tr of targets) {
      const c = tr.clips.find((c) => t > c.start + EPS && t < clipEnd(c) - EPS);
      if (c && splitClipAt(tr, c, t)) count++;
    }
    if (!count) {
      flash(L("No clip under the playhead on the target track"), "error");
      return;
    }
    commit(before);
    refreshView();
    flash(Ln(count, "Split {n} clip at {time}", "Split {n} clips at {time}", { time: formatTime(t) }), "ok");
  }

  function addTrack(name) {
    pushHistory();
    const t = makeTrack(name || L("Track {n}", { n: S.tracks.length + 1 }));
    S.tracks.push(t);
    S.activeId = t.id;
    syncRows();
    refreshView();
    return t;
  }

  function deleteTrack(id) {
    const t = getTrack(id);
    if (!t) return;
    stopPlayback(true);
    pushHistory();
    S.tracks = S.tracks.filter((x) => x.id !== id);
    if (S.selection) {
      S.selection.trackIds = S.selection.trackIds.filter((x) => x !== id);
      if (!S.selection.trackIds.length) S.selection = null;
    }
    if (S.activeId === id) S.activeId = S.tracks[0] ? S.tracks[0].id : null;
    syncRows();
    refreshView();
    flash(L("Deleted {name}", { name: t.name }));
  }

  function selectAll() {
    const end = projectEnd();
    if (end <= 0) return;
    S.selection = { start: 0, end, trackIds: S.tracks.map((t) => t.id) };
    updateUI();
    drawAll();
  }

  function clearSelection() {
    if (!S.selection) return;
    S.selection = null;
    updateUI();
    drawAll();
  }

  // ------------------------------------------------------------------------
  // Import
  // ------------------------------------------------------------------------

  async function importFiles(files) {
    files = [...files].filter(Boolean);
    if (!files.length) return;
    const ctx = ensureContext();
    stopPlayback(true);
    const before = snapshot();
    let added = 0;
    try {
      for (const [i, file] of files.entries()) {
        const tag = files.length > 1 ? ` (${i + 1}/${files.length})` : "";
        window.Desktop.names.add(file.name);
        setBusy(L("Converting {name}…", { name: file.name + tag }));
        const meta = await AE.importFile(file);
        setBusy(L("Decoding {name}…", { name: file.name + tag }));
        const buffer = await AB.decode(await AE.getAudio(meta.id), ctx);
        AE.discardAudio(meta.id).catch(() => {}); // the page has it now
        const t = makeTrack(meta.name || file.name);
        t.clips.push(makeClip(buffer, 0, meta.name || file.name));
        S.tracks.push(t);
        S.activeId = t.id;
        added++;
        syncRows();
        refreshView();
      }
    } catch (err) {
      fail(err, "import");
    } finally {
      setBusy(null);
    }
    if (added) {
      commit(before);
      if (S.fit) zoomToFit();
      updateUI();
      flash(Ln(added, "Added {n} track", "Added {n} tracks"), "ok");
    }
  }

  /** Put a recording at the playhead: on the active track if there is room, else on a new one. */
  function addRecording(buffer, name) {
    ensureContext();
    pushHistory();
    const clip = makeClip(buffer, S.playhead, name);
    let track = activeTrack();
    if (!track || track.clips.some((c) => c.start < clipEnd(clip) - EPS && clipEnd(c) > clip.start + EPS)) {
      track = makeTrack(name);
      S.tracks.push(track);
      S.activeId = track.id;
    }
    track.clips.push(clip);
    sortClips(track);
    syncRows();
    refreshView();
  }

  // ------------------------------------------------------------------------
  // Effects
  // ------------------------------------------------------------------------

  function effectTarget() {
    if (S.selection && S.selection.end - S.selection.start > EPS) {
      const tracks = selectedTracks();
      const names = tracks.map((t) => t.name).join(", ");
      return {
        tracks,
        from: S.selection.start,
        to: S.selection.end,
        label: `${formatTime(S.selection.start)}–${formatTime(S.selection.end)} · ${names}`,
      };
    }
    const t = activeTrack();
    return t ? { tracks: [t], from: null, to: null, label: `${L("Whole track")} · ${t.name}` } : null;
  }

  /** Replace clip-range [a, b) (timeline secs) with `processed`; ripple later clips if length changed. */
  function replaceRange(track, clip, a, b, processed) {
    const cs = clip.start;
    const ce = clipEnd(clip);
    const pieces = [];
    const headCut = a > cs + EPS;
    const tailCut = b < ce - EPS;
    if (headCut) {
      const left = { ...clip, id: uid(), duration: a - cs, fadeOut: 0 };
      normalizeFades(left);
      pieces.push(left);
    }
    const mid = {
      ...clip,
      id: uid(),
      buffer: processed,
      offset: 0,
      start: a,
      duration: processed.duration,
      fadeIn: headCut ? 0 : clip.fadeIn,
      fadeOut: tailCut ? 0 : clip.fadeOut,
    };
    normalizeFades(mid);
    pieces.push(mid);
    const delta = processed.duration - (b - a);
    if (tailCut) {
      const right = { ...clip, id: uid(), start: b + delta, offset: clip.offset + (b - cs), duration: ce - b, fadeIn: 0 };
      normalizeFades(right);
      pieces.push(right);
    }
    if (Math.abs(delta) > EPS) {
      for (const c of track.clips) if (c !== clip && c.start > cs + EPS) c.start += delta;
    }
    track.clips.splice(track.clips.indexOf(clip), 1, ...pieces);
    sortClips(track);
    return delta;
  }

  async function runEffect(effectId) {
    closeMenu();
    const fx = window.Effects.byId[effectId];
    if (!fx) return;
    if (fx.generator) return runGenerator(fx);
    if (fx.id === "denoise") return removeNoise();

    const target = effectTarget();
    if (!target || !target.tracks.length) {
      flash(L("Select a region or click a track first"), "error");
      return;
    }
    if (fx.needsSelection && target.from == null) {
      flash(L("{effect} needs a selection", { effect: L(fx.name) }), "error");
      return;
    }
    let params = {};
    if (!fx.instant) {
      params = await window.Effects.ask(fx, target.label);
      if (!params) return;
    }

    stopPlayback(true);
    const ctx = ensureContext();
    const before = snapshot();
    let processedCount = 0;
    let lengthDelta = 0;
    try {
      const jobs = [];
      for (const track of target.tracks) {
        for (const clip of track.clips) {
          const cs = clip.start;
          const ce = clipEnd(clip);
          let a = target.from == null ? cs : Math.max(cs, target.from);
          let b = target.from == null ? ce : Math.min(ce, target.to);
          if (a - cs < EDGE) a = cs;
          if (ce - b < EDGE) b = ce;
          if (b - a >= EDGE) jobs.push({ track, clip, a, b });
        }
      }
      if (!jobs.length) {
        flash(L("No audio inside the target"), "error");
        return;
      }
      // right-to-left per track so ripple shifts never invalidate pending jobs
      jobs.sort((x, y) => y.a - x.a);
      for (const [i, job] of jobs.entries()) {
        setBusy(`${L(fx.name)}… ${jobs.length > 1 ? `${i + 1}/${jobs.length}` : ""}`);
        const piece = extract(job.clip, job.a - job.clip.start, job.b - job.clip.start);
        const processed = await window.Effects.process(piece, effectId, params, ctx);
        blendEdges(piece, processed, job.a > job.clip.start, job.b < clipEnd(job.clip));
        lengthDelta += replaceRange(job.track, job.clip, job.a, job.b, processed);
        processedCount++;
      }
      commit(before);
      if (S.selection && target.from != null) {
        S.selection.end = Math.max(S.selection.start + EPS, S.selection.end + lengthDelta / target.tracks.length);
      }
      syncRows();
      refreshView();
      flash(Ln(processedCount, "{effect} applied to {n} clip region", "{effect} applied to {n} clip regions", { effect: L(fx.name) }), "ok");
    } catch (err) {
      restore(before);
      fail(err, `effect ${effectId}`);
    } finally {
      setBusy(null);
    }
  }

  /** Learn the noise from the selection (or the quietest part) and clean every clip of the track. */
  function removeNoise() {
    const sel = S.selection;
    const track = (sel && selectedTracks().find((t) => t.id === S.activeId)) || (sel && selectedTracks()[0]) || activeTrack();
    if (!track || !track.clips.length) {
      flash(L("No audio on this track"), "error");
      return;
    }
    stopPlayback(true);
    const clips = track.clips.filter((c) => c.duration >= EDGE);
    const pieces = clips.map((c) => ({ buffer: extract(c, 0, c.duration), at: c.start }));
    // The noise sample is the selected part of the clip that holds most of it.
    let selection = null;
    let position = 0;
    let before = 0;
    clips.forEach((c, piece) => {
      const { buffer } = pieces[piece];
      const a = sel ? Math.max(sel.start, c.start) - c.start : 0;
      const b = sel ? Math.min(sel.end, clipEnd(c)) - c.start : 0;
      const start = Math.round(a * buffer.sampleRate);
      const end = Math.min(buffer.length, Math.round(b * buffer.sampleRate));
      if (end > start && (!selection || end - start > selection.end - selection.start)) {
        selection = { piece, start, end };
        position = before + b;
      } else if (!sel && S.playhead >= c.start && S.playhead < clipEnd(c)) position = before + S.playhead - c.start;
      before += buffer.duration;
    });
    window.NoiseReduction.open({
      pieces,
      selection,
      position,
      target: `${L("Whole track")} · ${track.name}`,
      ctx: ensureContext(),
      onApply: (cleaned, message) => {
        const undo = snapshot();
        clips.forEach((c, i) => {
          Object.assign(c, { buffer: cleaned[i], offset: 0 });
        });
        commit(undo);
        syncRows();
        refreshView();
        flash(`${message} · ${track.name}`, "ok");
      },
      onCancel: () => flash(L("Noise reduction cancelled")),
    });
  }

  async function runGenerator(fx) {
    const track = activeTrack();
    if (!track) {
      flash(L("Click a track first"), "error");
      return;
    }
    const at = S.playhead;
    const params = await window.Effects.ask(fx, `${L("At {time}", { time: formatTime(at) })} · ${track.name}`);
    if (!params) return;
    stopPlayback(true);
    const ctx = ensureContext();
    const ref = track.clips[0] && track.clips[0].buffer;
    const sr = ref ? ref.sampleRate : 48000;
    const ch = ref ? ref.numberOfChannels : 2;
    const before = snapshot();
    try {
      setBusy(L("Generating silence…"));
      const buf = await window.Effects.generateSilence(params.duration, sr, ch, ctx);
      const under = track.clips.find((c) => at > c.start + EPS && at < clipEnd(c) - EPS);
      if (under) splitClipAt(track, under, at);
      for (const c of track.clips) if (c.start >= at - EPS) c.start += buf.duration;
      track.clips.push(makeClip(buf, at, L("Silence")));
      sortClips(track);
      commit(before);
      syncRows();
      refreshView();
      flash(L("Inserted {time} of silence", { time: formatTime(buf.duration) }), "ok");
    } catch (err) {
      restore(before);
      fail(err, "silence");
    } finally {
      setBusy(null);
    }
  }

  // Effects menu
  function buildMenu() {
    el.fxMenu.innerHTML = "";
    const head = document.createElement("div");
    head.className = "menu-label";
    head.textContent = S.selection ? L("Apply to selection") : L("Apply to active track");
    el.fxMenu.appendChild(head);
    for (const fx of window.Effects.CATALOG) {
      if (fx.separator) {
        const sep = document.createElement("div");
        sep.className = "menu-sep";
        el.fxMenu.appendChild(sep);
        continue;
      }
      const item = document.createElement("button");
      item.className = "menu-item";
      item.setAttribute("role", "menuitem");
      item.innerHTML = `<span></span><span class="hint"></span>`;
      item.firstChild.textContent = L(fx.name) + (fx.instant ? "" : "…");
      item.disabled =
        (fx.needsSelection && !S.selection) ||
        (fx.generator ? !activeTrack() : !S.selection && !activeTrack());
      item.lastChild.textContent = fx.generator ? L("at playhead") : fx.needsSelection ? L("selection") : fx.hint ? L(fx.hint) : "";
      item.addEventListener("click", () => runEffect(fx.id));
      el.fxMenu.appendChild(item);
    }
    const tools = document.createElement("div");
    tools.innerHTML = `
      <div class="menu-sep"></div>
      <button class="menu-item" role="menuitem" data-tool="speech"><span>Speech to Text…</span><span class="hint"></span></button>
      <button class="menu-item" role="menuitem" data-tool="separate"><span>Separate Voice and Music…</span><span class="hint"></span></button>`;
    window.I18n.translate(tools);
    const run = { speech: speechToText, separate: separateVoice };
    for (const item of tools.querySelectorAll(".menu-item")) {
      item.disabled = projectEnd() <= 0;
      item.lastChild.textContent = S.selection ? L("selection") : L("whole mix");
      item.addEventListener("click", () => {
        closeMenu();
        run[item.dataset.tool]();
      });
    }
    el.fxMenu.append(...tools.children);
  }

  function openMenu() {
    buildMenu();
    el.fxMenu.hidden = false;
    el.fx.setAttribute("aria-expanded", "true");
    const first = el.fxMenu.querySelector(".menu-item:not(:disabled)");
    if (first) first.focus();
  }

  function closeMenu() {
    if (el.fxMenu.hidden) return;
    el.fxMenu.hidden = true;
    el.fx.setAttribute("aria-expanded", "false");
  }

  el.fx.addEventListener("click", () => (el.fxMenu.hidden ? openMenu() : closeMenu()));
  document.addEventListener("pointerdown", (e) => {
    if (!el.fxMenu.hidden && !e.target.closest(".menu-wrap")) closeMenu();
  });
  el.fxMenu.addEventListener("keydown", (e) => {
    const items = [...el.fxMenu.querySelectorAll(".menu-item:not(:disabled)")];
    const i = items.indexOf(document.activeElement);
    if (e.key === "ArrowDown") { e.preventDefault(); items[(i + 1) % items.length].focus(); }
    else if (e.key === "ArrowUp") { e.preventDefault(); items[(i - 1 + items.length) % items.length].focus(); }
    else if (e.key === "Escape") { e.preventDefault(); closeMenu(); el.fx.focus(); }
  });

  // ------------------------------------------------------------------------
  // Mixdown export
  // ------------------------------------------------------------------------

  async function renderMix(from, to, sampleRate) {
    const length = Math.max(1, Math.ceil((to - from) * sampleRate));
    const off = new OfflineAudioContext({ numberOfChannels: 2, length, sampleRate });
    const nodes = buildTrackNodes(off, off.destination);
    scheduleRange(off, nodes, from, to, 0, { skipSilent: true });
    return off.startRendering();
  }

  /** What the tools below work on: the mix of the selected time, else of everything. */
  function mixRange() {
    const [from, to] = S.selection ? [S.selection.start, S.selection.end] : [0, projectEnd()];
    return { from, to, target: `${S.selection ? L("Selection") : L("Whole project")} · ${formatTime(to - from)}` };
  }

  function speechToText() {
    stopPlayback(true);
    const { from, to, target } = mixRange();
    window.Speech.open({
      target,
      name: el.filename.value,
      offset: from,
      wav: async () => AB.encodeWavBlob(await renderMix(from, to, 48000)),
    });
  }

  /** Both parts as new tracks. They are the mix once more, so alone they sound like it. */
  function separateVoice() {
    stopPlayback(true);
    const { from, to, target } = mixRange();
    const whole = !S.selection;
    window.Separate.open({
      target,
      wav: async () => AB.encodeWavBlob(await renderMix(from, to, 48000)),
      onDone: async ({ voice, music }) => {
        const ctx = ensureContext();
        const parts = [[L("Voice"), await AB.decode(voice, ctx)], [L("Music"), await AB.decode(music, ctx)]];
        const solo = whole && !S.tracks.some((t) => t.solo);
        pushHistory();
        for (const [name, buffer] of parts) {
          const track = makeTrack(name);
          track.solo = solo;
          track.clips.push(makeClip(buffer, from, name));
          S.tracks.push(track);
          S.activeId = track.id;
        }
        syncRows();
        refreshView();
        flash(solo ? L("Voice and Music added, both on Solo.") : L("Voice and Music added. Mute the other tracks to hear them alone."), "ok");
      },
    });
  }

  function openExportDialog() {
    const end = projectEnd();
    if (end <= 0) return;
    stopPlayback(true);
    const p = S.exportPrefs;
    const anySolo = S.tracks.some((t) => t.solo);
    const audible = S.tracks.filter((t) => effectiveGain(t, anySolo) > 0 && t.clips.length);
    const dlg = el.mixDialog;
    dlg.innerHTML = `
      <form method="dialog">
        <div class="dlg-head">
          <h2 class="dlg-title">Export Mixdown</h2>
          <span class="dlg-target"></span>
        </div>
        <div class="dlg-body">
          <div class="field wide"><label for="mx-name">File name</label><input id="mx-name" type="text" spellcheck="false"></div>
          <div class="field"><label for="mx-range">Range</label>
            <select id="mx-range">
              <option value="project">Whole project</option>
              <option value="selection">Selection</option>
            </select></div>
          <div class="field"><label for="mx-format">Format</label>
            <select id="mx-format"></select></div>
          <div class="field"><label for="mx-rate">Sample rate</label>
            <select id="mx-rate">
              <option value="44100">44100 Hz</option>
              <option value="48000">48000 Hz</option>
            </select></div>
          <div class="field"><label for="mx-quality">Quality</label>
            <select id="mx-quality"></select></div>
          <div class="field"><label for="mx-loudness">Loudness</label>
            <select id="mx-loudness"><option value="">As mixed</option></select></div>
          <div class="field wide"><label for="mx-title">Title</label><input id="mx-title" type="text" maxlength="300" placeholder="optional" spellcheck="false"></div>
          <div class="field wide"><label for="mx-artist">Artist</label><input id="mx-artist" type="text" maxlength="300" placeholder="optional" spellcheck="false"></div>
          <p class="dlg-note" id="mx-note"></p>
        </div>
        <div class="dlg-foot">
          <button type="button" class="btn" data-act="cancel">Cancel</button>
          <button type="submit" class="btn primary">Export</button>
        </div>
      </form>`;
    window.I18n.translate(dlg);
    const q = (s) => dlg.querySelector(s);
    const name = q("#mx-name");
    const range = q("#mx-range");
    const format = q("#mx-format");
    const rate = q("#mx-rate");
    const quality = q("#mx-quality");
    const title = q("#mx-title");
    const artist = q("#mx-artist");
    const loudness = q("#mx-loudness");
    for (const preset of window.Loudness.PRESETS) loudness.add(new Option(window.Loudness.presetText(preset), preset[0]));
    loudness.value = p.loudness || "";
    q(".dlg-target").textContent = L("{n} of {total} tracks", { n: audible.length, total: S.tracks.length });
    name.value = (el.filename.value || "mixdown").trim() || "mixdown";
    range.options[1].disabled = !S.selection;
    range.value = S.selection && p.range === "selection" ? "selection" : "project";
    const { FORMATS, fillFormats, fillQuality } = window.Formats;
    const chosen = { ...p.quality };
    fillFormats(format, p.format);
    rate.value = String(p.sampleRate);
    title.value = p.tags.title || "";
    artist.value = p.tags.artist || "";

    function refresh() {
      fillQuality(quality, format.value, chosen[format.value]);
      // Opus files always have 48 kHz.
      rate.disabled = format.value === "opus";
      const [a, b] = range.value === "selection" && S.selection ? [S.selection.start, S.selection.end] : [0, end];
      const skipped = S.tracks.length - audible.length;
      q("#mx-note").textContent =
        `${L("Stereo mix of {tracks}", { tracks: audible.map((t) => t.name).join(", ") || L("nothing") })} · ${formatTime(b - a)}` +
        (skipped ? ` · ${Ln(skipped, "{n} muted/unsoloed or empty track skipped", "{n} muted/unsoloed or empty tracks skipped")}` : "") +
        (loudness.value ? ` · ${L("true peak at most {level}", { level: `${window.Loudness.CEILING} dBTP`.replace("-", "−") })}` : "");
    }
    format.addEventListener("change", refresh);
    quality.addEventListener("change", () => (chosen[format.value] = Number(quality.value)));
    range.addEventListener("change", refresh);
    loudness.addEventListener("change", refresh);
    refresh();

    let submitted = false;
    q("form").addEventListener("submit", () => (submitted = true));
    q('[data-act="cancel"]').addEventListener("click", () => dlg.close());
    dlg.addEventListener("close", () => {
      if (!submitted) return;
      Object.assign(p, {
        format: format.value,
        sampleRate: format.value === "opus" ? 48000 : Number(rate.value),
        quality: chosen,
        tags: { title: title.value.trim(), artist: artist.value.trim() },
        range: range.value,
        loudness: loudness.value,
      });
      const [a, b] = range.value === "selection" && S.selection ? [S.selection.start, S.selection.end] : [0, end];
      exportMix({ ...p, from: a, to: b, name: name.value.trim() || "mixdown" });
    }, { once: true });
    dlg.showModal();
    name.focus();
    name.select();
  }

  async function exportMix(o) {
    try {
      setBusy(L("Mixing down @ {rate} Hz…", { rate: o.sampleRate }));
      const mix = await renderMix(o.from, o.to, o.sampleRate);
      let wav = AB.encodeWavBlob(mix);
      let note = "";
      const preset = window.Loudness.PRESETS.find(([id]) => id === o.loudness);
      if (preset) {
        setBusy(L("Normalizing loudness…"));
        const { before, after, data } = await window.Loudness.normalizeWav(wav, preset[2]);
        wav = data;
        note = ` · ${window.Loudness.LU(before.integrated)} → ${window.Loudness.LU(after.integrated)}`;
      }
      setBusy(L("Encoding {format}…", { format: window.Formats.FORMATS[o.format].text }));
      const res = await AE.exportAudio(wav, {
        format: o.format,
        filename: o.name,
        [window.Formats.FORMATS[o.format].setting]: o.quality[o.format],
        sampleRate: o.sampleRate,
        tags: o.tags,
      });
      if (!res.path) return;
      flash(L("Exported {name}", { name: res.file_name }) + note, "ok");
      window.Desktop.ended(false, { done: 1 });
    } catch (err) {
      fail(err, `mixdown ${o.format}`);
      window.Desktop.ended(false, { failed: 1 });
    } finally {
      setBusy(null);
    }
  }

  // ------------------------------------------------------------------------
  // Pointer interaction on lanes: move clips, drag fades, select time ranges
  // ------------------------------------------------------------------------

  function laneHit(e) {
    const lane = e.target.closest && e.target.closest(".track-lane");
    if (!lane) return null;
    const track = getTrack(lane.closest(".track").dataset.id);
    const r = lane.getBoundingClientRect();
    return { track, lane, x: e.clientX - r.left, y: e.clientY - r.top };
  }

  function hitTest(track, x, y) {
    if (y <= CLIP_BAR + FADE_HIT) {
      let best = null;
      for (const c of track.clips) {
        const x0 = timeToX(c.start);
        const x1 = timeToX(clipEnd(c));
        if (x < x0 - FADE_HIT || x > x1 + FADE_HIT) continue;
        const di = Math.abs(x - timeToX(c.start + c.fadeIn));
        const dout = Math.abs(x - timeToX(clipEnd(c) - c.fadeOut));
        if (di <= FADE_HIT && (!best || di < best.d)) best = { type: "fadeIn", clip: c, d: di };
        if (dout <= FADE_HIT && (!best || dout < best.d)) best = { type: "fadeOut", clip: c, d: dout };
      }
      if (best) return best;
    }
    const t = xToTime(x);
    const clip = track.clips.find((c) => t >= c.start && t < clipEnd(c));
    if (clip && y < CLIP_BAR) return { type: "move", clip };
    return { type: "select", clip };
  }

  function trackIndexAtY(clientY) {
    let idx = 0;
    S.tracks.forEach((t, i) => {
      const row = S.rows.get(t.id);
      if (row && clientY >= row.root.getBoundingClientRect().top) idx = i;
    });
    return idx;
  }

  el.tracks.addEventListener("pointerdown", (e) => {
    if (e.button !== 0) return;
    const hit = laneHit(e);
    if (!hit) return;
    if (isTyping()) document.activeElement.blur();
    e.preventDefault();
    closeMenu();
    const { track, x, y } = hit;
    setActive(track.id);
    const h = hitTest(track, x, y);
    el.tracks.setPointerCapture(e.pointerId);

    if (h.type === "move") {
      const c = h.clip;
      const others = track.clips.filter((o) => o !== c);
      const prevEnd = others.filter((o) => clipEnd(o) <= c.start + EPS).reduce((m, o) => Math.max(m, clipEnd(o)), 0);
      const nextStart = others.filter((o) => o.start >= clipEnd(c) - EPS).reduce((m, o) => Math.min(m, o.start), Infinity);
      const snaps = [0, S.playhead];
      for (const t of S.tracks) if (t !== track) for (const o of t.clips) snaps.push(o.start, clipEnd(o));
      for (const o of others) snaps.push(o.start, clipEnd(o));
      if (S.selection) snaps.push(S.selection.start, S.selection.end);
      S.drag = { type: "move", track, clip: c, startX: e.clientX, orig: c.start, min: prevEnd, max: nextStart - c.duration, snaps, before: snapshot(), moved: false };
      hit.lane.classList.add("grabbing");
    } else if (h.type === "fadeIn" || h.type === "fadeOut") {
      S.drag = { type: h.type, track, clip: h.clip, before: snapshot(), moved: false, origIn: h.clip.fadeIn, origOut: h.clip.fadeOut };
    } else {
      const idx = S.tracks.indexOf(track);
      if (e.shiftKey && S.selection) {
        const t = xToTime(x);
        const anchor = Math.abs(t - S.selection.start) > Math.abs(t - S.selection.end) ? S.selection.start : S.selection.end;
        S.drag = { type: "select", anchorT: anchor, anchorIdx: idx, startX: e.clientX, moved: true };
        applySelect(e);
      } else {
        S.drag = { type: "select", anchorT: Math.max(0, xToTime(x)), anchorIdx: idx, startX: e.clientX, moved: false };
      }
    }
  });

  function applySelect(e) {
    const d = S.drag;
    const r = el.tracks.getBoundingClientRect();
    const x = e.clientX - r.left - HEADER_W;
    const t = clamp(xToTime(x), 0, totalDuration());
    const idx = trackIndexAtY(e.clientY);
    const lo = Math.min(idx, d.anchorIdx);
    const hi = Math.max(idx, d.anchorIdx);
    S.selection = {
      start: Math.min(d.anchorT, t),
      end: Math.max(d.anchorT, t),
      trackIds: S.tracks.slice(lo, hi + 1).map((tr) => tr.id),
    };
    if (!S.playing) S.playhead = S.selection.start;
    updateUI();
    drawAll();
  }

  el.tracks.addEventListener("pointermove", (e) => {
    const d = S.drag;
    if (!d) {
      const hit = laneHit(e);
      for (const row of S.rows.values()) row.lane.classList.remove("grab", "fade");
      if (hit) {
        const h = hitTest(hit.track, hit.x, hit.y);
        if (h.type === "move") hit.lane.classList.add("grab");
        else if (h.type !== "select") hit.lane.classList.add("fade");
      }
      return;
    }
    if (d.type === "move") {
      const dx = e.clientX - d.startX;
      if (!d.moved && Math.abs(dx) < 2) return;
      d.moved = true;
      let ns = d.orig + dx / S.pps;
      const thr = SNAP_PX / S.pps;
      let bestD = thr;
      let snapped = ns;
      for (const s of d.snaps) {
        if (Math.abs(ns - s) < bestD) { bestD = Math.abs(ns - s); snapped = s; }
        if (Math.abs(ns + d.clip.duration - s) < bestD) { bestD = Math.abs(ns + d.clip.duration - s); snapped = s - d.clip.duration; }
      }
      d.clip.start = clamp(snapped, d.min, Math.max(d.min, d.max));
      drawTrack(d.track);
      drawRuler();
      updateTimes();
    } else if (d.type === "fadeIn" || d.type === "fadeOut") {
      const row = S.rows.get(d.track.id);
      const x = e.clientX - row.lane.getBoundingClientRect().left;
      const local = xToTime(x) - d.clip.start;
      d.moved = true;
      if (d.type === "fadeIn") d.clip.fadeIn = clamp(local, 0, d.clip.duration - d.clip.fadeOut);
      else d.clip.fadeOut = clamp(d.clip.duration - local, 0, d.clip.duration - d.clip.fadeIn);
      drawTrack(d.track);
      flash(d.type === "fadeIn" ? L("Fade in {time}", { time: formatTime(d.clip.fadeIn) }) : L("Fade out {time}", { time: formatTime(d.clip.fadeOut) }));
    } else if (d.type === "select") {
      if (!d.moved && Math.abs(e.clientX - d.startX) < 3) return;
      d.moved = true;
      applySelect(e);
    }
  });

  function endDrag(e) {
    const d = S.drag;
    if (!d) return;
    S.drag = null;
    if (e && el.tracks.hasPointerCapture(e.pointerId)) el.tracks.releasePointerCapture(e.pointerId);
    for (const row of S.rows.values()) row.lane.classList.remove("grabbing");

    if (d.type === "move" || d.type === "fadeIn" || d.type === "fadeOut") {
      const c = d.clip;
      const changed = d.type === "move"
        ? Math.abs(c.start - d.orig) > EPS
        : Math.abs(c.fadeIn - d.origIn) > EPS || Math.abs(c.fadeOut - d.origOut) > EPS;
      if (d.moved && changed) {
        commit(d.before);
        sortClips(d.track);
        if (S.playing) { const pos = position(); stopPlayback(true); S.playhead = pos; startPlayback(); }
      } else if (d.type === "move") {
        // simple click on the title bar: place playhead there
        const row = S.rows.get(d.track.id);
        seek(xToTime(e.clientX - row.lane.getBoundingClientRect().left));
      }
      refreshView();
      return;
    }

    // selection
    if (!d.moved) {
      const r = el.tracks.getBoundingClientRect();
      S.selection = null;
      seek(Math.max(0, xToTime(e.clientX - r.left - HEADER_W)));
      return;
    }
    if (S.selection && S.selection.end - S.selection.start < 0.0005) S.selection = null;
    if (S.playing && S.selection) {
      stopPlayback(true);
      startPlayback();
    }
    updateUI();
    drawAll();
  }

  el.tracks.addEventListener("pointerup", endDrag);
  el.tracks.addEventListener("pointercancel", endDrag);
  el.tracks.addEventListener("dblclick", (e) => {
    const hit = laneHit(e);
    if (!hit) return;
    const h = hitTest(hit.track, hit.x, hit.y);
    if (h.clip) {
      // double-click a clip: select exactly that clip
      S.selection = { start: h.clip.start, end: clipEnd(h.clip), trackIds: [hit.track.id] };
      S.playhead = h.clip.start;
      updateUI();
      drawAll();
    }
  });

  // Ruler: click / drag to move the playhead
  let rulerDrag = false;
  const rulerTime = (e) => Math.max(0, xToTime(e.clientX - el.ruler.getBoundingClientRect().left));
  el.ruler.addEventListener("pointerdown", (e) => {
    if (e.button !== 0) return;
    rulerDrag = true;
    el.ruler.setPointerCapture(e.pointerId);
    seek(rulerTime(e));
  });
  el.ruler.addEventListener("pointermove", (e) => {
    if (!rulerDrag || S.playing) return;
    S.playhead = rulerTime(e);
    drawRuler();
    drawPlayhead();
    updateTimes();
  });
  el.ruler.addEventListener("pointerup", (e) => {
    if (!rulerDrag) return;
    rulerDrag = false;
    el.ruler.releasePointerCapture(e.pointerId);
    if (S.playing) seek(rulerTime(e));
  });

  // ------------------------------------------------------------------------
  // Keyboard (same guard as Simple Mode: text fields, selects and dialogs win)
  // ------------------------------------------------------------------------

  window.addEventListener("keydown", (e) => {
    if (!S.active) return;
    if (isTyping() || document.querySelector("dialog[open]")) return;
    if (!el.fxMenu.hidden && e.target.closest && e.target.closest(".menu")) return;
    const mod = e.metaKey || e.ctrlKey;
    const k = e.key.toLowerCase();

    if (e.key === " " || e.code === "Space") {
      e.preventDefault();
      if (!e.repeat) togglePlay();
      return;
    }
    if (e.key === "Backspace" || e.key === "Delete") {
      e.preventDefault();
      cutSelection();
      return;
    }
    if (mod && k === "z") { e.preventDefault(); e.shiftKey ? redo() : undo(); return; }
    if (mod && k === "y") { e.preventDefault(); redo(); return; }
    if (mod && k === "b") { e.preventDefault(); splitAtPlayhead(); return; }
    if (mod && k === "o") { e.preventDefault(); window.Desktop.chooseFiles(); return; }
    if (mod && k === "e") { e.preventDefault(); openExportDialog(); return; }
    if (mod && k === "a") { e.preventDefault(); selectAll(); return; }
    if (mod) return;

    switch (e.key) {
      case "Escape": closeMenu(); clearSelection(); break;
      case "Enter": stopAndReturn(); break;
      case "l": case "L": setLoop(!S.loop); break;
      case "s": case "S": setSpectrogram(!S.spectrogram); break;
      case "+": case "=": zoomButton(2); break;
      case "-": case "_": zoomButton(0.5); break;
      case "0": zoomToFit(); break;
      case "z": case "Z": zoomToSelection(); break;
      case "Home": seek(0); setViewStart(0); break;
      case "End": seek(projectEnd()); setViewStart(projectEnd() - viewDuration() * 0.9); break;
      default: return;
    }
    e.preventDefault();
  });

  // ------------------------------------------------------------------------
  // Toolbar wiring
  // ------------------------------------------------------------------------

  el.open.addEventListener("click", () => window.Desktop.chooseFiles());
  el.addTrack.addEventListener("click", () => addTrack());
  el.play.addEventListener("click", togglePlay);
  el.stop.addEventListener("click", stopAndReturn);
  el.loop.addEventListener("click", () => setLoop(!S.loop));
  el.cut.addEventListener("click", cutSelection);
  el.split.addEventListener("click", splitAtPlayhead);
  el.undo.addEventListener("click", undo);
  el.redo.addEventListener("click", redo);
  el.zoomIn.addEventListener("click", () => zoomButton(2));
  el.zoomOut.addEventListener("click", () => zoomButton(0.5));
  el.zoomFit.addEventListener("click", zoomToFit);
  el.zoomSel.addEventListener("click", zoomToSelection);
  el.spectrogram.addEventListener("click", () => setSpectrogram(!S.spectrogram));
  el.exportBtn.addEventListener("click", openExportDialog);

  // ------------------------------------------------------------------------
  // Mode switching
  // ------------------------------------------------------------------------

  function setMode(mode, persist = true) {
    const advanced = mode === "advanced";
    el.modeSimple.setAttribute("aria-checked", String(!advanced));
    el.modeAdvanced.setAttribute("aria-checked", String(advanced));
    if (advanced === S.active) return;

    if (advanced) {
      if (window.editor && window.editor.stopPlayback) window.editor.stopPlayback(true);
      document.body.classList.add("mode-advanced");
      S.active = true;
      ensureContext();
      // First visit: bring Simple Mode's audio across as Track 1.
      const simple = window.editor && window.editor.state;
      if (!S.tracks.length && simple && simple.buffer) {
        const name = (el.filename.value || L("Track {n}", { n: 1 })).trim();
        const t = makeTrack(name);
        t.clips.push(makeClip(simple.buffer, 0, name));
        S.tracks.push(t);
        S.activeId = t.id;
      }
      syncRows();
      S.meter.start();
      layout();
      if (S.fit) zoomToFit();
      updateUI();
    } else {
      stopPlayback(true);
      closeMenu();
      if (S.meter) S.meter.stop();
      S.active = false;
      document.body.classList.remove("mode-advanced");
    }
    if (persist) {
      AE.setPreferences({ mode: advanced ? "advanced" : "simple" }).catch(() => {});
    }
  }

  el.modeSimple.addEventListener("click", () => setMode("simple"));
  el.modeAdvanced.addEventListener("click", () => setMode("advanced"));

  const ready = AE.getPreferences()
    .then((p) => {
      if (p.spectrogram) setSpectrogram(true, false);
      if (p.mode === "advanced") setMode("advanced", false);
    })
    .catch(() => {});

  document.addEventListener("language", () => {
    for (const row of S.rows.values()) row.root.remove();
    S.rows.clear();
    syncRows();
    updateUI();
    drawAll();
  });

  syncRows();
  updateUI();

  window.Advanced = {
    get active() { return S.active; },
    state: S,
    importFiles,
    addRecording,
    setSpectrogram,
    setMode,
    renderMix,
    position,
    undo,
    redo,
    splitAtPlayhead,
    cutSelection,
    stopPlayback,
    show,
    flash,
    fail,
    ready, // the mode of the last time is on
  };
})();
