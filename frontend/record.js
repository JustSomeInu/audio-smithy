/*
 * record.js — recording from a microphone, in both modes. The backend (record.rs) holds the
 * microphone and writes to disk; this shows the time and the level, and then opens the
 * recording: as the file in Simple Mode, as a clip in Advanced Mode.
 */
(function (global) {
  "use strict";

  const { L, message } = window.I18n;

  const AB = global.AudioBufferUtils;
  const { clamp } = AB;
  const R = AE.recording;

  const CHUNK = 1 << 18;        // samples per channel fetched at once
  const QUIET_SECS = 3;         // digital silence for this long gets a hint
  const FLOOR_DB = -60;

  const $ = (id) => document.getElementById(id);
  const dlg = $("record-dialog");
  const mode = () => (global.Advanced.active ? global.Advanced : global.editor);

  let onLevel = null;
  let idle = Promise.resolve();

  const clock = (seconds) => {
    const s = Math.floor(seconds);
    const two = (n) => String(n).padStart(2, "0");
    return `${s >= 3600 ? `${Math.floor(s / 3600)}:` : ""}${two(Math.floor(s / 60) % 60)}:${two(s % 60)}`;
  };
  const signed = (db) => `${db > 0 ? "+" : db < 0 ? "−" : ""}${Math.abs(db)} dB`;

  /** The audio of a recording as an AudioBuffer. */
  async function load({ id, channels, frames, rate }) {
    const buffer = AB.makeBuffer(channels, frames, rate);
    for (let from = 0; from < frames; from += CHUNK) {
      const data = new Float32Array(await R.read(id, from, CHUNK));
      for (let c = 0; c < channels; c++) {
        const out = buffer.getChannelData(c);
        for (let i = c, at = from; i < data.length; i += channels, at++) out[at] = data[i];
      }
    }
    return buffer;
  }

  /** Open a recording in the current mode. Its file goes once crash recovery has a copy. */
  async function open(recording) {
    const buffer = await load(recording);
    const d = new Date(recording.saved_at);
    const two = (n) => String(n).padStart(2, "0");
    const name = `${L("Recording")} ${d.getFullYear()}-${two(d.getMonth() + 1)}-${two(d.getDate())} ${two(d.getHours())}.${two(d.getMinutes())}`;
    if (global.Advanced.active) global.Advanced.addRecording(buffer, name);
    else {
      $("filename").value = name;
      global.editor.show(buffer);
      global.editor.state.unsaved = true;
    }
    // Without a copy the file stays until the app is quit.
    global.Recovery.saveNow().then((saved) => saved && R.discard(recording.id)).catch((e) => console.error(e));
  }

  async function start() {
    if (dlg.open || !$("busy").hidden || !$("adv-busy").hidden) return;
    global.editor.stopPlayback(true);
    global.Advanced.stopPlayback(true);
    if (!(await global.Desktop.mayReplace())) return;
    let release;
    idle = new Promise((resolve) => (release = resolve));
    try {
      await run(await AE.getPreferences());
    } catch (e) {
      mode().fail(e, "record");
    } finally {
      onLevel = null;
      if (dlg.open) dlg.close();
      release();
    }
  }

  /** Show the dialog. Resolves when it closes. */
  function run(prefs) {
    const advanced = global.Advanced.active;
    let microphone = prefs.microphone;
    let state = "ready"; // "starting", "running", "stopping"
    let timer = 0;

    dlg.innerHTML = `
      <form method="dialog">
        <div class="dlg-head">
          <h2 class="dlg-title">Record</h2>
          <span class="dlg-target"></span>
        </div>
        <div class="dlg-body">
          <div class="rec-time">00:00</div>
          <div class="rec-meter" role="img" aria-label="Level"><div></div><div></div></div>
          <div class="field wide advanced-only"><label for="rec-mic">Microphone</label>
            <select id="rec-mic"><option value="">System default</option></select></div>
          <div class="field advanced-only"><label for="rec-level">Input level</label>
            <input id="rec-level" type="range" min="-30" max="30" step="1">
            <span class="nr-value"></span></div>
          <p class="dlg-note" role="status"></p>
        </div>
        <div class="dlg-foot">
          <button type="button" class="btn" data-act="discard"></button>
          <button type="submit" class="btn primary" data-act="go"></button>
        </div>
      </form>`;
    window.I18n.translate(dlg);
    const q = (s) => dlg.querySelector(s);
    const [mic, level, note, go, discard] = ["#rec-mic", "#rec-level", ".dlg-note", '[data-act="go"]', '[data-act="discard"]'].map(q);
    const bars = [...dlg.querySelectorAll(".rec-meter > div")];
    const say = (text, kind = "") => {
      note.textContent = text;
      note.className = `dlg-note ${kind}`;
    };
    const gain = () => Number(level.value);
    const showGain = () => (q(".nr-value").textContent = signed(gain()));
    level.value = clamp(prefs.input_level_db, -30, 30);
    showGain();

    function show(next) {
      state = next;
      dlg.classList.toggle("running", state === "running");
      go.textContent = state === "running" ? L("Stop") : state === "stopping" ? L("Opening…") : L("Record");
      go.disabled = state === "starting" || state === "stopping";
      discard.textContent = state === "running" ? L("Discard") : L("Cancel");
      discard.disabled = go.disabled;
      mic.disabled = state !== "ready";
      level.disabled = go.disabled;
    }

    /** Asks twice before a running recording is thrown away. */
    function sure() {
      if (discard.dataset.sure) return true;
      discard.dataset.sure = "1";
      discard.textContent = L("Delete for good?");
      discard.addEventListener("blur", () => {
        delete discard.dataset.sure;
        if (state === "running") discard.textContent = L("Discard");
      }, { once: true });
      return false;
    }

    async function begin() {
      show("starting");
      global.Desktop.reportIn(dlg, null);
      say(L("Opening the microphone…"));
      onLevel = ({ seconds, peaks, silent }) => {
        q(".rec-time").textContent = clock(seconds);
        peaks.forEach((p, i) => {
          const db = p > 0 ? 20 * Math.log10(p) : -Infinity;
          bars[i].style.transform = `scaleX(${clamp(1 - db / FLOOR_DB, 0, 1)})`;
          bars[i].classList.toggle("over", p >= 1);
        });
        if (state !== "running" || seconds < QUIET_SECS || !silent === !note.dataset.silent) return;
        note.dataset.silent = silent ? "1" : "";
        say(silent ? L("Nothing is coming in. Check that the microphone is not muted and that the app may use it.") : "");
      };
      try {
        const started = await R.start(microphone || null, gain());
        q(".dlg-target").textContent = started.microphone;
        say(started.fallback ? L("The chosen microphone is not connected. Recording with the system's default one.") : "");
        show("running");
        go.focus();
        timer = setInterval(async () => {
          if (state === "running" && (await R.ended().catch(() => false))) finish();
        }, 1000);
      } catch (e) {
        console.error(e);
        show("ready");
        say(e.message, "error");
        // Everything else says what to do.
        if (/^(The microphone does not work|Could not write)/.test(e.english)) global.Desktop.reportIn(dlg, e.english, "record");
      }
    }

    async function finish(keep = true) {
      if (state !== "running") return;
      show("stopping");
      clearInterval(timer);
      try {
        const r = await R.stop();
        if (!keep || !r.frames) await R.discard(r.id);
        else await open(r);
        dlg.close();
        if (!keep) mode().flash(L("Recording discarded"));
        else if (!r.frames) mode().flash(r.error ? message(r.error) : L("Nothing was recorded"), "error");
        else if (r.error) mode().flash(L("{e}. Everything up to then is here.", { e: message(r.error) }), "error");
        else if (r.silent) mode().flash(L("Only silence was recorded. Check that the microphone is not muted and that the app may use it."), "error");
        else mode().flash(L("Recorded {time}", { time: AB.formatTime(r.frames / r.rate) }), "ok");
      } catch (e) {
        dlg.close();
        mode().fail(e, "record");
      }
    }

    mic.addEventListener("change", () => {
      microphone = mic.value;
      AE.setPreferences({ microphone }).catch(() => {});
    });
    level.addEventListener("input", () => {
      showGain();
      if (state === "running") R.gain(gain()).catch(() => {});
    });
    level.addEventListener("dblclick", () => {
      level.value = 0;
      level.dispatchEvent(new Event("input"));
      level.dispatchEvent(new Event("change"));
    });
    level.addEventListener("change", () => AE.setPreferences({ input_level_db: gain() }).catch(() => {}));
    q("form").addEventListener("submit", (e) => {
      e.preventDefault();
      if (state === "ready") begin();
      else finish();
    });
    discard.addEventListener("click", () => {
      if (state === "ready") dlg.close();
      else if (sure()) finish(false);
    });
    dlg.oncancel = (e) => state !== "ready" && e.preventDefault(); // Esc must not end a recording

    show("ready");
    dlg.showModal();
    go.focus();
    if (advanced) {
      // Only names are read; no microphone is opened before Record is pressed.
      say(L("Reading the list of microphones…"));
      R.microphones().then((list) => {
        for (const m of list) mic.add(new Option(m.name, m.id));
        if (microphone && !list.some((m) => m.id === microphone)) mic.add(new Option(L("Not connected"), microphone));
        mic.value = microphone;
      }).catch((e) => console.error(e)).finally(() => state === "ready" && say(""));
    } else begin();
    return new Promise((resolve) => dlg.addEventListener("close", () => {
      clearInterval(timer);
      resolve();
    }, { once: true }));
  }

  for (const id of ["btn-record", "adv-record", "btn-record-first"]) $(id).addEventListener("click", start);
  global.addEventListener("keydown", (e) => {
    if (e.key.toLowerCase() !== "r" || e.metaKey || e.ctrlKey || e.altKey || e.repeat) return;
    if (document.querySelector("dialog[open]") || /^(INPUT|TEXTAREA|SELECT)$/.test(document.activeElement?.tagName)) return;
    e.preventDefault();
    start();
  });
  if (AE.available) global.__TAURI__.event.listen("record:level", ({ payload }) => onLevel && onLevel(payload));

  global.Recorder = {
    open,
    get active() { return dlg.open; },
    /** Resolves when no recording is going on. */
    idle: () => idle,
  };
})(window);
