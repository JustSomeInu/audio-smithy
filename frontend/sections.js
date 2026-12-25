/*
 * sections.js — Simple Mode's "Markers & split export" dialog: name, remove or
 * auto-place markers, and choose which of the sections between them to export.
 */
(function (global) {
  "use strict";

  const { L, Ln } = window.I18n;

  const AB = global.AudioBufferUtils;
  const { clamp, formatTime } = AB;

  const gap = { db: -50, seconds: 1 }; // last used silence search, for the session

  /**
   * api: { buffer, getMarkers(), setMarkers(list), goTo(pos), formats (the toolbar's
   * format <select>), onExport(sections) }
   */
  function open(api) {
    const { buffer } = api;
    const rate = buffer.sampleRate;
    const dlg = document.getElementById("sections-dialog");
    const skipped = new Set(); // start positions of unticked sections
    dlg.innerHTML = `
      <form method="dialog">
        <div class="dlg-head">
          <h2 class="dlg-title">Markers &amp; Split Export</h2>
          <span class="dlg-target"></span>
        </div>
        <div class="dlg-body">
          <div class="dlg-section">Find silent gaps</div>
          <div class="sec-find">
            <label for="sec-db">Quieter than</label>
            <input id="sec-db" class="num" type="number" min="-90" max="-10" step="1"> dB
            <label for="sec-min">for at least</label>
            <input id="sec-min" class="num" type="number" min="0.1" max="60" step="0.1"> s
            <span class="spacer"></span>
            <button type="button" class="btn small" data-act="find">Add markers</button>
          </div>
          <div class="dlg-section">Sections</div>
          <div class="sec-list"></div>
          <p class="dlg-note" role="status"></p>
        </div>
        <div class="dlg-foot">
          <button type="button" class="btn" data-act="clear">Clear markers</button>
          <span class="spacer"></span>
          <select id="sec-format" aria-label="Export format"></select>
          <button type="button" class="btn" data-act="close">Close</button>
          <button type="submit" class="btn primary" data-act="export"></button>
        </div>
      </form>`;
    window.I18n.translate(dlg);
    const q = (s) => dlg.querySelector(s);
    const list = q(".sec-list");
    const note = q(".dlg-note");
    const db = q("#sec-db");
    const min = q("#sec-min");
    const format = q("#sec-format");
    const submit = q('[data-act="export"]');
    db.value = gap.db;
    min.value = gap.seconds;
    for (const o of api.formats.options) format.add(new Option(o.textContent, o.value));
    format.value = api.formats.value;

    const all = () => AB.sections(api.getMarkers(), buffer.length);
    const chosen = () => all().filter((s) => !skipped.has(s.start));

    function rename(start, name) {
      const markers = api.getMarkers();
      const known = markers.some((m) => m.pos === start);
      // The first section has no marker of its own until it is given a name.
      api.setMarkers(known ? markers.map((m) => (m.pos === start ? { ...m, name } : m)) : [{ pos: start, name }, ...markers]);
    }

    function refresh() {
      const count = chosen().length;
      submit.textContent = Ln(count, "Export {n} file…", "Export {n} files…");
      submit.disabled = !count;
      q('[data-act="clear"]').disabled = !api.getMarkers().length;
      const n = all().length;
      q(".dlg-target").textContent = `${Ln(n, "{n} section", "{n} sections")} · ${formatTime(buffer.duration)}`;
    }

    function build() {
      list.innerHTML = "";
      all().forEach((s, i) => {
        const row = document.createElement("div");
        row.className = "sec-row";
        row.innerHTML = `
          <input type="checkbox">
          <span>${String(i + 1).padStart(2, "0")}</span>
          <button type="button" class="sec-start" title="Go to this position">${formatTime(s.start / rate)}</button>
          <span class="sec-len" title="Length">${formatTime((s.end - s.start) / rate)}</span>
          <input type="text" maxlength="80" placeholder="Name" spellcheck="false">
          <button type="button" class="track-del" title="Remove marker">×</button>`;
        window.I18n.translate(row);
        const [tick, name] = row.querySelectorAll("input");
        const del = row.querySelector(".track-del");
        tick.checked = !skipped.has(s.start);
        tick.setAttribute("aria-label", L("Export section {n}", { n: i + 1 }));
        tick.addEventListener("change", () => {
          tick.checked ? skipped.delete(s.start) : skipped.add(s.start);
          refresh();
        });
        name.value = s.name;
        name.setAttribute("aria-label", L("Name of section {n}", { n: i + 1 }));
        name.addEventListener("change", () => {
          rename(s.start, name.value.trim());
          refresh();
        });
        name.addEventListener("keydown", (e) => {
          if (e.key !== "Enter") return;
          e.preventDefault(); // finish the name instead of submitting the dialog
          name.blur();
        });
        row.querySelector(".sec-start").addEventListener("click", () => {
          dlg.close();
          api.goTo(s.start);
        });
        del.setAttribute("aria-label", L("Remove marker of section {n}", { n: i + 1 }));
        del.style.visibility = s.start === 0 ? "hidden" : "";
        del.addEventListener("click", () => {
          skipped.delete(s.start);
          api.setMarkers(api.getMarkers().filter((m) => m.pos !== s.start));
          build();
        });
        list.appendChild(row);
      });
      refresh();
    }

    function findGaps() {
      gap.db = clamp(Number(db.value) || -50, -90, -10);
      gap.seconds = clamp(Number(min.value) || 1, 0.1, 60);
      db.value = gap.db;
      min.value = gap.seconds;
      const markers = api.getMarkers();
      const gaps = AB.findGaps(buffer, gap.db, gap.seconds);
      // A gap that already holds a marker is left alone, so searching twice adds nothing.
      const added = gaps
        .filter((g) => !markers.some((m) => m.pos >= g.start && m.pos <= g.end))
        .map((g) => ({ pos: Math.round((g.start + g.end) / 2), name: "" }));
      if (added.length) api.setMarkers([...markers, ...added]);
      note.textContent = added.length
        ? Ln(added.length, "Added {n} marker", "Added {n} markers")
        : gaps.length ? L("Every gap already has a marker") : L("No gaps found. Try a higher level or a shorter time.");
      build();
    }

    q('[data-act="find"]').addEventListener("click", findGaps);
    for (const field of [db, min]) {
      field.addEventListener("keydown", (e) => {
        if (e.key !== "Enter") return;
        e.preventDefault();
        findGaps();
      });
    }
    q('[data-act="clear"]').addEventListener("click", () => {
      skipped.clear();
      api.setMarkers([]);
      note.textContent = L("Markers cleared. Undo brings them back.");
      build();
    });
    format.addEventListener("change", () => {
      api.formats.value = format.value;
      api.formats.dispatchEvent(new Event("change")); // the toolbar saves the preference
    });
    q('[data-act="close"]').addEventListener("click", () => dlg.close());
    let submitted = false;
    q("form").addEventListener("submit", () => (submitted = true));
    dlg.addEventListener("close", () => submitted && api.onExport(chosen()), { once: true });

    build();
    dlg.returnValue = "";
    dlg.showModal();
    submit.focus();
  }

  global.Sections = { open };
})(window);
