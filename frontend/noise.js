/*
 * noise.js — the "Reduce Noise" dialog of both modes: pick a noise sample, set the
 * strength, compare a short looped preview with the original, then clean everything.
 *
 * The gate itself runs in Rust (denoise.rs). Audio is sent in pieces with some
 * context around each, which gives the same result as one long pass and keeps the
 * window responsive, so progress and Cancel work for files of any length.
 */
(function (global) {
  "use strict";

  const { L, decimal } = window.I18n;

  const AB = global.AudioBufferUtils;
  const { clamp, formatTime } = AB;

  const GRID = 8192;           // pieces start on multiples of this (every hop size divides it)
  const PIECE = GRID * 128;    // samples cleaned per request
  const CONTEXT = GRID * 8;    // extra audio on both sides, longer than the gate's memory
  const PREVIEW_SECS = 8;
  const MIN_SAMPLE_SECS = 0.1;
  const MAX_SAMPLE_SECS = 30;  // more adds nothing to an average spectrum
  const UNSTEADY_DB = 12;      // a sample that varies more than this probably holds more than noise
  const FADE = 0.005;

  let lastReduction = 18; // for the session

  const rms = (buffer) => {
    let sum = 0;
    for (let c = 0; c < buffer.numberOfChannels; c++) for (const v of buffer.getChannelData(c)) sum += v * v;
    return 10 * Math.log10(sum / (buffer.length * buffer.numberOfChannels) || 1e-20);
  };
  const dB = (v) => `${decimal(v.toFixed(1)).replace("-", "−")} dB`;

  /** Samples [start, end) of `buffer` with the learned noise reduced. */
  async function cleanRange(buffer, start, end, reduction) {
    const from = Math.max(0, Math.floor((start - CONTEXT) / GRID) * GRID);
    const to = Math.min(buffer.length, end + CONTEXT);
    const wav = AB.encodeWavBlob(AB.slice(buffer, from, to));
    return AB.parseWav(await AE.reduceNoise(wav, { reduction, lead: start - from, keep: end - start }));
  }

  /** Clean a whole buffer; `onProgress(done)` gets sample counts and returns false to stop. */
  async function cleanAll(buffer, reduction, onProgress) {
    const out = AB.makeBuffer(buffer.numberOfChannels, buffer.length, buffer.sampleRate);
    for (let start = 0; start < buffer.length; start += PIECE) {
      const end = Math.min(start + PIECE, buffer.length);
      const part = await cleanRange(buffer, start, end, reduction);
      for (let c = 0; c < out.numberOfChannels; c++) out.getChannelData(c).set(part.getChannelData(c), start);
      if (onProgress(end) === false) return null;
    }
    return out;
  }

  /**
   * opts: { pieces: [{ buffer, at }] (at = seconds, for display), selection: { piece, start, end }
   * in samples or null, position: seconds into the pieces, target: text, ctx: AudioContext,
   * onApply(buffers, summary), onCancel() (only when a running clean-up was stopped) }
   */
  function open(opts) {
    const { pieces, ctx } = opts;
    const dlg = document.getElementById("noise-dialog");
    dlg.innerHTML = `
      <form method="dialog">
        <div class="dlg-head">
          <h2 class="dlg-title">Reduce Noise</h2>
          <span class="dlg-target"></span>
        </div>
        <div class="dlg-body">
          <div class="field"><label for="nr-sample">Noise sample</label>
            <select id="nr-sample"></select></div>
          <div class="field"><label for="nr-amount">Reduce by</label>
            <input id="nr-amount" type="range" min="3" max="40" step="1">
            <span class="nr-value" id="nr-amount-text"></span></div>
          <div class="dlg-section">Preview</div>
          <div class="field"><label for="nr-at">Listen at</label>
            <input id="nr-at" type="range" min="0" step="0.1">
            <span class="nr-value" id="nr-at-text"></span></div>
          <canvas class="nr-wave" id="nr-wave"></canvas>
          <div class="nr-bar">
            <button type="button" class="btn icon play" id="nr-play" title="Play / Pause [Space]" aria-label="Play / Pause [Space]">
              <svg class="ico-play"><use href="#i-play"/></svg>
              <svg class="ico-pause"><use href="#i-pause"/></svg>
            </button>
            <div class="mode-toggle" role="radiogroup" aria-label="Preview">
              <button type="button" class="mode-btn" role="radio" data-hear="original">Original</button>
              <button type="button" class="mode-btn" role="radio" data-hear="cleaned">Cleaned</button>
              <button type="button" class="mode-btn" role="radio" data-hear="removed" title="Only what is taken out. If you hear the voice here, reduce less or choose another sample.">Removed</button>
            </div>
            <span class="spacer"></span>
            <span class="nr-level" id="nr-level"></span>
          </div>
          <p class="dlg-note" role="status"></p>
          <div class="nr-progress" hidden><div></div></div>
        </div>
        <div class="dlg-foot">
          <button type="button" class="btn" data-act="cancel">Cancel</button>
          <button type="submit" class="btn primary" data-act="apply" disabled>Apply</button>
        </div>
      </form>`;
    window.I18n.translate(dlg);
    const q = (s) => dlg.querySelector(s);
    const sample = q("#nr-sample");
    const amount = q("#nr-amount");
    const at = q("#nr-at");
    const canvas = q("#nr-wave");
    const play = q("#nr-play");
    const note = q(".dlg-note");
    const apply = q('[data-act="apply"]');
    const bar = q(".nr-progress");
    const hearButtons = [...dlg.querySelectorAll("[data-hear]")];

    const total = pieces.reduce((s, p) => s + p.buffer.duration, 0);
    const span = Math.min(PREVIEW_SECS, Math.max(...pieces.map((p) => p.buffer.duration)));
    let auto;              // quietest part: undefined until searched, null if there is none
    let source = null;     // the noise sample in use: { piece, start, end }
    let learned = null;    // the source the backend has measured
    let info = null;       // its { level_db, spread_db }
    let region = null;     // previewed { piece, start, end }
    let audio = null;      // { original, cleaned, removed } of the region
    let hear = "cleaned";
    let playing = null;    // { sources, gains, started, length }
    let applying = false;
    let closed = false;

    q(".dlg-target").textContent = opts.target;
    amount.value = lastReduction;
    at.max = Math.max(0, total - span).toFixed(1);
    at.disabled = total <= span;

    const say = (text, kind = "") => {
      note.textContent = text;
      note.className = `dlg-note ${kind}`;
    };
    const timeOf = (s) => pieces[s.piece].at + s.start / pieces[s.piece].buffer.sampleRate;
    const rangeText = (s) =>
      `${formatTime(timeOf(s))}–${formatTime(timeOf(s) + (s.end - s.start) / pieces[s.piece].buffer.sampleRate)}`;

    // ---------------------------------------------------------------- sample

    let selection = opts.selection;
    if (selection) {
      const rate = pieces[selection.piece].buffer.sampleRate;
      const seconds = (selection.end - selection.start) / rate;
      if (seconds < MIN_SAMPLE_SECS) selection = null;
    }
    if (selection) sample.add(new Option(L("Selection {range}", { range: rangeText(selection) }), "selection"));
    sample.add(new Option(L("Quietest part"), "auto"));
    // Selecting most of the recording means "clean this", not "this is the noise".
    if (selection) {
      const b = pieces[selection.piece].buffer;
      sample.value = (selection.end - selection.start) / b.sampleRate > total / 2 ? "auto" : "selection";
    }

    /** An error that tells what to do; there is nothing to report. */
    const advice = (text) => Object.assign(new Error(text), { advice: true });

    async function findSource() {
      if (sample.value === "selection") return selection;
      if (auto === undefined) {
        say(L("Looking for the quietest part…"));
        let best = null;
        for (const [piece, p] of pieces.entries()) {
          const hit = await AB.quietest(p.buffer, () => closed);
          if (hit && (!best || hit.db < best.db)) best = { piece, ...hit };
        }
        auto = best;
        if (best) sample.options[sample.options.length - 1].textContent = L("Quietest part {range}", { range: rangeText(best) });
      }
      return auto;
    }

    /** Measure the chosen sample. Resolves to false if it can't be used. */
    async function learn() {
      source = await findSource();
      if (closed) return false;
      if (!source) throw advice(L("No quiet part found. Close this, select a stretch of pure noise and try again."));
      if (learned === source) return true;
      learned = null;
      const { buffer } = pieces[source.piece];
      const end = Math.min(source.end, source.start + Math.round(MAX_SAMPLE_SECS * buffer.sampleRate));
      info = await AE.learnNoise(AB.encodeWavBlob(AB.slice(buffer, source.start, end)));
      if (info.level_db == null) throw advice(L("The sample is digital silence, so there is no noise to learn from. Choose another part."));
      learned = source;
      return true;
    }

    // --------------------------------------------------------------- preview

    function locate(seconds) {
      let piece = 0;
      while (piece < pieces.length - 1 && seconds >= pieces[piece].buffer.duration) seconds -= pieces[piece++].buffer.duration;
      const { buffer } = pieces[piece];
      const length = Math.min(buffer.length, Math.round(span * buffer.sampleRate));
      const start = clamp(Math.round(seconds * buffer.sampleRate), 0, buffer.length - length);
      return { piece, start, end: start + length };
    }

    async function preview() {
      const next = locate(Number(at.value));
      const reduction = Number(amount.value);
      const { buffer } = pieces[next.piece];
      const cleaned = await cleanRange(buffer, next.start, next.end, reduction);
      const original = AB.slice(buffer, next.start, next.end);
      const removed = AB.makeBuffer(original.numberOfChannels, original.length, original.sampleRate);
      for (let c = 0; c < original.numberOfChannels; c++) {
        const [o, k, r] = [original, cleaned, removed].map((b) => b.getChannelData(c));
        for (let i = 0; i < r.length; i++) r[i] = o[i] - k[i];
      }
      const s = learned;
      const b = pieces[s.piece].buffer;
      const end = Math.min(s.end, s.start + Math.round(2 * b.sampleRate));
      const after = rms(await cleanRange(b, s.start, end, reduction));
      if (closed) return;
      const moved = !region || region.piece !== next.piece || region.start !== next.start;
      region = next;
      audio = { original, cleaned, removed };
      q("#nr-level").textContent = L("Noise {before} → {after}", { before: dB(info.level_db), after: dB(Math.max(-150, after)) });
      say(info.spread_db > UNSTEADY_DB
        ? L("The sample's level varies a lot. It may hold more than background noise: listen to Removed before applying.")
        : "");
      if (playing) startPlaying(moved ? 0 : offset());
      draw();
    }

    // One update at a time; changes made meanwhile start another when it ends.
    let running = false;
    let again = false;
    let timer = 0;
    async function update() {
      if (running) return void (again = true);
      running = true;
      do {
        again = false;
        try {
          apply.disabled = learned == null || sample.value !== (learned === selection ? "selection" : "auto");
          if (!(await learn())) break;
          if (!applying) await preview();
          apply.disabled = applying;
        } catch (err) {
          if (closed) break;
          apply.disabled = true;
          stopPlaying();
          audio = null;
          q("#nr-level").textContent = "";
          draw();
          say(err.message || String(err), "error");
          global.Desktop.reportIn(dlg, err.advice ? null : err.english || err.message, "noise preview");
        }
      } while (again && !closed);
      running = false;
    }
    const later = () => {
      clearTimeout(timer);
      timer = setTimeout(update, 120);
    };

    // -------------------------------------------------------------- playback

    const offset = () => Math.max(0, ctx.currentTime - playing.started) % playing.length;

    function stopPlaying() {
      if (!playing) return;
      for (const s of playing.sources) s.stop();
      for (const g of Object.values(playing.gains)) g.disconnect();
      playing = null;
      play.classList.remove("playing");
    }

    /** Loop all three versions in sync; switching only moves the gains, so it is instant. */
    function startPlaying(from = 0) {
      stopPlaying();
      if (!audio) return;
      const when = ctx.currentTime + 0.02;
      playing = { sources: [], gains: {}, started: when - from, length: audio.original.duration };
      for (const [name, buffer] of Object.entries(audio)) {
        const src = ctx.createBufferSource();
        src.buffer = AB.fadeEdges(buffer, FADE); // no click where the loop wraps
        src.loop = true;
        const gain = ctx.createGain();
        gain.gain.value = name === hear ? 1 : 0;
        src.connect(gain).connect(ctx.destination);
        src.start(when, from);
        playing.sources.push(src);
        playing.gains[name] = gain;
      }
      play.classList.add("playing");
      requestAnimationFrame(tick);
    }

    function tick() {
      if (!playing || closed) return;
      draw();
      requestAnimationFrame(tick);
    }

    function setHear(name) {
      hear = name;
      for (const b of hearButtons) b.setAttribute("aria-checked", String(b.dataset.hear === name));
      if (playing) {
        for (const [key, g] of Object.entries(playing.gains)) g.gain.setTargetAtTime(key === name ? 1 : 0, ctx.currentTime, FADE);
      }
      draw();
    }

    // --------------------------------------------------------------- drawing

    /** Original waveform dimmed, the version being heard on top. */
    function draw() {
      const dpr = global.devicePixelRatio || 1;
      const w = Math.round(canvas.clientWidth * dpr);
      const h = Math.round(canvas.clientHeight * dpr);
      if (!w) return;
      if (canvas.width !== w || canvas.height !== h) [canvas.width, canvas.height] = [w, h];
      const g = canvas.getContext("2d");
      g.fillStyle = "#0e0e0e";
      g.fillRect(0, 0, w, h);
      if (!audio) return;
      const layers = [["original", "#3a3a3a"], [hear, "#35dc93"]];
      for (const [name, color] of layers) {
        g.fillStyle = color;
        const peaks = peaksOf(audio[name], w);
        for (let x = 0; x < w; x++) {
          const y = Math.max(0.5, Math.min(1, peaks[x]) * (h / 2 - 2));
          g.fillRect(x, h / 2 - y, 1, y * 2);
        }
      }
      if (playing) {
        g.fillStyle = "#ffffff";
        g.fillRect(Math.round((offset() / playing.length) * w), 0, Math.max(1, Math.round(dpr)), h);
      }
    }

    const peakCache = new WeakMap();
    function peaksOf(buffer, w) {
      const known = peakCache.get(buffer);
      if (known && known.length === w) return known;
      const out = new Float32Array(w);
      for (let c = 0; c < buffer.numberOfChannels; c++) {
        const d = buffer.getChannelData(c);
        for (let i = 0; i < d.length; i++) {
          const x = Math.floor((i / d.length) * w);
          const v = Math.abs(d[i]);
          if (v > out[x]) out[x] = v;
        }
      }
      // Square root scale: noise far below the voice stays visible.
      for (let x = 0; x < w; x++) out[x] = Math.sqrt(out[x]);
      peakCache.set(buffer, out);
      return out;
    }

    // ----------------------------------------------------------------- apply

    async function run() {
      applying = true;
      stopPlaying();
      const reduction = Number(amount.value);
      lastReduction = reduction;
      const controls = [sample, amount, at, play, apply, ...hearButtons];
      controls.forEach((c) => (c.disabled = true));
      bar.hidden = false;
      const rates = pieces.reduce((s, p) => s + p.buffer.length, 0);
      const show = (done) => {
        const pct = Math.floor((done / rates) * 100);
        bar.firstElementChild.style.width = `${pct}%`;
        say(L("Reducing noise… {pct}%", { pct }));
      };
      try {
        const cleaned = [];
        let before = 0;
        show(0);
        for (const p of pieces) {
          const out = await cleanAll(p.buffer, reduction, (done) => {
            if (closed) return false;
            show(before + done);
          });
          if (!out || closed) return;
          before += p.buffer.length;
          cleaned.push(out);
        }
        applying = false;
        dlg.close();
        opts.onApply(cleaned, L("Noise reduced by {n} dB", { n: reduction }));
      } catch (err) {
        console.error(err);
        if (closed) return;
        applying = false;
        bar.hidden = true;
        controls.forEach((c) => (c.disabled = false));
        at.disabled = total <= span;
        say(err.message || String(err), "error");
        global.Desktop.reportIn(dlg, err.english || err.message, "reduce noise");
      }
    }

    // ---------------------------------------------------------------- wiring

    const showAt = () => {
      const r = locate(Number(at.value));
      q("#nr-at-text").textContent = formatTime(timeOf(r));
    };
    const showAmount = () => (q("#nr-amount-text").textContent = `${amount.value} dB`);
    sample.addEventListener("change", () => {
      apply.disabled = true;
      update();
    });
    amount.addEventListener("input", () => { showAmount(); later(); });
    at.addEventListener("input", () => { showAt(); later(); });
    play.addEventListener("click", () => {
      if (playing) {
        stopPlaying();
        draw();
      } else startPlaying();
    });
    hearButtons.forEach((b) => b.addEventListener("click", () => setHear(b.dataset.hear)));
    q("form").addEventListener("submit", (e) => {
      e.preventDefault(); // the dialog stays open and shows the progress
      if (!apply.disabled) run();
    });
    q('[data-act="cancel"]').addEventListener("click", () => dlg.close());
    dlg.onkeydown = (e) => {
      if (e.key !== " " || /^(BUTTON|SELECT)$/.test(e.target.tagName) || play.disabled) return;
      e.preventDefault();
      if (!e.repeat) play.click();
    };
    dlg.addEventListener("close", () => {
      closed = true;
      clearTimeout(timer);
      stopPlaying();
      if (applying && opts.onCancel) opts.onCancel();
    }, { once: true });

    at.value = clamp(opts.position - 1, 0, Math.max(0, total - span)); // a little run-up to the playhead
    showAt();
    showAmount();
    setHear(hear);
    dlg.showModal();
    amount.focus();
    update();
  }

  global.NoiseReduction = { open, cleanAll };
})(window);
