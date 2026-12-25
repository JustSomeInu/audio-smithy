/*
 * editor.js — Simple Mode editor: loading, waveform/ruler rendering,
 * selection, transport, ripple cuts, undo/redo, zoom and export.
 */
(function () {
  "use strict";

  const { L, Ln, decimal } = window.I18n;

  const AB = window.AudioBufferUtils;
  const { clamp, formatTime } = AB;

  const CROSSFADE_MS = 5;
  const TRIM_DB = -50;               // ends quieter than this count as silence
  const TRIM_PAD_MS = 100;           // kept around the sound so attacks and tails survive
  const HISTORY_LIMIT = 100;
  const MIN_SPP = 1 / 64;            // max zoom-in: 64 px per sample
  const MAX_SCROLL_WIDTH = 4_000_000; // keep the native scroller far below browser size limits
  const HANDLE_HIT_PX = 7;
  const DRAG_THRESHOLD_PX = 3;
  const MARKER_SNAP_PX = 5;          // ruler clicks this close land exactly on a marker

  const COLORS = {
    bg: "#0e0e0e",
    laneDivider: "#2a2a2a",
    centerLine: "#262626",
    wave: "rgba(53, 220, 147, 0.42)",
    waveSel: "#35dc93",
    selBg: "rgba(53, 220, 147, 0.11)",
    handle: "#35dc93",
    playhead: "#ffffff",
    marker: "#39e6f9",
    hover: "rgba(255, 255, 255, 0.18)",
    rulerText: "#8a8a8a",
    rulerTick: "#3a3a3a",
    rulerTickMajor: "#5a5a5a",
  };

  // ------------------------------------------------------------------------
  // DOM
  // ------------------------------------------------------------------------

  const $ = (id) => document.getElementById(id);
  const el = {
    filename: $("filename"),
    open: $("btn-open"),
    browse: $("btn-browse"),
    play: $("btn-play"),
    stop: $("btn-stop"),
    loop: $("btn-loop"),
    cut: $("btn-cut"),
    trim: $("btn-trim"),
    undo: $("btn-undo"),
    redo: $("btn-redo"),
    zoomIn: $("btn-zoom-in"),
    marker: $("btn-marker"),
    sections: $("btn-sections"),
    fx: $("btn-fx"),
    fxMenu: $("fx-menu"),
    zoomOut: $("btn-zoom-out"),
    zoomFit: $("btn-zoom-fit"),
    zoomSel: $("btn-zoom-sel"),
    exportFmt: $("export-format"),
    tags: $("btn-tags"),
    exportBtn: $("btn-export"),
    timeline: $("timeline"),
    ruler: $("ruler"),
    lane: $("lane"),
    wave: $("wave"),
    overlay: $("overlay"),
    scroller: $("scroller"),
    scrollContent: $("scroll-content"),
    dropzone: $("dropzone"),
    busy: $("busy"),
    busyText: $("busy-text"),
    tPos: $("t-pos"),
    tSelStart: $("t-sel-start"),
    tSelEnd: $("t-sel-end"),
    tSelLen: $("t-sel-len"),
    tTotal: $("t-total"),
    info: $("info"),
    message: $("message"),
    tooltip: $("tooltip"),
  };

  // ------------------------------------------------------------------------
  // State (positions are in samples)
  // ------------------------------------------------------------------------

  const state = {
    ctx: null,
    buffer: null,
    peaks: null,
    sourceInfo: null,

    spp: 1,          // samples per CSS pixel
    fit: true,       // keep zoom-to-fit on resize
    viewStart: 0,    // first visible sample
    viewW: 0,        // lane width in CSS px
    viewH: 0,

    playhead: 0,
    selection: null, // { start, end } or null
    hoverX: null,
    markers: [],     // sorted { pos, name }; replaced on every change, never mutated

    playing: false,
    loop: false,
    source: null,
    play: null,      // { ctxStart, from, to, regionStart, regionEnd, loop, returnTo }

    undoStack: [],
    redoStack: [],
    unsaved: false,  // edits that were not exported
  };

  // ------------------------------------------------------------------------
  // Utilities
  // ------------------------------------------------------------------------

  const sr = () => (state.buffer ? state.buffer.sampleRate : 48000);
  const len = () => (state.buffer ? state.buffer.length : 0);
  const toSec = (samples) => samples / sr();
  const xToSample = (x) => state.viewStart + x * state.spp;
  const sampleToX = (s) => (s - state.viewStart) / state.spp;
  const fitSpp = () => Math.max(MIN_SPP, len() / Math.max(1, state.viewW));
  const maxViewStart = () => Math.max(0, len() - state.viewW * state.spp);

  function ensureContext() {
    if (!state.ctx) {
      const Ctx = window.AudioContext || window.webkitAudioContext;
      state.ctx = new Ctx({ latencyHint: "interactive" });
    }
    if (state.ctx.state === "suspended") state.ctx.resume();
    return state.ctx;
  }

  let messageTimer = 0;
  function flash(text, kind = "") {
    window.Desktop.report(null);
    el.message.textContent = el.message.title = text;
    el.message.className = `message ${kind}`;
    el.info.classList.toggle("covered", !!text); // in a narrow window they share the place
    clearTimeout(messageTimer);
    if (text && kind !== "error") messageTimer = setTimeout(() => flash(""), 4000);
  }

  /** Something went wrong that is not the user's doing: say so and offer a report. */
  function fail(err, step) {
    console.error(err);
    const text = err.message || String(err);
    flash(text, "error");
    window.Desktop.report(err.english || text, step);
  }

  function setBusy(text) {
    el.busy.hidden = !text;
    if (text) el.busyText.textContent = text;
  }

  function isTyping() {
    const a = document.activeElement;
    if (!a) return false;
    return a.tagName === "INPUT" || a.tagName === "TEXTAREA" || a.tagName === "SELECT" || a.isContentEditable;
  }

  // ------------------------------------------------------------------------
  // Preferences (persisted by the backend in the OS config directory)
  // ------------------------------------------------------------------------

  async function loadPrefs() {
    try {
      const prefs = await AE.getPreferences();
      if (prefs.language !== "auto") window.I18n.setLanguage(prefs.language);
      if ([...el.exportFmt.options].some((o) => o.value === prefs.export_format)) {
        el.exportFmt.value = prefs.export_format;
      }
      setLoop(!!prefs.loop, false);
    } catch { /* offline / static: ignore */ }
  }

  function savePrefs(update) {
    AE.setPreferences(update).catch(() => {});
  }

  // ------------------------------------------------------------------------
  // Loading
  // ------------------------------------------------------------------------

  async function loadFile(file) {
    if (!file) return;
    stopPlayback(false);
    window.Desktop.names.add(file.name);
    try {
      setBusy(L("Converting with FFmpeg…"));
      const meta = await AE.importFile(file);
      setBusy(L("Decoding…"));
      const data = await AE.getAudio(meta.id);
      const buffer = await AB.decode(data, ensureContext());

      AE.discardAudio(meta.id).catch(() => {}); // the page has it now
      el.filename.value = meta.name || L("untitled");
      show(buffer, { source: meta.source, tags: meta.source.tags });
      flash(L("Loaded {name}", { name: file.name }), "ok");
    } catch (err) {
      fail(err, "open");
    } finally {
      setBusy(null);
    }
  }

  /** Start with `buffer` as the open file and an empty history. */
  function show(buffer, { source = null, markers = [], playhead = 0, tags = {} } = {}) {
    state.sourceInfo = source;
    setTags(tags);
    state.undoStack = [];
    state.redoStack = [];
    state.unsaved = false;
    state.selection = null;
    state.markers = markers;
    state.playhead = playhead;
    setBuffer(buffer);
    el.dropzone.classList.add("hidden");
    el.timeline.hidden = false;
    layout();
    zoomToFit();
  }

  /** Title and artist for the exported file, at first those of the opened one. */
  function setTags({ title, artist }) {
    state.tags = { title: title || "", artist: artist || "" };
    const text = [title, artist].filter(Boolean).join(" · ");
    el.tags.setAttribute("aria-pressed", String(!!text));
    el.tags.dataset.tip = L("Title & artist") + (text ? `: ${text}` : "");
  }

  function setBuffer(buffer, peaks) {
    state.buffer = buffer;
    state.peaks = peaks || new AB.PeakCache(buffer);
    state.playhead = clamp(state.playhead, 0, buffer.length);
    if (state.fit) state.spp = fitSpp();
    state.spp = clamp(state.spp, MIN_SPP, fitSpp());
    state.viewStart = clamp(state.viewStart, 0, maxViewStart());
    updateInfo();
    syncScrollbar();
    updateUI();
    drawAll();
  }

  function updateInfo() {
    const b = state.buffer;
    if (!b) return (el.info.textContent = "");
    const ch = b.numberOfChannels === 1 ? L("mono") : b.numberOfChannels === 2 ? L("stereo") : L("{n} ch", { n: b.numberOfChannels });
    const src = state.sourceInfo ? ` · ${state.sourceInfo.codec}` : "";
    el.info.textContent = `${decimal((b.sampleRate / 1000).toFixed(b.sampleRate % 1000 ? 1 : 0))} kHz · ${ch}${src}`;
    el.tTotal.textContent = formatTime(b.duration);
  }

  // ------------------------------------------------------------------------
  // Layout / canvas sizing (devicePixelRatio aware)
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
    if (el.timeline.hidden || !el.lane.clientWidth) return; // hidden (e.g. Advanced Mode)
    const rect = el.wave.getBoundingClientRect();
    state.viewW = Math.max(1, rect.width);
    state.viewH = Math.max(1, rect.height);
    sizeCanvas(el.wave, state.viewW, state.viewH);
    sizeCanvas(el.overlay, state.viewW, state.viewH);
    sizeCanvas(el.ruler, el.ruler.clientWidth, el.ruler.clientHeight);
    if (state.buffer) {
      if (state.fit) state.spp = fitSpp();
      state.spp = clamp(state.spp, MIN_SPP, fitSpp());
      state.viewStart = clamp(state.viewStart, 0, maxViewStart());
      syncScrollbar();
    }
    drawAll();
  }

  new ResizeObserver(() => layout()).observe(el.lane);
  window.matchMedia(`(resolution: ${window.devicePixelRatio}dppx)`).addEventListener?.("change", layout);

  // ------------------------------------------------------------------------
  // Scrolling — viewStart is the source of truth; the native scrollbar is a
  // proportional proxy so very deep zoom never exceeds browser size limits.
  // ------------------------------------------------------------------------

  let syncingScroll = false;

  function syncScrollbar() {
    const total = len() / state.spp;
    const contentW = Math.min(total, MAX_SCROLL_WIDTH);
    el.scrollContent.style.width = `${Math.ceil(Math.max(contentW, state.viewW))}px`;
    const maxScroll = el.scroller.scrollWidth - el.scroller.clientWidth;
    const mv = maxViewStart();
    const target = mv > 0 ? Math.round((state.viewStart / mv) * maxScroll) : 0;
    if (Math.abs(el.scroller.scrollLeft - target) >= 1) {
      syncingScroll = true;
      el.scroller.scrollLeft = target;
    }
  }

  el.scroller.addEventListener("scroll", () => {
    if (syncingScroll) {
      syncingScroll = false;
      return;
    }
    const maxScroll = el.scroller.scrollWidth - el.scroller.clientWidth;
    state.viewStart = maxScroll > 0 ? (el.scroller.scrollLeft / maxScroll) * maxViewStart() : 0;
    drawAll();
  });

  function setViewStart(v) {
    state.viewStart = clamp(v, 0, maxViewStart());
    syncScrollbar();
    drawAll();
  }

  el.scroller.addEventListener(
    "wheel",
    (e) => {
      if (!state.buffer) return;
      e.preventDefault();
      const rect = el.scroller.getBoundingClientRect();
      const x = e.clientX - rect.left;
      const unit = e.deltaMode === 1 ? 16 : e.deltaMode === 2 ? state.viewW : 1;
      if (e.ctrlKey || e.metaKey) {
        // Pinch-zoom on trackpads arrives as ctrl+wheel.
        zoomAt(Math.exp(e.deltaY * unit * 0.01), xToSample(x), x);
      } else {
        const d = Math.abs(e.deltaX) > Math.abs(e.deltaY) ? e.deltaX : e.deltaY;
        setViewStart(state.viewStart + d * unit * state.spp);
      }
    },
    { passive: false }
  );

  // ------------------------------------------------------------------------
  // Zoom
  // ------------------------------------------------------------------------

  function zoomAt(factor, anchorSample, anchorX) {
    if (!state.buffer) return;
    const max = fitSpp();
    const spp = clamp(state.spp * factor, MIN_SPP, max);
    state.spp = spp;
    state.fit = spp >= max;
    state.viewStart = clamp(anchorSample - anchorX * spp, 0, maxViewStart());
    syncScrollbar();
    updateUI();
    drawAll();
  }

  function zoomButton(factor) {
    // Anchor on the playhead if it's on screen, else on the view center.
    const px = sampleToX(currentPosition());
    const anchorX = px >= 0 && px <= state.viewW ? px : state.viewW / 2;
    zoomAt(factor, xToSample(anchorX), anchorX);
  }

  function zoomToFit() {
    if (!state.buffer) return;
    state.fit = true;
    state.spp = fitSpp();
    state.viewStart = 0;
    syncScrollbar();
    updateUI();
    drawAll();
  }

  /** Fill 90% of the view with the selection. */
  function zoomToSelection() {
    const sel = state.selection;
    if (!state.buffer || !sel) return;
    const span = Math.max(1, sel.end - sel.start);
    const max = fitSpp();
    state.spp = clamp(span / (state.viewW * 0.9), MIN_SPP, max);
    state.fit = state.spp >= max;
    state.viewStart = clamp((sel.start + sel.end - state.viewW * state.spp) / 2, 0, maxViewStart());
    syncScrollbar();
    updateUI();
    drawAll();
  }

  // ------------------------------------------------------------------------
  // Drawing
  // ------------------------------------------------------------------------

  let drawQueued = false;
  function drawAll() {
    if (drawQueued) return;
    drawQueued = true;
    requestAnimationFrame(() => {
      drawQueued = false;
      drawWave();
      drawRuler();
      drawOverlay();
    });
  }

  function drawWave() {
    const c = el.wave;
    const g = c.getContext("2d");
    const W = c.width;
    const H = c.height;
    const dpr = W / state.viewW;
    g.setTransform(1, 0, 0, 1, 0, 0);
    g.fillStyle = COLORS.bg;
    g.fillRect(0, 0, W, H);
    const b = state.buffer;
    if (!b) return;

    const sppDev = state.spp / dpr; // samples per device pixel
    const sel = state.selection;
    const selX0 = sel ? Math.floor(sampleToX(sel.start) * dpr) : -1;
    const selX1 = sel ? Math.ceil(sampleToX(sel.end) * dpr) : -1;

    // Selection background
    if (sel) {
      g.fillStyle = COLORS.selBg;
      g.fillRect(selX0, 0, selX1 - selX0, H);
    }

    const nCh = b.numberOfChannels;
    const laneH = H / nCh;
    const endX = Math.min(W, Math.ceil(sampleToX(b.length) * dpr));

    for (let ch = 0; ch < nCh; ch++) {
      const top = ch * laneH;
      const mid = top + laneH / 2;
      const amp = laneH / 2 - 3 * dpr;

      g.fillStyle = COLORS.centerLine;
      g.fillRect(0, Math.round(mid), endX, Math.max(1, Math.round(dpr / 2)));
      if (ch > 0) {
        g.fillStyle = COLORS.laneDivider;
        g.fillRect(0, Math.round(top), W, Math.max(1, Math.round(dpr)));
      }

      if (sppDev < 1) {
        drawSampleLine(g, ch, mid, amp, dpr, sel);
        continue;
      }

      const base = new Path2D();
      const hot = new Path2D();
      for (let x = 0; x < endX; x++) {
        const s0 = state.viewStart + x * sppDev;
        const r = state.peaks.range(ch, s0, s0 + sppDev);
        if (!r) break;
        const y0 = mid - clamp(r[1], -1, 1) * amp;
        const y1 = mid - clamp(r[0], -1, 1) * amp;
        const h = Math.max(1, y1 - y0);
        (sel && x >= selX0 && x < selX1 ? hot : base).rect(x, y0, 1, h);
      }
      g.fillStyle = COLORS.wave;
      g.fill(base);
      g.fillStyle = COLORS.waveSel;
      g.fill(hot);
    }

    // Selection edge handles
    if (sel) {
      g.fillStyle = COLORS.handle;
      const hw = Math.max(1, Math.round(dpr));
      const tab = 6 * dpr;
      for (const [x, dir] of [[selX0, 1], [selX1 - hw, -1]]) {
        g.fillRect(x, 0, hw, H);
        // grip tabs at top and bottom, pointing into the selection
        g.beginPath();
        g.moveTo(x, 0); g.lineTo(x + dir * tab * 1.4, 0); g.lineTo(x, tab * 1.6); g.closePath(); g.fill();
        g.beginPath();
        g.moveTo(x, H); g.lineTo(x + dir * tab * 1.4, H); g.lineTo(x, H - tab * 1.6); g.closePath(); g.fill();
      }
    }
  }

  /** Zoomed in past 1 sample/pixel: draw the actual sample curve + sample dots. */
  function drawSampleLine(g, ch, mid, amp, dpr, sel) {
    const data = state.buffer.getChannelData(ch);
    const first = Math.max(0, Math.floor(state.viewStart));
    const last = Math.min(data.length - 1, Math.ceil(state.viewStart + state.viewW * state.spp));
    const pxPerSample = dpr / state.spp;
    const X = (i) => (i - state.viewStart) * pxPerSample;
    const Y = (i) => mid - clamp(data[i], -1, 1) * amp;

    g.lineWidth = Math.max(1, dpr);
    g.strokeStyle = COLORS.wave;
    g.beginPath();
    for (let i = first; i <= last; i++) (i === first ? g.moveTo : g.lineTo).call(g, X(i), Y(i));
    g.stroke();

    if (sel) {
      const a = Math.max(first, Math.ceil(sel.start) - 1);
      const z = Math.min(last, Math.floor(sel.end));
      if (z > a) {
        g.save();
        g.beginPath();
        g.rect(sampleToX(sel.start) * dpr, 0, (sel.end - sel.start) * pxPerSample, g.canvas.height);
        g.clip();
        g.strokeStyle = COLORS.waveSel;
        g.beginPath();
        for (let i = a; i <= z + 1 && i < data.length; i++) (i === a ? g.moveTo : g.lineTo).call(g, X(i), Y(i));
        g.stroke();
        g.restore();
      }
    }

    if (pxPerSample >= 6 * dpr) {
      const r = Math.min(3 * dpr, pxPerSample / 4);
      for (let i = first; i <= last; i++) {
        const inSel = sel && i >= sel.start && i < sel.end;
        g.fillStyle = inSel ? COLORS.waveSel : COLORS.wave;
        g.fillRect(X(i) - r / 2, Y(i) - r / 2, r, r);
      }
    }
  }

  const TICK_STEPS = [
    0.0005, 0.001, 0.002, 0.005, 0.01, 0.02, 0.05, 0.1, 0.2, 0.5,
    1, 2, 5, 10, 15, 30, 60, 120, 300, 600, 900, 1800, 3600,
  ];

  function drawRuler() {
    const c = el.ruler;
    const g = c.getContext("2d");
    const dpr = window.devicePixelRatio || 1;
    const W = c.width / dpr;
    const H = c.height / dpr;
    g.setTransform(dpr, 0, 0, dpr, 0, 0);
    g.fillStyle = "#161616";
    g.fillRect(0, 0, W, H);
    if (!state.buffer) return;

    const secPerPx = state.spp / sr();
    const minLabelPx = 96;
    const step = TICK_STEPS.find((s) => s / secPerPx >= minLabelPx) || TICK_STEPS[TICK_STEPS.length - 1];
    const lead = String(step).replace(/[0.]/g, "")[0];
    const minor = step / (lead === "2" ? 4 : lead === "1" && step >= 60 ? 4 : 5);

    const t0 = toSec(state.viewStart);
    const t1 = t0 + state.viewW * secPerPx;
    const endX = sampleToX(len());

    // minor ticks
    g.fillStyle = COLORS.rulerTick;
    for (let i = Math.floor(t0 / minor); i * minor <= t1; i++) {
      const x = Math.round((i * minor - t0) / secPerPx) + 0.5;
      if (x > endX + 1) break;
      g.fillRect(x - 0.5, H - 6, 1, 6);
    }

    // major ticks + labels
    g.font = `11px ${getComputedStyle(document.body).getPropertyValue("--mono")}`;
    g.textBaseline = "top";
    for (let i = Math.floor(t0 / step); i * step <= t1; i++) {
      const t = i * step;
      const x = Math.round((t - t0) / secPerPx);
      if (x > endX + 1) break;
      g.fillStyle = COLORS.rulerTickMajor;
      g.fillRect(x, H - 13, 1, 13);
      g.fillStyle = COLORS.rulerText;
      g.fillText(formatTime(t), x + 4, 5);
    }

    // marker flags, numbered like the section (and exported file) each one starts
    const firstNo = state.markers.length && state.markers[0].pos === 0 ? 1 : 2;
    state.markers.forEach((m, i) => {
      const x = Math.round(sampleToX(m.pos));
      const label = m.name ? `${i + firstNo} ${m.name.slice(0, 24)}` : String(i + firstNo);
      const w = g.measureText(label).width + 6;
      if (x + w < 0 || x > W) return;
      g.fillStyle = COLORS.marker;
      g.fillRect(x, H - 13, w, 12);
      g.fillStyle = COLORS.bg;
      g.fillText(label, x + 3, H - 12);
    });

    // playhead marker on ruler
    const px = sampleToX(currentPosition());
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

  function drawOverlay() {
    const c = el.overlay;
    const g = c.getContext("2d");
    const dpr = c.width / state.viewW;
    g.setTransform(1, 0, 0, 1, 0, 0);
    g.clearRect(0, 0, c.width, c.height);
    if (!state.buffer) return;

    g.fillStyle = COLORS.marker;
    for (const m of state.markers) {
      const x = Math.round(sampleToX(m.pos) * dpr);
      if (x >= 0 && x <= c.width) g.fillRect(x, 0, Math.max(1, Math.round(dpr)), c.height);
    }

    if (state.hoverX != null && !dragging) {
      g.fillStyle = COLORS.hover;
      g.fillRect(Math.round(state.hoverX * dpr), 0, 1, c.height);
    }

    const px = Math.round(sampleToX(currentPosition()) * dpr);
    if (px >= -2 && px <= c.width + 2) {
      g.fillStyle = COLORS.playhead;
      g.fillRect(px, 0, Math.max(1, Math.round(dpr)), c.height);
    }
  }

  // ------------------------------------------------------------------------
  // Readouts and button state
  // ------------------------------------------------------------------------

  function updateTimes() {
    el.tPos.textContent = formatTime(toSec(currentPosition()));
    const sel = state.selection;
    for (const node of [el.tSelStart, el.tSelEnd, el.tSelLen]) node.classList.toggle("dim", !sel);
    if (sel) {
      el.tSelStart.textContent = formatTime(toSec(sel.start));
      el.tSelEnd.textContent = formatTime(toSec(sel.end));
      el.tSelLen.textContent = formatTime(toSec(sel.end - sel.start));
    } else {
      el.tSelStart.textContent = el.tSelEnd.textContent = el.tSelLen.textContent = decimal("--:--.---");
    }
  }

  function updateUI() {
    const has = !!state.buffer;
    el.play.disabled = el.stop.disabled = el.loop.disabled = !has;
    el.zoomFit.disabled = !has || state.fit;
    el.zoomSel.disabled = !has || !state.selection;
    el.zoomOut.disabled = !has || state.spp >= fitSpp();
    el.zoomIn.disabled = !has || state.spp <= MIN_SPP;
    el.exportBtn.disabled = el.tags.disabled = !has;
    el.cut.disabled = !has || !state.selection;
    el.trim.disabled = !has;
    el.marker.disabled = el.sections.disabled = el.fx.disabled = !has;
    el.undo.disabled = !state.undoStack.length;
    el.redo.disabled = !state.redoStack.length;
    el.play.classList.toggle("playing", state.playing);
    updateTimes();
  }

  // ------------------------------------------------------------------------
  // Transport
  // ------------------------------------------------------------------------

  function currentPosition() {
    const p = state.play;
    if (!state.playing || !p) return state.playhead;
    const ctx = state.ctx;
    const latency = (ctx.outputLatency || 0) + (ctx.baseLatency || 0);
    const elapsed = Math.max(0, ctx.currentTime - p.ctxStart - latency) * sr();
    let pos = p.from + elapsed;
    if (p.loop && pos >= p.regionEnd) {
      const span = p.regionEnd - p.regionStart;
      pos = span > 0 ? p.regionStart + ((pos - p.regionEnd) % span) : p.regionStart;
    }
    return Math.min(pos, p.to);
  }

  function startPlayback() {
    const b = state.buffer;
    if (!b) return;
    const ctx = ensureContext();
    const sel = state.selection;

    let regionStart = 0;
    let regionEnd = b.length;
    let from = state.playhead;
    if (sel) {
      regionStart = sel.start;
      regionEnd = sel.end;
      if (from < sel.start || from >= sel.end) from = sel.start;
    } else if (from >= b.length - 1) {
      from = 0;
    }
    if (regionEnd - regionStart < 1) return;

    const src = ctx.createBufferSource();
    src.buffer = b;
    src.connect(ctx.destination);
    const rate = b.sampleRate;
    if (state.loop) {
      src.loop = true;
      src.loopStart = regionStart / rate;
      src.loopEnd = regionEnd / rate;
      src.start(0, from / rate);
    } else {
      src.start(0, from / rate, (regionEnd - from) / rate);
    }
    src.onended = () => {
      if (state.source !== src) return; // replaced or stopped manually
      // natural end: go back to where playback started
      state.source = null;
      state.playing = false;
      state.playhead = state.play.returnTo;
      state.play = null;
      updateUI();
      drawAll();
    };

    state.source = src;
    state.playing = true;
    state.play = {
      ctxStart: ctx.currentTime,
      from,
      to: state.loop ? Infinity : regionEnd,
      regionStart,
      regionEnd,
      loop: state.loop,
      returnTo: from,
    };
    updateUI();
    tick();
  }

  /** Stop the source. keepPosition=true leaves the playhead where audio was (pause). */
  function stopPlayback(keepPosition = true) {
    if (!state.playing) return;
    const pos = currentPosition();
    const returnTo = state.play ? state.play.returnTo : state.playhead;
    const src = state.source;
    state.source = null;
    state.playing = false;
    state.play = null;
    if (src) {
      src.onended = null;
      try { src.stop(); } catch { /* already stopped */ }
      src.disconnect();
    }
    state.playhead = keepPosition ? clamp(pos, 0, len()) : returnTo;
    updateUI();
    drawAll();
  }

  function togglePlay() {
    if (!state.buffer) return;
    if (state.playing) stopPlayback(true);
    else startPlayback();
  }

  function stopAndReturn() {
    if (state.playing) stopPlayback(false);
    else state.playhead = state.selection ? state.selection.start : 0;
    updateUI();
    drawAll();
  }

  function setLoop(on, persist = true) {
    state.loop = on;
    el.loop.setAttribute("aria-pressed", String(on));
    if (persist) savePrefs({ loop: on });
    if (state.playing) {
      // restart seamlessly from the current position with the new loop mode
      const pos = currentPosition();
      const returnTo = state.play.returnTo;
      stopPlayback(true);
      state.playhead = pos;
      startPlayback();
      if (state.play) state.play.returnTo = returnTo;
    }
  }

  function seek(sample) {
    const wasPlaying = state.playing;
    if (wasPlaying) stopPlayback(true);
    state.playhead = clamp(sample, 0, len());
    if (wasPlaying) startPlayback();
    updateUI();
    drawAll();
  }

  let ticking = false;
  function tick() {
    if (ticking) return;
    ticking = true;
    const frame = () => {
      if (!state.playing) {
        ticking = false;
        return;
      }
      // page the view to follow the playhead
      const x = sampleToX(currentPosition());
      if (!dragging && (x > state.viewW - 4 || x < 0)) {
        setViewStart(currentPosition() - state.viewW * state.spp * 0.05);
      }
      drawRuler();
      drawOverlay();
      el.tPos.textContent = formatTime(toSec(currentPosition()));
      requestAnimationFrame(frame);
    };
    requestAnimationFrame(frame);
  }

  // ------------------------------------------------------------------------
  // History
  // ------------------------------------------------------------------------

  function snapshot() {
    return {
      buffer: state.buffer,
      peaks: state.peaks,
      selection: state.selection && { ...state.selection },
      markers: state.markers,
      playhead: state.playhead,
    };
  }

  function restore(snap) {
    state.selection = snap.selection && { ...snap.selection };
    state.markers = snap.markers;
    state.playhead = snap.playhead;
    setBuffer(snap.buffer, snap.peaks);
  }

  function pushHistory() {
    state.undoStack.push(snapshot());
    if (state.undoStack.length > HISTORY_LIMIT) state.undoStack.shift();
    state.redoStack.length = 0;
    state.unsaved = true;
  }

  function undo() {
    if (!state.undoStack.length) return;
    stopPlayback(true);
    state.redoStack.push(snapshot());
    restore(state.undoStack.pop());
    flash(L("Undo"));
  }

  function redo() {
    if (!state.redoStack.length) return;
    stopPlayback(true);
    state.undoStack.push(snapshot());
    restore(state.redoStack.pop());
    flash(L("Redo"));
  }

  // ------------------------------------------------------------------------
  // Editing
  // ------------------------------------------------------------------------

  function cutSelection() {
    const sel = state.selection;
    if (!state.buffer || !sel) return;
    const start = Math.round(sel.start);
    const end = Math.round(sel.end);
    if (end - start < 1) return;
    stopPlayback(true);
    pushHistory();
    const next = AB.rippleDelete(state.buffer, start, end, CROSSFADE_MS);
    state.selection = null;
    state.markers = AB.markersAfterCut(state.markers, start, end);
    state.playhead = Math.min(start, next.length);
    setBuffer(next);
    flash(L("Cut {time}", { time: formatTime(toSec(end - start)) }), "ok");
  }

  /** Keep only the selection; without one, drop the silence at both ends. */
  function trim() {
    const b = state.buffer;
    if (!b) return;
    let start = 0;
    let end = b.length;
    const sel = state.selection;
    if (sel) {
      start = Math.round(sel.start);
      end = Math.round(sel.end);
    } else {
      const sound = AB.soundBounds(b, TRIM_DB);
      if (!sound) return flash(L("Nothing louder than silence to keep"));
      const pad = Math.round((b.sampleRate * TRIM_PAD_MS) / 1000);
      start = Math.max(0, sound.start - pad);
      end = Math.min(b.length, sound.end + pad);
    }
    if (end - start < 1) return;
    const removed = b.length - (end - start);
    if (!removed) return flash(L("Nothing to trim"));
    stopPlayback(true);
    pushHistory();
    state.selection = null;
    state.markers = AB.markersAfterCrop(state.markers, start, end);
    state.playhead = clamp(state.playhead - start, 0, end - start);
    setBuffer(AB.crop(b, start, end, CROSSFADE_MS));
    flash(L("Trimmed {time}", { time: formatTime(toSec(removed)) }), "ok");
  }

  /** Swap in a processed version of the same length, so selection and markers still fit. */
  function replaceBuffer(buffer, message) {
    pushHistory();
    setBuffer(buffer);
    flash(message, "ok");
  }

  function reduceNoise() {
    if (!state.buffer || !el.busy.hidden) return;
    stopPlayback(true);
    const b = state.buffer;
    const sel = state.selection;
    window.NoiseReduction.open({
      pieces: [{ buffer: b, at: 0 }],
      selection: sel && { piece: 0, start: Math.round(sel.start), end: Math.round(sel.end) },
      // The end of a selected pause shows both the noise and what follows it.
      position: toSec(sel ? sel.end : state.playhead),
      target: `${L("Whole file")} · ${formatTime(b.duration)}`,
      ctx: ensureContext(),
      onApply: ([cleaned], message) => replaceBuffer(cleaned, message),
      onCancel: () => flash(L("Noise reduction cancelled")),
    });
  }

  function normalizeLoudness() {
    if (!state.buffer || !el.busy.hidden) return;
    stopPlayback(true);
    window.Loudness.open({
      buffer: state.buffer,
      target: `${L("Whole file")} · ${formatTime(state.buffer.duration)}`,
      onApply: replaceBuffer,
    });
  }

  /** What the tools below work on: the selection, else the whole file. */
  function toolRange() {
    const b = state.buffer;
    const sel = state.selection || { start: 0, end: b.length };
    const [start, end] = [Math.round(sel.start), Math.round(sel.end)];
    return {
      offset: start / b.sampleRate,
      target: `${state.selection ? L("Selection") : L("Whole file")} · ${formatTime((end - start) / b.sampleRate)}`,
      wav: () => AB.encodeWavBlob(state.selection ? AB.slice(b, start, end) : b),
    };
  }

  function speechToText() {
    if (!state.buffer || !el.busy.hidden) return;
    stopPlayback(true);
    window.Speech.open({ ...toolRange(), name: el.filename.value });
  }

  function separateVoice() {
    if (!state.buffer || !el.busy.hidden) return;
    stopPlayback(true);
    const { target, wav } = toolRange();
    const [format, tags, name] = [el.exportFmt.value, state.tags, (el.filename.value || "edit").trim() || "edit"];
    window.Separate.open({
      target,
      wav,
      // As with the export button.
      save: async (part, title) => (await AE.exportAudio(part, { format, tags, filename: `${name} - ${title}` })).file_name || null,
    });
  }

  function selectAll() {
    if (!state.buffer) return;
    state.selection = { start: 0, end: len() };
    updateUI();
    drawAll();
  }

  function clearSelection() {
    if (!state.selection) return;
    state.selection = null;
    updateUI();
    drawAll();
  }

  // ------------------------------------------------------------------------
  // Markers
  // ------------------------------------------------------------------------

  function setMarkers(markers) {
    pushHistory();
    state.markers = [...markers].sort((a, b) => a.pos - b.pos);
    updateUI();
    drawAll();
  }

  /** Add a marker at the playhead, or remove the one already there (within 10 ms). */
  function toggleMarker() {
    if (!state.buffer) return;
    const pos = Math.round(currentPosition());
    const here = state.markers.find((m) => Math.abs(m.pos - pos) <= sr() * 0.01);
    if (here) {
      setMarkers(state.markers.filter((m) => m !== here));
      flash(L("Marker removed"));
    } else if (pos < len()) {
      setMarkers([...state.markers, { pos, name: "" }]);
      flash(L("Marker at {time}", { time: formatTime(toSec(pos)) }), "ok");
    }
  }

  /** Move the playhead to the previous (-1) or next (+1) marker. */
  function jumpToMarker(dir) {
    if (!state.buffer || !state.markers.length) return;
    const pos = currentPosition();
    // While playing, a marker only just passed doesn't count, so repeated presses keep going back.
    const slack = state.playing ? sr() * 0.5 : 0.5;
    const target =
      dir > 0
        ? state.markers.find((m) => m.pos > pos + 0.5)
        : [...state.markers].reverse().find((m) => m.pos < pos - slack) || { pos: 0 };
    if (target) goTo(target.pos);
  }

  function goTo(pos) {
    // Playback is confined to a selection, so one that excludes the target has to go.
    const sel = state.selection;
    if (sel && (pos < sel.start || pos >= sel.end)) state.selection = null;
    seek(pos);
    const x = sampleToX(pos);
    if (x < 0 || x > state.viewW) setViewStart(pos - state.viewW * state.spp * 0.1);
  }

  /** Marker within a few pixels of ruler position x, else the plain sample position. */
  function rulerSample(x) {
    const near = state.markers.find((m) => Math.abs(sampleToX(m.pos) - x) <= MARKER_SNAP_PX);
    return near ? near.pos : xToSample(x);
  }

  function openSections() {
    if (!state.buffer || !el.busy.hidden) return;
    stopPlayback(true);
    window.Sections.open({
      buffer: state.buffer,
      getMarkers: () => state.markers,
      setMarkers,
      goTo,
      formats: el.exportFmt,
      onExport: exportSections,
    });
  }

  /** Write each section to its own numbered file. Resolves to the saved files, or null if cancelled. */
  async function exportSections(list) {
    const buffer = state.buffer;
    const fmt = el.exportFmt.value;
    const base = (el.filename.value || "edit").trim() || "edit";
    const all = AB.sections(state.markers, buffer.length);
    const digits = Math.max(2, String(all.length).length);
    const saved = [];
    try {
      setBusy(L("Choose a folder…"));
      const folder = await AE.pickExportFolder();
      if (!folder) return null;
      for (const [i, s] of list.entries()) {
        setBusy(L("Encoding {n} of {total}…", { n: i + 1, total: list.length }));
        const no = String(all.findIndex((a) => a.start === s.start) + 1).padStart(digits, "0");
        const wav = AB.encodeWavBlob(AB.slice(buffer, s.start, s.end));
        const filename = `${base} - ${no}${s.name ? ` ${s.name}` : ""}`.replace(/[\\/]/g, "_");
        saved.push(await AE.exportSection(wav, { format: fmt, filename, tags: { ...state.tags, title: s.name || state.tags.title } }));
      }
      if (saved.length === all.length) state.unsaved = false;
      flash(Ln(saved.length, "Exported {n} file to {folder}", "Exported {n} files to {folder}", { folder }), "ok");
    } catch (err) {
      const done = saved.length ? ` (${L("{n} of {total} files were saved", { n: saved.length, total: list.length })})` : "";
      fail(Object.assign(new Error(`${err.message || err}${done}`), { english: err.english }), "split export");
    } finally {
      setBusy(null);
    }
    return saved;
  }

  // ------------------------------------------------------------------------
  // Pointer interaction: selection, handles, seeking
  // ------------------------------------------------------------------------

  let dragging = null; // { mode: 'pending'|'select'|'edge', anchor, startX, pointerId }
  let autoScrollRaf = 0;
  let lastPointerX = 0;

  function laneX(e) {
    return e.clientX - el.scroller.getBoundingClientRect().left;
  }

  function hitHandle(x) {
    const sel = state.selection;
    if (!sel) return null;
    const xs = sampleToX(sel.start);
    const xe = sampleToX(sel.end);
    const ds = Math.abs(x - xs);
    const de = Math.abs(x - xe);
    if (Math.min(ds, de) > HANDLE_HIT_PX) return null;
    return ds <= de ? "start" : "end";
  }

  function applyDrag(x) {
    const s = clamp(xToSample(x), 0, len());
    const a = dragging.anchor;
    state.selection = { start: Math.min(a, s), end: Math.max(a, s) };
    if (!state.playing) state.playhead = state.selection.start;
    updateUI();
    drawAll();
  }

  function autoScroll() {
    autoScrollRaf = 0;
    if (!dragging || dragging.mode === "pending") return;
    const x = lastPointerX;
    let d = 0;
    if (x < 0) d = x;
    else if (x > state.viewW) d = x - state.viewW;
    if (!d) return;
    setViewStart(state.viewStart + clamp(d, -60, 60) * state.spp * 0.6);
    applyDrag(x);
    autoScrollRaf = requestAnimationFrame(autoScroll);
  }

  el.scroller.addEventListener("pointerdown", (e) => {
    if (!state.buffer || e.button !== 0) return;
    if (e.offsetY > el.scroller.clientHeight) return; // native scrollbar
    if (isTyping()) document.activeElement.blur();
    e.preventDefault();
    const x = laneX(e);
    const edge = hitHandle(x);
    el.scroller.setPointerCapture(e.pointerId);
    lastPointerX = x;

    if (edge) {
      const sel = state.selection;
      dragging = { mode: "select", anchor: edge === "start" ? sel.end : sel.start, startX: x };
      applyDrag(x);
    } else if (e.shiftKey) {
      // shift-click extends from the selection's far edge (or the playhead)
      const sel = state.selection;
      const s = xToSample(x);
      const anchor = sel ? (Math.abs(s - sel.start) > Math.abs(s - sel.end) ? sel.start : sel.end) : state.playhead;
      dragging = { mode: "select", anchor, startX: x };
      applyDrag(x);
    } else {
      dragging = { mode: "pending", anchor: clamp(xToSample(x), 0, len()), startX: x };
    }
  });

  el.scroller.addEventListener("pointermove", (e) => {
    const x = laneX(e);
    lastPointerX = x;
    if (!dragging) {
      if (!state.buffer) return;
      state.hoverX = e.offsetY <= el.scroller.clientHeight ? x : null;
      el.scroller.classList.toggle("grab-edge", !!hitHandle(x));
      drawOverlay();
      return;
    }
    if (dragging.mode === "pending") {
      if (Math.abs(x - dragging.startX) < DRAG_THRESHOLD_PX) return;
      dragging.mode = "select";
    }
    applyDrag(x);
    if ((x < 0 || x > state.viewW) && !autoScrollRaf) autoScrollRaf = requestAnimationFrame(autoScroll);
  });

  function endDrag(e) {
    if (!dragging) return;
    const d = dragging;
    dragging = null;
    cancelAnimationFrame(autoScrollRaf);
    autoScrollRaf = 0;
    if (e && el.scroller.hasPointerCapture(e.pointerId)) el.scroller.releasePointerCapture(e.pointerId);

    if (d.mode === "pending") {
      // plain click: drop selection, move playhead
      state.selection = null;
      seek(d.anchor);
      return;
    }
    const sel = state.selection;
    if (sel && sel.end - sel.start < 1) state.selection = null;
    if (state.playing && state.selection) {
      // re-arm playback for the new region
      stopPlayback(true);
      startPlayback();
    }
    updateUI();
    drawAll();
  }

  el.scroller.addEventListener("pointerup", endDrag);
  el.scroller.addEventListener("pointercancel", endDrag);
  el.scroller.addEventListener("pointerleave", () => {
    state.hoverX = null;
    if (!dragging) drawOverlay();
  });
  el.scroller.addEventListener("dblclick", (e) => {
    if (!state.buffer || e.offsetY > el.scroller.clientHeight) return;
    // Between markers, a double-click selects that section; without markers, everything.
    const s = xToSample(laneX(e));
    const hit = AB.sections(state.markers, len()).find((x) => s >= x.start && s < x.end);
    if (!hit) return;
    state.selection = { start: hit.start, end: hit.end };
    updateUI();
    drawAll();
  });

  // Ruler: click/drag to move the playhead.
  let rulerDrag = false;
  el.ruler.addEventListener("pointerdown", (e) => {
    if (!state.buffer || e.button !== 0) return;
    rulerDrag = true;
    el.ruler.setPointerCapture(e.pointerId);
    seek(rulerSample(e.clientX - el.ruler.getBoundingClientRect().left));
  });
  el.ruler.addEventListener("pointermove", (e) => {
    if (!rulerDrag || state.playing) return;
    state.playhead = clamp(rulerSample(e.clientX - el.ruler.getBoundingClientRect().left), 0, len());
    updateTimes();
    drawAll();
  });
  el.ruler.addEventListener("pointerup", (e) => {
    if (!rulerDrag) return;
    rulerDrag = false;
    el.ruler.releasePointerCapture(e.pointerId);
    if (state.playing) seek(rulerSample(e.clientX - el.ruler.getBoundingClientRect().left));
  });

  // ------------------------------------------------------------------------
  // Export
  // ------------------------------------------------------------------------

  async function exportAudio() {
    if (!state.buffer) return;
    const { buffer } = state;
    const fmt = el.exportFmt.value;
    const name = (el.filename.value || "edit").trim() || "edit";
    const label = el.exportFmt.selectedOptions[0].textContent.trim();
    try {
      setBusy(L("Rendering {format}…", { format: label }));
      await new Promise((r) => setTimeout(r, 30)); // let the overlay paint
      const wav = AB.encodeWavBlob(buffer);
      setBusy(L("Encoding {format}…", { format: label }));
      // Without a quality: the defaults of `EncodeOptions::of`.
      const res = await AE.exportAudio(wav, { format: fmt, filename: name, tags: state.tags });
      if (!res.path) return;
      if (state.buffer === buffer) state.unsaved = false;
      flash(L("Exported {name}", { name: res.file_name }), "ok");
    } catch (err) {
      fail(err, `export ${fmt}`);
    } finally {
      setBusy(null);
    }
  }

  // ------------------------------------------------------------------------
  // Keyboard (guarded: never steals keys from text fields / selects)
  // ------------------------------------------------------------------------

  window.addEventListener("keydown", (e) => {
    if (window.Advanced && window.Advanced.active) return; // advanced.js owns the keyboard
    if (document.querySelector("dialog[open]")) return;
    if (isTyping()) {
      if (e.target === el.filename && (e.key === "Enter" || e.key === "Escape")) el.filename.blur();
      return;
    }
    const mod = e.metaKey || e.ctrlKey;
    const key = e.key;

    if (key === " " || e.code === "Space") {
      e.preventDefault();
      if (!e.repeat) togglePlay();
      return;
    }
    if (key === "Backspace" || key === "Delete") {
      e.preventDefault();
      cutSelection();
      return;
    }
    if (mod && key.toLowerCase() === "z") {
      e.preventDefault();
      e.shiftKey ? redo() : undo();
      return;
    }
    if (mod && key.toLowerCase() === "y") { e.preventDefault(); redo(); return; }
    if (mod && key.toLowerCase() === "o") { e.preventDefault(); window.Desktop.chooseFiles(); return; }
    if (mod && key.toLowerCase() === "e") { e.preventDefault(); e.shiftKey ? openSections() : exportAudio(); return; }
    if (mod && key.toLowerCase() === "a") { e.preventDefault(); selectAll(); return; }
    if (mod) return;

    switch (key) {
      case "Escape": clearSelection(); break;
      case "Enter": stopAndReturn(); break;
      case "l": case "L": if (state.buffer) setLoop(!state.loop); break;
      case "+": case "=": zoomButton(0.5); break;
      case "-": case "_": zoomButton(2); break;
      case "0": zoomToFit(); break;
      case "m": case "M": if (!e.repeat) toggleMarker(); break;
      case ",": jumpToMarker(-1); break;
      case ".": jumpToMarker(1); break;
      case "t": case "T": trim(); break;
      case "n": case "N": reduceNoise(); break;
      case "u": case "U": normalizeLoudness(); break;
      case "z": case "Z": zoomToSelection(); break;
      case "Home": seek(0); setViewStart(0); break;
      case "End": seek(len()); setViewStart(maxViewStart()); break;
      default: return;
    }
    e.preventDefault();
  });

  // A focused <button> would also "click" on Space keyup — swallow that so
  // Space only ever means play/pause.
  window.addEventListener("keyup", (e) => {
    if (document.querySelector("dialog[open]")) return; // dialogs keep normal button keys
    if ((e.key === " " || e.code === "Space") && !isTyping()) e.preventDefault();
  });

  // ------------------------------------------------------------------------
  // Toolbar wiring
  // ------------------------------------------------------------------------

  el.open.addEventListener("click", () => window.Desktop.chooseFiles());
  el.browse.addEventListener("click", () => window.Desktop.chooseFiles());
  el.play.addEventListener("click", togglePlay);
  el.stop.addEventListener("click", stopAndReturn);
  el.loop.addEventListener("click", () => setLoop(!state.loop));
  el.cut.addEventListener("click", cutSelection);
  el.trim.addEventListener("click", trim);
  el.undo.addEventListener("click", undo);
  el.redo.addEventListener("click", redo);
  el.marker.addEventListener("click", toggleMarker);
  el.sections.addEventListener("click", openSections);
  function toggleFxMenu(show) {
    if (el.fxMenu.hidden === !show) return;
    el.fxMenu.hidden = !show;
    el.fx.setAttribute("aria-expanded", String(show));
    if (show) $("fx-noise").focus();
  }
  el.fx.addEventListener("click", () => toggleFxMenu(el.fxMenu.hidden));
  for (const [id, run] of [["fx-noise", reduceNoise], ["fx-loudness", normalizeLoudness], ["fx-speech", speechToText], ["fx-separate", separateVoice]]) {
    $(id).addEventListener("click", () => {
      toggleFxMenu(false);
      run();
    });
  }
  el.fxMenu.addEventListener("keydown", (e) => {
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      const items = [...el.fxMenu.querySelectorAll(".menu-item")];
      const i = items.indexOf(document.activeElement) + (e.key === "ArrowDown" ? 1 : -1);
      items.at(i % items.length).focus();
    } else if (e.key === "Escape") {
      toggleFxMenu(false);
      el.fx.focus();
    } else if (e.key === "Enter" || e.key === " ") {
      document.activeElement.click();
    } else return;
    e.preventDefault();
    e.stopPropagation(); // not a shortcut while the menu has the focus
  });
  document.addEventListener("pointerdown", (e) => {
    if (!e.target.closest(".menu-wrap")) toggleFxMenu(false);
  });
  el.zoomIn.addEventListener("click", () => zoomButton(0.5));
  el.zoomOut.addEventListener("click", () => zoomButton(2));
  el.zoomFit.addEventListener("click", zoomToFit);
  el.zoomSel.addEventListener("click", zoomToSelection);
  el.exportBtn.addEventListener("click", exportAudio);
  el.tags.addEventListener("click", () => window.Formats.openTags(state.tags, setTags));
  el.exportFmt.addEventListener("change", () => {
    savePrefs({ export_format: el.exportFmt.value });
    el.exportFmt.blur(); // hand keyboard shortcuts back to the editor
  });

  // ------------------------------------------------------------------------
  // Drag & drop
  // ------------------------------------------------------------------------

  let dragDepth = 0;
  const hasFiles = (e) => e.dataTransfer && [...e.dataTransfer.types].includes("Files");

  window.addEventListener("dragenter", (e) => {
    if (!hasFiles(e)) return;
    e.preventDefault();
    if (dragDepth++ === 0) document.body.classList.add("dragging");
  });
  window.addEventListener("dragover", (e) => {
    if (!hasFiles(e)) return;
    e.preventDefault();
    e.dataTransfer.dropEffect = "copy";
  });
  window.addEventListener("dragleave", (e) => {
    if (!hasFiles(e)) return;
    if (--dragDepth <= 0) {
      dragDepth = 0;
      document.body.classList.remove("dragging");
    }
  });
  window.addEventListener("drop", (e) => {
    if (!hasFiles(e)) return;
    e.preventDefault();
    dragDepth = 0;
    document.body.classList.remove("dragging");
    if (window.Recorder.active) return; // it would replace what is about to be opened
    if (window.Advanced && window.Advanced.active) {
      window.Advanced.importFiles(e.dataTransfer.files);
      return;
    }
    const f = e.dataTransfer.files[0];
    if (f) window.Desktop.mayReplace().then((yes) => yes && loadFile(f));
  });

  // ------------------------------------------------------------------------
  // Tooltips
  // ------------------------------------------------------------------------

  let tipTimer = 0;
  document.addEventListener("pointerover", (e) => {
    const node = e.target.closest && e.target.closest("[data-tip]");
    clearTimeout(tipTimer);
    if (!node) {
      el.tooltip.hidden = true;
      return;
    }
    tipTimer = setTimeout(() => {
      el.tooltip.textContent = node.dataset.tip;
      el.tooltip.hidden = false;
      const r = node.getBoundingClientRect();
      const t = el.tooltip.getBoundingClientRect();
      const left = clamp(r.left + r.width / 2 - t.width / 2, 6, window.innerWidth - t.width - 6);
      el.tooltip.style.left = `${left}px`;
      const below = r.bottom + 8;
      el.tooltip.style.top = `${below + t.height > window.innerHeight ? r.top - t.height - 8 : below}px`;
    }, 300);
  });
  document.addEventListener("pointerdown", () => {
    clearTimeout(tipTimer);
    el.tooltip.hidden = true;
  });

  /** What was set by the program follows a change of the language. */
  let untitled = "untitled"; // as in the page
  function changeLanguage() {
    setTags(state.tags || {});
    if (el.filename.value === untitled) el.filename.value = L("untitled");
    untitled = L("untitled");
    updateInfo();
    updateTimes();
    drawAll();
  }
  document.addEventListener("language", changeLanguage);
  changeLanguage();

  // ------------------------------------------------------------------------
  // Boot
  // ------------------------------------------------------------------------

  loadPrefs();
  updateUI();

  // Exposed for debugging in the console.
  window.editor = { state, cutSelection, undo, redo, zoomToFit, loadFile, stopPlayback, setMarkers, exportSections, show, flash, fail };
})();
