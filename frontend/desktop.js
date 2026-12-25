/*
 * desktop.js — what connects the editors with the computer: files opened with the app, the
 * Settings dialog, what happens when long work is finished, and the error report to copy.
 */
(function (global) {
  "use strict";

  const { L, N, error, setLanguage } = window.I18n;

  const $ = (id) => document.getElementById(id);
  const mode = () => (global.Advanced.active ? global.Advanced : global.editor);

  // ------------------------------------------------------------------------
  // Questions
  // ------------------------------------------------------------------------

  /** Resolves to true if the user chose `yes`. "Cancel" is what Enter and Esc do. */
  function ask(title, text, yes) {
    const dlg = $("ask-dialog");
    if (dlg.open) return Promise.resolve(false);
    dlg.innerHTML = `
      <form method="dialog">
        <div class="dlg-head"><h2 class="dlg-title"></h2></div>
        <div class="dlg-body"><p class="rc-text-block"></p></div>
        <div class="dlg-foot">
          <button type="submit" class="btn" value="">Cancel</button>
          <button type="submit" class="btn primary" value="yes"></button>
        </div>
      </form>`;
    window.I18n.translate(dlg);
    dlg.querySelector(".dlg-title").textContent = title;
    dlg.querySelector(".rc-text-block").textContent = text;
    dlg.querySelector(".primary").textContent = yes;
    dlg.returnValue = "";
    return new Promise((resolve) => {
      dlg.addEventListener("close", () => resolve(dlg.returnValue === "yes"), { once: true });
      dlg.showModal();
    });
  }

  /** Ask before Simple Mode's edits are replaced. Resolves to true if that is fine. */
  async function mayReplace() {
    if (global.Advanced.active || !global.editor.state.unsaved) return true;
    return ask(L("Replace the Open Audio?"), L("It has changes that were not exported yet. They will be lost."), L("Replace"));
  }

  // ------------------------------------------------------------------------
  // Error report
  // ------------------------------------------------------------------------

  const names = new Set(); // of files used so far; they are left out of a report

  async function toClipboard(text) {
    try {
      await navigator.clipboard.writeText(text);
      return true;
    } catch {
      // The webview may refuse clipboard access: copy from a selection instead.
      const area = Object.assign(document.createElement("textarea"), { value: text, readOnly: true });
      area.style.cssText = "position:fixed;top:0;opacity:0";
      (document.querySelector("dialog[open]") || document.body).append(area);
      area.select();
      const copied = document.execCommand("copy");
      area.remove();
      return copied;
    }
  }

  async function copyReport(button, error, step) {
    const tracks = global.Advanced.state.tracks;
    const audio = global.editor.state.buffer;
    const used = [$("filename").value, ...names, ...tracks.flatMap((t) => [t.name, ...t.clips.map((c) => c.name)])];
    const context = {
      Mode: global.Advanced.active ? "advanced" : "simple",
      Doing: step || "",
      Audio: audio ? `${audio.sampleRate} Hz, ${audio.numberOfChannels} ch, ${audio.duration.toFixed(1)} s` : "none",
      Tracks: String(tracks.length),
    };
    let copied = false;
    try {
      copied = await toClipboard(await AE.errorReport(error, used, context));
    } catch (e) {
      console.error(e);
    }
    button.textContent = copied ? L("Copied") : L("Could not copy");
    setTimeout(() => (button.textContent = L("Copy error report")), 2000);
  }

  let failed = null; // { error, step } behind the buttons in the status bars
  const barButtons = [...document.querySelectorAll(".report-btn")];
  for (const b of barButtons) b.addEventListener("click", () => copyReport(b, failed.error, failed.step));

  /** Show the report button next to a message in the status bar, or hide it (no error, always English). */
  function report(error, step) {
    failed = error ? { error, step } : null;
    for (const b of barButtons) b.hidden = !failed;
    document.body.classList.toggle("reporting", !!failed);
  }

  /** The same in the footer of a dialog. */
  function reportIn(dlg, error, step) {
    let b = dlg.querySelector(".dlg-foot [data-act='report']");
    if (!error) return b && b.remove();
    if (!b) {
      b = Object.assign(document.createElement("button"), { type: "button", className: "btn report", textContent: L("Copy error report") });
      b.dataset.act = "report";
      dlg.querySelector(".dlg-foot").prepend(b);
    }
    b.onclick = () => copyReport(b, error, step);
  }

  // ------------------------------------------------------------------------
  // When finished
  // ------------------------------------------------------------------------

  /** Two short tones. */
  function chime() {
    const ctx = new (global.AudioContext || global.webkitAudioContext)();
    for (const [at, frequency] of [[0, 660], [0.16, 880]]) {
      const tone = ctx.createOscillator();
      const volume = ctx.createGain();
      const t = ctx.currentTime + 0.05 + at;
      tone.frequency.value = frequency;
      volume.gain.setValueAtTime(0, t);
      volume.gain.linearRampToValueAtTime(0.25, t + 0.02);
      volume.gain.exponentialRampToValueAtTime(0.001, t + 0.6);
      tone.connect(volume).connect(ctx.destination);
      tone.start(t);
      tone.stop(t + 0.65);
    }
    setTimeout(() => ctx.close(), 1500);
  }

  /** A batch conversion or a mixdown ended. What the user chose for that is a setting of Advanced Mode. */
  async function ended(batch, tally) {
    if (!global.Advanced.active) return;
    try {
      const plan = await AE.workEnded(batch, { done: 0, failed: 0, cancelled: false, ...tally });
      if (plan.sound) chime();
    } catch (e) {
      console.error(e);
    }
  }

  const sleep = $("sleep-dialog");
  sleep.addEventListener("close", () => {
    if (sleep.dataset.left) AE.cancelSleep().catch(() => {});
    delete sleep.dataset.left;
  });
  function showSleep(left) {
    if (left == null) {
      delete sleep.dataset.left;
      return sleep.close();
    }
    sleep.dataset.left = left;
    $("sleep-left").textContent = left;
    if (!sleep.open) sleep.showModal();
  }

  // ------------------------------------------------------------------------
  // Settings
  // ------------------------------------------------------------------------

  const FINISH = [
    ["finish_sound", N("Play a sound")],
    ["finish_open_folder", N("Open the folder")],
    ["finish_sleep", N("Put the computer to sleep")],
  ];

  let newest; // the answer of GitHub, asked for once

  /** Show a button when there is a newer version. */
  async function lookForUpdate() {
    if ((await AE.getPreferences()).update_notice) newest ??= AE.newerVersion();
    const found = await newest;
    const version = (await AE.getPreferences()).update_notice && found; // it may have been turned off meanwhile
    for (const b of document.querySelectorAll(".update-btn")) {
      b.textContent = version ? L("Version {version} is available", { version }) : "";
      b.hidden = !version;
      b.onclick = () => AE.openDownloadPage();
    }
  }

  async function openSettings() {
    const prefs = await AE.getPreferences();
    const dlg = $("settings-dialog");
    dlg.innerHTML = `
      <form method="dialog">
        <div class="dlg-head"><h2 class="dlg-title">Settings</h2></div>
        <div class="dlg-body">
          <div class="field"><label for="set-language">Language</label>
            <select id="set-language">
              <option value="auto">Automatic</option>
              <option value="en">English</option>
              <option value="de">Deutsch</option>
            </select></div>
          <label class="bt-check" title="Asks GitHub once at each start. Nothing is installed."><input type="checkbox" id="set-update"><span>Tell me about new versions</span></label>
          <div class="dlg-section advanced-only">When finished</div>
          <div class="set-checks advanced-only"></div>
          <p class="rc-text-block advanced-only">After a batch conversion or a mixdown in Advanced Mode. Sleep comes after 30 seconds in which
            you can cancel, and not if anything failed.</p>
        </div>
        <div class="dlg-foot"><button type="submit" class="btn primary">Close</button></div>
      </form>`;
    window.I18n.translate(dlg);
    const language = $("set-language");
    language.value = prefs.language;
    language.addEventListener("change", async () => {
      await AE.setPreferences({ language: language.value }).catch((e) => mode().fail(e));
      setLanguage(language.value);
      lookForUpdate().catch(() => {});
      dlg.close();
      openSettings(); // in the new language
    });
    const update = $("set-update");
    update.checked = prefs.update_notice;
    update.addEventListener("change", async () => {
      await AE.setPreferences({ update_notice: update.checked }).catch((e) => mode().fail(e));
      lookForUpdate().catch(() => {});
    });
    for (const [key, text] of FINISH) {
      const label = document.createElement("label");
      label.className = "bt-check";
      const box = Object.assign(document.createElement("input"), { type: "checkbox", checked: prefs[key] });
      box.addEventListener("change", () => AE.setPreferences({ [key]: box.checked }).catch((e) => mode().fail(e)));
      label.append(box, L(text));
      dlg.querySelector(".set-checks").append(label);
    }
    dlg.showModal();
  }

  // ------------------------------------------------------------------------
  // Files opened with the app
  // ------------------------------------------------------------------------

  let opening = null;

  /** Open what the system handed over in the same way as dropped files. */
  function takeOpened() {
    opening = (opening || Promise.resolve()).then(async () => {
      const files = await AE.takeOpened();
      if (!files.length) return;
      await global.Recorder.idle(); // they would replace what is about to be opened
      if (global.Advanced.active) return void (await global.Advanced.importFiles(files));
      if (!(await mayReplace())) return;
      await global.editor.loadFile(files[0]);
      if (files.length > 1) global.editor.flash(L("Opened the first of {n} files. Advanced Mode opens all, each on its own track.", { n: files.length }));
    }).catch((e) => mode().fail(e));
    return opening;
  }

  let choosing = false;

  /** The Open button: the system's file window, then the same way as above. */
  async function chooseFiles() {
    if (choosing) return;
    choosing = true;
    try {
      if (await AE.chooseFiles(global.Advanced.active)) await takeOpened();
    } catch (e) {
      mode().fail(e);
    } finally {
      choosing = false;
    }
  }

  async function start() {
    const { listen } = global.__TAURI__.event;
    await listen("sleep:countdown", ({ payload }) => showSleep(payload));
    await listen("sleep:failed", ({ payload }) => mode().fail(error(payload)));
    // The mode decides how files are opened, and unsaved work of a crash comes first.
    await global.Advanced.ready;
    await global.Recovery.ready;
    await listen("files:opened", takeOpened);
    await takeOpened();
  }

  global.Desktop = { ask, mayReplace, chooseFiles, report, reportIn, names, ended, openSettings };
  if (AE.available) addEventListener("load", () => {
    start().catch((e) => console.error("start:", e));
    lookForUpdate().catch(() => {}); // only a hint
  });
})(window);
