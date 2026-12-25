/*
 * speech.js — "Speech to Text", both modes: choose the language, load the speech model once if
 * the user agrees, then show the text to correct, copy and save. The work is done by speech.rs.
 */
(function (global) {
  "use strict";

  const { L } = window.I18n;
  const { formatTime } = global.AudioBufferUtils;

  const last = { language: "", model: "" }; // for the session
  const PARAGRAPH = 1.5; // seconds of silence that begin a new one

  /** The parts as running text. */
  function plainText(cues) {
    let text = "";
    let end = null;
    for (const c of cues) {
      const line = c.text.trim().replace(/\s*\n\s*/g, " ");
      if (!line) continue;
      if (end !== null) text += c.start - end > PARAGRAPH ? "\n\n" : " ";
      text += line;
      end = c.end;
    }
    return text ? `${text}\n` : "";
  }

  const srtTime = (t) => {
    const ms = Math.max(0, Math.round(t * 1000));
    const two = (n) => String(n).padStart(2, "0");
    return `${two(Math.floor(ms / 3600000))}:${two(Math.floor(ms / 60000) % 60)}:${two(Math.floor(ms / 1000) % 60)},${String(ms % 1000).padStart(3, "0")}`;
  };

  /** Subtitles. An empty line would end one early. */
  function srt(cues) {
    return cues
      .map((c) => ({ ...c, text: c.text.split("\n").map((l) => l.trim()).filter(Boolean).join("\n") }))
      .filter((c) => c.text)
      .map((c, i) => `${i + 1}\n${srtTime(c.start)} --> ${srtTime(c.end)}\n${c.text}\n\n`)
      .join("");
  }

  function languageName([code, english]) {
    try {
      const name = new Intl.DisplayNames([window.I18n.language], { type: "language", fallback: "none" }).of(code);
      return name ? name[0].toUpperCase() + name.slice(1) : english;
    } catch {
      return english;
    }
  }

  /**
   * opts: { target: text for the head, name, offset: seconds before the audio in the file,
   * wav(): the audio to listen to }
   */
  async function open(opts) {
    const dlg = document.getElementById("speech-dialog");
    if (dlg.open) return;
    dlg.innerHTML = `
      <form method="dialog">
        <div class="dlg-head">
          <h2 class="dlg-title">Speech to Text</h2>
          <span class="dlg-target"></span>
        </div>
        <div class="dlg-body">
          <div class="field" data-f="language"><label for="sp-language">Language</label><select id="sp-language"></select></div>
          <div class="field" data-f="model" hidden><label for="sp-model">Accuracy</label><select id="sp-model"></select></div>
          <div class="sp-text" hidden></div>
          <div class="nr-progress" hidden><div></div></div>
          <p class="dlg-note" role="status"></p>
        </div>
        <div class="dlg-foot">
          <button type="button" class="btn" data-act="close">Close</button>
          <span class="spacer"></span>
          <button type="button" class="btn" data-act="copy" hidden>Copy</button>
          <button type="button" class="btn" data-act="srt" hidden>Save subtitles…</button>
          <button type="button" class="btn primary" data-act="txt" hidden>Save text…</button>
          <button type="submit" class="btn primary" data-act="start" disabled>Start|button</button>
        </div>
      </form>`;
    window.I18n.translate(dlg);
    const q = (s) => dlg.querySelector(s);
    const act = (name) => q(`[data-act="${name}"]`);
    const language = q("#sp-language");
    const model = q("#sp-model");
    const note = q(".dlg-note");
    const bar = q(".nr-progress");
    const list = q(".sp-text");
    const advanced = global.Advanced.active;
    let info = null;
    let cues = [];
    let running = false;
    let cancelled = false;
    let unsaved = false;
    let closed = false;

    q(".dlg-target").textContent = opts.target;
    const say = (text, kind = "") => {
      note.textContent = text;
      note.className = `dlg-note ${kind}`;
    };
    const size = (bytes) => L("{n} MB", { n: Math.round(bytes / 1e6) });
    const chosen = () => info.models.find((m) => m.id === model.value);

    function refresh() {
      const ready = info && !info.problem;
      act("start").disabled = !ready || running;
      act("close").textContent = running ? L("Cancel") : L("Close");
      language.disabled = model.disabled = running;
      bar.hidden = !running;
      if (!ready || running) return;
      const m = chosen();
      act("start").textContent = m.installed ? L("Start|button") : L("Download & start");
      say(m.installed
        ? L("Everything happens on this computer, the audio is not sent anywhere. Long recordings take a while.")
        : L("This needs a speech model from huggingface.co once ({size}). After that everything happens on this computer, the audio is not sent anywhere.", { size: size(m.size) }));
    }

    function showText(result) {
      cues = result.cues.map((c) => ({ ...c, start: c.start + opts.offset, end: c.end + opts.offset }));
      if (!cues.length) return say(L("No speech was found."));
      list.replaceChildren(...cues.map((c) => {
        const row = document.createElement("div");
        row.className = "sp-row";
        const time = Object.assign(document.createElement("span"), { textContent: formatTime(c.start).replace(/[.,]\d+$/, "") });
        const area = Object.assign(document.createElement("textarea"), { value: c.text, rows: c.text.split("\n").length, spellcheck: false });
        area.setAttribute("aria-label", L("Text at {time}", { time: time.textContent }));
        area.addEventListener("input", () => {
          c.text = area.value;
          area.rows = area.value.split("\n").length;
          unsaved = true;
        });
        row.append(time, area);
        return row;
      }));
      list.hidden = false;
      dlg.classList.add("wide");
      for (const name of ["language", "model"]) q(`[data-f="${name}"]`).hidden = true;
      act("start").hidden = true;
      for (const name of ["copy", "srt", "txt"]) act(name).hidden = false;
      unsaved = true;
      const spoken = info.languages.find(([code]) => code === result.language);
      say([spoken && L("Language: {name}", { name: languageName(spoken) }), L("The text can be corrected here.")].filter(Boolean).join(" · "));
      act("txt").focus();
    }

    async function run() {
      Object.assign(last, { language: language.value, model: model.value });
      running = true;
      cancelled = false;
      global.Desktop.reportIn(dlg, null);
      const m = chosen();
      const progress = (text) => (AE.onProgress = ({ stage, percent }) => {
        if (cancelled || (stage !== "download" && stage !== "speech")) return;
        bar.firstChild.style.width = `${percent}%`;
        say(`${text} ${percent}%`);
      });
      refresh();
      let result = null;
      let error = null;
      try {
        bar.firstChild.style.width = "0";
        if (!m.installed) {
          say(L("Downloading the speech model…"));
          progress(L("Downloading the speech model…"));
          await AE.speech.download(m.id);
          m.installed = true;
        }
        if (!cancelled) {
          say(L("Listening…"));
          progress(L("Listening…"));
          result = await AE.speech.toText(await opts.wav(), { model: m.id, language: language.value });
        }
      } catch (err) {
        error = err;
      }
      AE.onProgress = null;
      running = false;
      if (closed) return;
      refresh();
      if (cancelled) say(L("Cancelled"));
      else if (error) {
        console.error(error);
        say(error.message, "error");
        global.Desktop.reportIn(dlg, error.english || error.message, "speech to text");
      } else showText(result);
    }

    async function save(extension) {
      try {
        const name = await AE.saveText(opts.name, extension, extension === "srt" ? srt(cues) : plainText(cues));
        if (!name) return;
        unsaved = false;
        say(L("Saved {name}", { name }), "ok");
      } catch (err) {
        say(err.message, "error");
      }
    }

    async function close() {
      if (running) {
        cancelled = true;
        say(L("Cancelling…"));
        return AE.stopRunning().catch(() => {});
      }
      if (unsaved && !(await global.Desktop.ask(L("Discard the text?"), L("It was neither copied nor saved."), L("Discard")))) return;
      dlg.close();
    }

    act("close").addEventListener("click", close);
    act("copy").addEventListener("click", async () => {
      if (await global.Desktop.toClipboard(plainText(cues))) {
        unsaved = false;
        say(L("Copied"), "ok");
      } else say(L("Could not copy"), "error");
    });
    act("srt").addEventListener("click", () => save("srt"));
    act("txt").addEventListener("click", () => save("txt"));
    dlg.oncancel = (e) => {
      if (e.target !== dlg) return;
      e.preventDefault();
      close();
    };
    dlg.onclose = () => {
      closed = true;
      dlg.classList.remove("wide");
      dlg.innerHTML = "";
    };
    q("form").addEventListener("submit", (e) => {
      e.preventDefault();
      if (!act("start").disabled) run();
    });
    model.addEventListener("change", refresh);

    dlg.showModal();
    try {
      info = await AE.speech.info();
    } catch (err) {
      return say(err.message, "error");
    }
    const names = info.languages.map((l) => [l[0], languageName(l)]).sort((a, b) => a[1].localeCompare(b[1]));
    language.add(new Option(L("Automatic"), ""));
    for (const code of ["de", "en"]) language.add(new Option(names.find((n) => n[0] === code)[1], code));
    // Simple Mode keeps to the languages of the app.
    if (advanced) for (const [code, name] of names) if (code !== "de" && code !== "en") language.add(new Option(name, code));
    language.value = last.language;
    if (language.selectedIndex < 0) language.value = "";
    const accuracy = { small: L("Good, fastest"), medium: L("Better, slow"), large: L("Best, slow") };
    for (const m of info.models) model.add(new Option(`${accuracy[m.id] || m.name} · ${size(m.size)}`, m.id));
    model.value = last.model && (advanced || last.model === info.default_model) ? last.model : info.default_model;
    q('[data-f="model"]').hidden = !advanced;
    refresh();
    if (info.problem) say(global.I18n.error(info.problem).message, "error");
    else act("start").focus();
  }

  global.Speech = { open, plainText, srt };
})(window);
