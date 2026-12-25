/*
 * effects.js — Advanced Mode effect catalog, parameter dialogs and the
 * client side of the native FFmpeg DSP commands (apply_effect, generate_silence via bridge.js).
 */
(function (global) {
  "use strict";

  const { L, N } = window.I18n;

  const AB = global.AudioBufferUtils;

  /*
   * Field types:
   *   range  { key, label, min, max, step, value, unit, showIf? }
   *   select { key, label, options: [[value, label]], value }
   *   check  { key, label, value }
   */
  const CATALOG = [
    {
      id: "normalize",
      name: N("Normalize / Amplify"),
      fields: [
        { key: "mode", type: "select", label: N("Mode"), value: "normalize",
          options: [["normalize", N("Peak normalize")], ["amplify", N("Amplify (gain)")]] },
        { key: "target_db", type: "range", label: N("Target peak"), min: -24, max: 0, step: 0.1, value: -1, unit: "dB",
          showIf: (p) => p.mode === "normalize" },
        { key: "gain_db", type: "range", label: N("Gain"), min: -24, max: 24, step: 0.1, value: 3, unit: "dB",
          showIf: (p) => p.mode === "amplify" },
      ],
    },
    {
      id: "compressor",
      name: N("Compressor"),
      fields: [
        { key: "threshold_db", type: "range", label: N("Threshold"), min: -60, max: 0, step: 0.5, value: -18, unit: "dB" },
        { key: "ratio", type: "range", label: N("Ratio"), min: 1, max: 20, step: 0.1, value: 4, unit: ":1" },
        { key: "attack_ms", type: "range", label: N("Attack"), min: 0.1, max: 200, step: 0.1, value: 20, unit: "ms" },
        { key: "release_ms", type: "range", label: N("Release"), min: 5, max: 2000, step: 1, value: 250, unit: "ms" },
        { key: "makeup_db", type: "range", label: N("Make-up gain"), min: 0, max: 24, step: 0.5, value: 0, unit: "dB" },
      ],
    },
    {
      id: "eq",
      name: N("Graphic / Parametric EQ"),
      fields: [
        { type: "section", label: N("Bands") },
        { key: "bass_db", type: "range", label: N("Bass"), min: -24, max: 24, step: 0.5, value: 0, unit: "dB" },
        { key: "bass_hz", type: "range", label: N("Bass freq"), min: 20, max: 500, step: 1, value: 100, unit: "Hz" },
        { key: "mid_db", type: "range", label: N("Mid"), min: -24, max: 24, step: 0.5, value: 0, unit: "dB" },
        { key: "mid_hz", type: "range", label: N("Mid freq"), min: 100, max: 12000, step: 10, value: 1000, unit: "Hz" },
        { key: "mid_q", type: "range", label: N("Mid Q"), min: 0.1, max: 10, step: 0.1, value: 1, unit: "Q" },
        { key: "treble_db", type: "range", label: N("Treble"), min: -24, max: 24, step: 0.5, value: 0, unit: "dB" },
        { key: "treble_hz", type: "range", label: N("Treble freq"), min: 1000, max: 20000, step: 50, value: 8000, unit: "Hz" },
        { type: "section", label: N("Filters") },
        { key: "highpass", type: "check", label: N("High-pass"), value: false },
        { key: "highpass_hz", type: "range", label: N("HP cutoff"), min: 10, max: 2000, step: 1, value: 80, unit: "Hz",
          showIf: (p) => p.highpass },
        { key: "lowpass", type: "check", label: N("Low-pass"), value: false },
        { key: "lowpass_hz", type: "range", label: N("LP cutoff"), min: 200, max: 22000, step: 50, value: 16000, unit: "Hz",
          showIf: (p) => p.lowpass },
      ],
    },
    {
      id: "noise_reduction",
      name: N("Noise Reduction"),
      fields: [
        { key: "strength_db", type: "range", label: N("Strength"), min: 1, max: 48, step: 0.5, value: 12, unit: "dB" },
        { key: "noise_floor_db", type: "range", label: N("Noise floor"), min: -80, max: -20, step: 1, value: -50, unit: "dB" },
      ],
      note: N("FFT denoiser (afftdn). Higher strength removes more noise but can sound watery."),
    },
    { id: "denoise", name: N("Remove Background Noise"), hint: N("whole track"), custom: true },
    {
      id: "speed",
      name: N("Change Speed / Pitch"),
      fields: [
        { key: "mode", type: "select", label: N("Mode"), value: "speed",
          options: [["speed", N("Speed (tempo + pitch)")], ["tempo", N("Tempo only (keep pitch)")], ["pitch", N("Pitch only (keep length)")]] },
        { key: "factor", type: "range", label: N("Factor"), min: 0.5, max: 2, step: 0.01, value: 1, unit: "×" },
      ],
      note: N("Speed and tempo changes alter clip length; later clips on the track ripple to follow."),
    },
    { id: "reverse", name: N("Reverse"), fields: [], instant: true },
    { separator: true },
    {
      id: "generate_silence",
      name: N("Generate Silence"),
      fields: [
        { key: "duration", type: "range", label: N("Duration"), min: 0.1, max: 60, step: 0.1, value: 1, unit: "s" },
      ],
      note: N("Inserted at the playhead on the active track; later audio moves right."),
      generator: true,
    },
    { id: "silence", name: N("Silence Selection"), fields: [], instant: true, needsSelection: true },
  ];

  const byId = Object.fromEntries(CATALOG.filter((e) => e.id).map((e) => [e.id, e]));

  // ------------------------------------------------------------------------
  // Backend calls
  // ------------------------------------------------------------------------

  /** Send an AudioBuffer through an FFmpeg effect; resolves to a new AudioBuffer. */
  async function process(buffer, effectId, params, audioContext) {
    const wav = await AE.applyEffect(AB.encodeWavBlob(buffer), effectId, params);
    return AB.decode(wav, audioContext);
  }

  async function generateSilence(seconds, sampleRate, channels, audioContext) {
    return AB.decode(await AE.generateSilence(seconds, sampleRate, channels), audioContext);
  }

  // ------------------------------------------------------------------------
  // Parameter dialog
  // ------------------------------------------------------------------------

  const lastParams = {}; // remember settings per effect for the session

  function defaults(effect) {
    const p = {};
    for (const f of effect.fields) if (f.key) p[f.key] = f.value;
    return { ...p, ...(lastParams[effect.id] || {}) };
  }

  function fmt(v, step) {
    const decimals = step >= 1 ? 0 : step >= 0.1 ? 1 : 2;
    return Number(v).toFixed(decimals);
  }

  /**
   * Show the dialog for an effect. Resolves to params, or null if cancelled.
   * `targetText` describes what the effect will be applied to.
   */
  function ask(effect, targetText) {
    const dlg = document.getElementById("fx-dialog");
    const params = defaults(effect);

    return new Promise((resolve) => {
      dlg.innerHTML = "";
      const form = document.createElement("form");
      form.method = "dialog";
      form.innerHTML = `
        <div class="dlg-head">
          <h2 class="dlg-title"></h2>
          <span class="dlg-target"></span>
        </div>
        <div class="dlg-body"></div>
        <div class="dlg-foot">
          <button type="button" class="btn" data-act="reset">Reset</button>
          <span class="spacer"></span>
          <button type="button" class="btn" data-act="cancel">Cancel</button>
          <button type="submit" class="btn primary" data-act="apply">Apply</button>
        </div>`;
      window.I18n.translate(form);
      form.querySelector(".dlg-title").textContent = L(effect.name);
      form.querySelector(".dlg-target").textContent = targetText;
      form.querySelector(".dlg-foot").style.alignItems = "center";
      const body = form.querySelector(".dlg-body");
      let rows = [];

      function buildBody() {
      body.innerHTML = "";
      rows = [];
      for (const f of effect.fields) {
        if (f.type === "section") {
          const s = document.createElement("div");
          s.className = "dlg-section";
          s.textContent = L(f.label);
          body.appendChild(s);
          continue;
        }
        const row = document.createElement("div");
        row.className = "field";
        const id = `fx-${effect.id}-${f.key}`;
        const label = document.createElement("label");
        label.htmlFor = id;
        label.textContent = L(f.label);
        row.appendChild(label);

        if (f.type === "range") {
          const range = document.createElement("input");
          Object.assign(range, { type: "range", id, min: f.min, max: f.max, step: f.step, value: params[f.key] });
          const num = document.createElement("input");
          Object.assign(num, { type: "number", className: "num", min: f.min, max: f.max, step: f.step, value: fmt(params[f.key], f.step) });
          num.setAttribute("aria-label", `${L(f.label)} (${f.unit})`);
          num.title = f.unit;
          range.addEventListener("input", () => {
            params[f.key] = Number(range.value);
            num.value = fmt(range.value, f.step);
          });
          num.addEventListener("change", () => {
            const v = Math.min(f.max, Math.max(f.min, Number(num.value) || 0));
            params[f.key] = v;
            range.value = v;
            num.value = fmt(v, f.step);
          });
          range.addEventListener("dblclick", () => {
            params[f.key] = f.value;
            range.value = f.value;
            num.value = fmt(f.value, f.step);
          });
          row.append(range, num);
        } else if (f.type === "select") {
          const sel = document.createElement("select");
          sel.id = id;
          for (const [v, text] of f.options) sel.add(new Option(L(text), v, false, v === params[f.key]));
          sel.addEventListener("change", () => {
            params[f.key] = sel.value;
            refresh();
          });
          row.appendChild(sel);
        } else if (f.type === "check") {
          const wrap = document.createElement("label");
          wrap.className = "check";
          const cb = document.createElement("input");
          Object.assign(cb, { type: "checkbox", id, checked: !!params[f.key] });
          cb.addEventListener("change", () => {
            params[f.key] = cb.checked;
            refresh();
          });
          wrap.append(cb, document.createTextNode(L("Enabled")));
          row.appendChild(wrap);
        }
        body.appendChild(row);
        rows.push([f, row]);
      }

      if (effect.note) {
        const n = document.createElement("p");
        n.className = "dlg-note";
        n.textContent = L(effect.note);
        body.appendChild(n);
      }
      refresh();
      }

      function refresh() {
        for (const [f, row] of rows) row.hidden = f.showIf ? !f.showIf(params) : false;
      }
      buildBody();

      let result = null;
      form.addEventListener("submit", () => {
        lastParams[effect.id] = { ...params };
        result = { ...params };
      });
      form.querySelector('[data-act="cancel"]').addEventListener("click", () => dlg.close());
      form.querySelector('[data-act="reset"]').addEventListener("click", () => {
        delete lastParams[effect.id];
        Object.assign(params, defaults(effect));
        buildBody();
      });
      dlg.addEventListener("close", function onClose() {
        dlg.removeEventListener("close", onClose);
        resolve(result);
      }, { once: true });

      dlg.appendChild(form);
      dlg.showModal();
      const first = form.querySelector("input, select");
      if (first) first.focus();
    });
  }

  global.Effects = { CATALOG, byId, process, generateSilence, ask };
})(window);
