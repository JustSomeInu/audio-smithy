/*
 * loudness.js — loudness targets, the "Normalize Loudness" dialog of Simple Mode and
 * the matching step of Advanced Mode's mixdown export. Measuring and limiting happen
 * in Rust/FFmpeg (loudness.rs).
 */
(function (global) {
  "use strict";

  const { L, N, decimal } = window.I18n;

  const AB = global.AudioBufferUtils;
  const { clamp } = AB;

  const PRESETS = [
    ["podcast", N("Podcast"), -16],
    ["streaming", N("Streaming"), -14],
    ["broadcast", N("Broadcast"), -23],
  ];
  const CEILING = -1;
  const last = { preset: "podcast", target: -16, ceiling: CEILING }; // for the session

  const fmt = (v, unit) => (v == null ? "—" : `${decimal(v.toFixed(1)).replace("-", "−")} ${unit}`);
  const LU = (v) => fmt(v, "LUFS");
  const presetText = ([, name, lufs]) => `${L(name)} · ${LU(lufs).replace(/[.,]0/, "")}`;

  /** Normalise a WAV. Resolves to { before, after, limited, data } where data is a WAV ArrayBuffer. */
  async function normalizeWav(wav, target, ceiling = CEILING) {
    const { id } = await AE.measureLoudness(wav);
    try {
      return await normalizeStored(id, target, ceiling);
    } finally {
      AE.discardAudio(id).catch(() => {});
    }
  }

  async function normalizeStored(id, target, ceiling) {
    const res = await AE.normalizeLoudness(id, target, ceiling);
    try {
      return { ...res, data: await AE.getAudio(res.id) };
    } finally {
      AE.discardAudio(res.id).catch(() => {});
    }
  }

  const missed = (res, target) => Math.abs(res.after.integrated - target) > 0.25;

  /** opts: { buffer, target: text, onApply(buffer, summary) } */
  function open(opts) {
    const { buffer } = opts;
    const dlg = document.getElementById("loudness-dialog");
    dlg.innerHTML = `
      <form method="dialog">
        <div class="dlg-head">
          <h2 class="dlg-title">Normalize Loudness</h2>
          <span class="dlg-target"></span>
        </div>
        <div class="dlg-body">
          <div class="field"><label for="ln-preset">Target</label>
            <select id="ln-preset"></select></div>
          <div class="field" id="ln-target-row"><label for="ln-target">Loudness</label>
            <span></span><input id="ln-target" class="num" type="number" min="-36" max="-6" step="0.5" title="LUFS" aria-label="Loudness target (LUFS)"></div>
          <div class="field"><label for="ln-ceiling">Peak ceiling</label>
            <input id="ln-ceiling-range" type="range" min="-9" max="0" step="0.1" aria-label="True-peak ceiling (dBTP)">
            <input id="ln-ceiling" class="num" type="number" min="-9" max="0" step="0.1" title="dBTP"></div>
          <table class="ln-table">
            <thead><tr><th></th><th>Before</th><th>After</th></tr></thead>
            <tbody>
              <tr><th>Loudness</th><td data-b="i">—</td><td data-a="i">—</td></tr>
              <tr><th>True peak</th><td data-b="p">—</td><td data-a="p">—</td></tr>
              <tr><th>Range|loudness</th><td data-b="r">—</td><td data-a="r">—</td></tr>
            </tbody>
          </table>
          <p class="dlg-note" role="status"></p>
        </div>
        <div class="dlg-foot">
          <button type="button" class="btn" data-act="cancel">Cancel</button>
          <button type="submit" class="btn primary" data-act="apply" disabled>Apply</button>
        </div>
      </form>`;
    window.I18n.translate(dlg);
    const q = (s) => dlg.querySelector(s);
    const preset = q("#ln-preset");
    const target = q("#ln-target");
    const ceiling = q("#ln-ceiling");
    const slider = q("#ln-ceiling-range");
    const apply = q('[data-act="apply"]');
    const note = q(".dlg-note");
    let stored = null;  // id of the uploaded audio
    let before = null;
    let done = false;
    let closed = false;

    q(".dlg-target").textContent = opts.target;
    for (const p of PRESETS) preset.add(new Option(presetText(p), p[0]));
    preset.add(new Option(L("Custom"), "custom"));
    preset.value = last.preset;
    target.value = last.target;
    ceiling.value = slider.value = last.ceiling;
    ceiling.value = last.ceiling.toFixed(1);

    const say = (text, kind = "") => {
      note.textContent = text;
      note.className = `dlg-note ${kind}`;
    };
    const fill = (col, m) => {
      q(`[data-${col}="i"]`).textContent = LU(m.integrated);
      q(`[data-${col}="p"]`).textContent = fmt(m.true_peak, "dBTP");
      q(`[data-${col}="r"]`).textContent = m.integrated == null ? "—" : fmt(m.range, "LU");
    };
    const settings = () => ({
      target: clamp(Number(target.value) || -16, -36, -6),
      ceiling: clamp(Number(ceiling.value) || 0, -9, 0),
    });

    function refresh() {
      const known = PRESETS.find(([id]) => id === preset.value);
      if (known) target.value = known[2];
      q("#ln-target-row").hidden = !!known;
      if (!before) return;
      if (before.integrated == null) return say(L("Too quiet or too short to measure. Loudness needs at least 0.4 s of sound."), "error");
      const s = settings();
      const gain = s.target - before.integrated;
      const change = `${gain < 0 ? "−" : "+"}${decimal(Math.abs(gain).toFixed(1))} dB`;
      const over = before.true_peak + gain - s.ceiling;
      say(over > 0 ? L("{change}. Peaks up to {over} dB over the ceiling will be limited.", { change, over: decimal(over.toFixed(1)) }) : L("{change}. No limiting needed.", { change }));
    }

    async function measure() {
      say(L("Measuring…"));
      try {
        await new Promise((r) => setTimeout(r, 30)); // let the dialog paint
        const res = await AE.measureLoudness(AB.encodeWavBlob(buffer));
        if (closed) return void AE.discardAudio(res.id).catch(() => {});
        stored = res.id;
        before = res.loudness;
        fill("b", before);
        apply.disabled = before.integrated == null;
        refresh();
      } catch (err) {
        console.error(err);
        say(err.message || String(err), "error");
        global.Desktop.reportIn(dlg, err.english || err.message, "measure loudness");
      }
    }

    async function run() {
      const s = settings();
      Object.assign(last, { preset: preset.value, ...s });
      const controls = [preset, target, ceiling, slider, apply];
      controls.forEach((c) => (c.disabled = true));
      say(L("Normalizing…"));
      try {
        const res = await normalizeStored(stored, s.target, s.ceiling);
        if (closed) return;
        fill("a", res.after);
        opts.onApply(AB.parseWav(res.data), L("Loudness {before} → {after}", { before: LU(res.before.integrated), after: LU(res.after.integrated) }));
        done = true;
        say(missed(res, s.target)
          ? L("This is as close as it gets under this ceiling. Undo and allow a higher ceiling or a lower target to change it.")
          : res.limited ? L("Applied. Peaks were limited to stay under the ceiling.") : L("Applied."), missed(res, s.target) ? "" : "ok");
        q('[data-act="cancel"]').hidden = true;
        apply.textContent = L("Done");
        apply.disabled = false;
        apply.focus();
      } catch (err) {
        console.error(err);
        if (closed) return;
        controls.forEach((c) => (c.disabled = false));
        say(err.message || String(err), "error");
        global.Desktop.reportIn(dlg, err.english || err.message, "normalize loudness");
      }
    }

    preset.addEventListener("change", refresh);
    target.addEventListener("change", () => {
      target.value = settings().target;
      refresh();
    });
    ceiling.addEventListener("change", () => {
      slider.value = settings().ceiling;
      ceiling.value = settings().ceiling.toFixed(1);
      refresh();
    });
    slider.addEventListener("input", () => {
      ceiling.value = Number(slider.value).toFixed(1);
      refresh();
    });
    q("form").addEventListener("submit", (e) => {
      if (done) return; // "Done" closes the dialog
      e.preventDefault();
      if (!apply.disabled) run();
    });
    q('[data-act="cancel"]').addEventListener("click", () => dlg.close());
    dlg.addEventListener("close", () => {
      closed = true;
      if (stored) AE.discardAudio(stored).catch(() => {});
    }, { once: true });

    refresh();
    dlg.showModal();
    preset.focus();
    measure();
  }

  global.Loudness = { PRESETS, CEILING, presetText, LU, normalizeWav, open };
})(window);
