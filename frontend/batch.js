/*
 * batch.js — the "Batch Convert" dialog: convert every audio file of a folder. The files are
 * found, converted and written by batch.rs, one at a time; this only drives it and shows
 * the status of each file.
 */
(function (global) {
  "use strict";

  const { L, Ln } = window.I18n;

  const { FORMATS, firstQuality, fillFormats, fillQuality } = window.Formats;
  const STAGES = { decode: [0, 0.3], loudness: [0.3, 0.7], encode: [0.7, 1] };

  // For the session. The folders are the ones the backend has.
  const last = { input: null, output: null, subfolders: false, format: "mp3", quality: firstQuality(), rate: "", loudness: "", lufs: -16, artist: "" };
  let run = 0;

  function open() {
    global.editor.stopPlayback(true);
    global.Advanced.stopPlayback(true);
    const dlg = document.getElementById("batch-dialog");
    dlg.innerHTML = `
      <form method="dialog">
        <div class="dlg-head">
          <h2 class="dlg-title">Batch Convert</h2>
          <span class="dlg-target">Originals and existing files are never changed. Title and artist are kept, other tags and cover art are not.</span>
        </div>
        <div class="dlg-body">
          <fieldset>
            <div class="dlg-section">Folders</div>
            <div class="bt-folder"><span>Convert</span><button type="button" class="bt-path" data-pick="input" data-path="input"></button>
              <button type="button" class="btn small" data-pick="input" data-choose>Choose…</button></div>
            <div class="bt-folder"><span>Save to</span><button type="button" class="bt-path" data-pick="output" data-path="output"></button>
              <button type="button" class="btn small" data-pick="output" data-choose>Choose…</button></div>
            <label class="bt-check"><input type="checkbox" id="bt-sub"> Include subfolders</label>
            <div class="dlg-section">Output</div>
            <div class="bt-options">
              <label for="bt-format">Format</label>
              <select id="bt-format"></select>
              <label for="bt-quality">Quality</label>
              <select id="bt-quality"></select>
              <label for="bt-loudness">Loudness</label>
              <div class="bt-loudness">
                <select id="bt-loudness"><option value="">Unchanged</option></select>
                <input id="bt-lufs" class="num" type="number" min="-36" max="-6" step="0.5" title="LUFS" aria-label="Loudness target (LUFS)">
              </div>
              <label for="bt-rate">Sample rate</label>
              <select id="bt-rate"><option value="">As source</option><option value="44100">44100 Hz</option><option value="48000">48000 Hz</option></select>
              <label for="bt-artist">Artist</label>
              <input id="bt-artist" type="text" maxlength="300" placeholder="As in each file" spellcheck="false">
            </div>
          </fieldset>
          <div class="dlg-section" data-f="files">Files</div>
          <div class="bt-list" tabindex="-1"></div>
          <div class="nr-progress"><div></div></div>
          <p class="dlg-note" role="status"></p>
        </div>
        <div class="dlg-foot">
          <button type="button" class="btn" data-act="close">Close</button>
          <button type="submit" class="btn primary" data-act="start"></button>
        </div>
      </form>`;
    window.I18n.translate(dlg);
    const q = (s) => dlg.querySelector(s);
    const [sub, format, quality, loudness, lufs, rate, artist] =
      ["#bt-sub", "#bt-format", "#bt-quality", "#bt-loudness", "#bt-lufs", "#bt-rate", "#bt-artist"].map(q);
    const list = q(".bt-list");
    const bar = q(".nr-progress > div");
    const note = q(".dlg-note");
    const start = q('[data-act="start"]');
    const close = q('[data-act="close"]');
    let files = [];        // { name, row, status, state: "" | "ok" | "error" | "busy" }
    let scanning = false;
    let running = false;
    let cancelled = false;

    const say = (text, kind = "") => {
      note.textContent = note.title = text;
      note.className = `dlg-note ${kind}`;
    };

    for (const p of global.Loudness.PRESETS) loudness.add(new Option(global.Loudness.presetText(p), p[0]));
    loudness.add(new Option(L("Custom"), "custom"));
    sub.checked = last.subfolders;
    fillFormats(format, last.format);
    artist.value = last.artist;
    loudness.value = last.loudness;
    lufs.value = last.lufs;
    rate.value = last.rate;

    const left = () => files.filter((f) => f.state !== "ok");

    function refresh() {
      for (const which of ["input", "output"]) {
        const path = q(`[data-path="${which}"]`);
        path.textContent = path.title = last[which] || L("No folder chosen");
        path.classList.toggle("none", !last[which]);
      }
      fillQuality(quality, format.value, last.quality[format.value]);
      rate.disabled = format.value === "opus"; // always 48 kHz
      lufs.hidden = loudness.value !== "custom";
      const n = left().length;
      start.textContent = running ? L("Converting…")
        : n && n < files.length ? Ln(n, "Convert {n} remaining file", "Convert {n} remaining files")
        : Ln(n, "Convert {n} file", "Convert {n} files");
      start.disabled = running || scanning || !n || !last.output;
      close.textContent = running ? L("Cancel") : L("Close");
      q("fieldset").disabled = running || scanning;
    }

    function mark(file, state, status) {
      file.state = state;
      file.row.className = `bt-row ${state}`;
      const cell = file.row.lastChild;
      cell.textContent = cell.title = status;
    }

    function reset() {
      for (const f of files) mark(f, "", "");
      bar.style.width = "0";
    }

    async function scan() {
      if (!last.input) return refresh();
      scanning = true;
      files = [];
      list.innerHTML = "";
      say(L("Looking for audio files…"));
      refresh();
      try {
        const found = await AE.scanBatch(sub.checked);
        const rows = document.createDocumentFragment();
        files = found.files.map((name) => {
          const row = document.createElement("div");
          row.className = "bt-row";
          const cell = Object.assign(document.createElement("span"), { textContent: name, title: name });
          row.append(cell, document.createElement("span"));
          rows.appendChild(row);
          return { name, row, state: "" };
        });
        list.appendChild(rows);
        list.scrollTop = 0;
        bar.style.width = "0";
        q('[data-f="files"]').textContent = `${L("Files")} · ${files.length}`;
        const extra = [
          found.other && Ln(found.other, "{n} other file skipped", "{n} other files skipped"),
          found.unreadable && Ln(found.unreadable, "{n} broken link or unreadable folder skipped", "{n} broken links or unreadable folders skipped"),
          found.truncated && L("only the first {n} files are listed", { n: files.length }),
        ].filter(Boolean).join(" · ");
        say([files.length ? "" : L("No audio files in this folder"), extra, last.output ? "" : L("Choose where to save the results")].filter(Boolean).join(" · "));
      } catch (e) {
        say(e.message, "error");
      }
      scanning = false;
      refresh();
    }

    let picking = false;
    async function pick(which) {
      if (picking) return;
      picking = true;
      try {
        const before = last[which];
        last[which] = await AE.pickBatchFolder(which === "output");
        if (last[which] !== before || which === "input") await scan(); // the output folder is left out of the search
      } catch (e) {
        say(e.message, "error");
      }
      picking = false;
    }

    function options() {
      const preset = global.Loudness.PRESETS.find(([id]) => id === loudness.value);
      return {
        format: format.value,
        [FORMATS[format.value].setting]: Number(quality.value),
        sampleRate: Number(rate.value) || null,
        artist: artist.value.trim() || null,
        targetLufs: preset ? preset[2] : loudness.value ? last.lufs : null,
      };
    }

    async function convert() {
      const id = ++run;
      const chosen = options();
      const todo = left();
      const failed = [];
      let done = 0;
      let current = null;
      running = true;
      cancelled = false;
      global.Desktop.reportIn(dlg, null);
      for (const f of todo) mark(f, "", L("Waiting"));
      refresh();
      const progress = (part) => {
        bar.style.width = `${(((done + failed.length + part) / todo.length) * 100).toFixed(1)}%`;
      };
      AE.onProgress = ({ stage, percent }) => {
        if (!current || !STAGES[stage]) return;
        const [a, b] = STAGES[stage];
        const part = a + ((b - a) * percent) / 100;
        mark(current, "busy", L("Converting… {pct}%", { pct: Math.round(part * 100) }));
        progress(part);
      };
      for (const file of todo) {
        if (cancelled) break;
        current = file;
        mark(file, "busy", L("Converting…"));
        file.row.scrollIntoView({ block: "nearest" });
        say(L("Converting {n} of {total}", { n: done + failed.length + 1, total: todo.length }));
        try {
          const r = await AE.convertBatchFile(id, files.indexOf(file), chosen);
          const level = r.unmeasurable ? ` · ${L("too short or quiet for the loudness target")}` : r.loudness == null ? "" : ` · ${global.Loudness.LU(r.loudness)}`;
          mark(file, "ok", `${r.file_name}${level}`);
          done++;
        } catch (e) {
          if (cancelled) break;
          mark(file, "error", e.message);
          file.error = e.english || e.message;
          failed.push(file);
        }
        current = null;
        progress(0);
      }
      AE.onProgress = null;
      running = false;
      for (const f of todo) if (f.state === "" || f.state === "busy") mark(f, "", L("Not converted"));
      const parts = [L("{n} converted", { n: done })];
      if (failed.length) parts.push(L("{n} failed", { n: failed.length }));
      if (cancelled) parts.push(L("{n} not converted", { n: todo.length - done - failed.length }));
      say(`${cancelled ? L("Cancelled") : L("Finished")}: ${parts.join(", ")}`, failed.length ? "error" : cancelled ? "" : "ok");
      if (failed.length) {
        for (const f of failed) global.Desktop.names.add(f.name.split(/[\\/]/).pop());
        const errors = [...new Set(failed.map((f) => f.error))].slice(0, 5).join("; ");
        global.Desktop.reportIn(dlg, `${failed.length} of ${todo.length}: ${errors}`, `batch convert to ${chosen.format}`);
      }
      if (failed.length) failed[0].row.scrollIntoView({ block: "nearest" });
      refresh();
      close.focus();
      global.Desktop.ended(true, { done, failed: failed.length, cancelled });
    }

    function cancel() {
      cancelled = true;
      say(L("Cancelling…"));
      AE.cancelBatch(run).catch(() => {});
    }

    for (const b of dlg.querySelectorAll("[data-pick]")) b.addEventListener("click", () => pick(b.dataset.pick));
    sub.addEventListener("change", () => {
      last.subfolders = sub.checked;
      scan();
    });
    for (const field of [format, quality, loudness, lufs, rate, artist]) {
      field.addEventListener("change", () => {
        lufs.value = last.lufs = Math.min(-6, Math.max(-36, Number(lufs.value) || -16));
        if (field === quality) last.quality[format.value] = Number(quality.value);
        Object.assign(last, { format: format.value, loudness: loudness.value, rate: rate.value, artist: artist.value });
        reset(); // other settings, other files
        refresh();
      });
    }
    close.addEventListener("click", () => (running ? cancel() : dlg.close()));
    dlg.oncancel = (e) => {
      if (!running) return;
      e.preventDefault();
      cancel();
    };
    dlg.onclose = () => running && cancel();
    q("form").addEventListener("submit", (e) => {
      e.preventDefault();
      if (!start.disabled) convert();
    });

    refresh();
    dlg.showModal();
    q('[data-pick="input"][data-choose]').focus();
    if (last.input) scan();
    else say(L("Choose the folder to convert"));
  }

  global.Batch = { open };
})(window);
