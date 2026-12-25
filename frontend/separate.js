/*
 * separate.js — "Separate Voice and Music", both modes: load the model once if the user agrees,
 * then split the audio. Advanced gets both parts at once (`onDone`), Simple saves them from
 * here (`save`). The work is done by separate.rs.
 */
(function (global) {
  "use strict";

  const { L } = window.I18n;

  /**
   * opts: { target: text for the head, wav(): the audio to separate, and one of
   * onDone({ voice, music }), save(wav, name of the part): resolves to the file's name or null }
   * Both parts are WAVs (ArrayBuffer).
   */
  async function open(opts) {
    const dlg = document.getElementById("separate-dialog");
    if (dlg.open) return;
    dlg.innerHTML = `
      <form method="dialog">
        <div class="dlg-head">
          <h2 class="dlg-title">Separate Voice and Music</h2>
          <span class="dlg-target"></span>
        </div>
        <div class="dlg-body">
          <div class="nr-progress" hidden><div></div></div>
          <p class="dlg-note" role="status"></p>
        </div>
        <div class="dlg-foot">
          <button type="button" class="btn" data-act="close">Close</button>
          <span class="spacer"></span>
          <button type="button" class="btn primary" data-act="voice" hidden>Save voice…</button>
          <button type="button" class="btn primary" data-act="music" hidden>Save music…</button>
          <button type="submit" class="btn primary" data-act="start" disabled>Start|button</button>
        </div>
      </form>`;
    window.I18n.translate(dlg);
    const q = (s) => dlg.querySelector(s);
    const act = (name) => q(`[data-act="${name}"]`);
    const note = q(".dlg-note");
    const bar = q(".nr-progress");
    let info = null;
    let ids = null; // the stored parts
    let running = false;
    let cancelled = false;
    let unsaved = false;
    let closed = false;

    q(".dlg-target").textContent = opts.target;
    const say = (text, kind = "") => {
      note.textContent = text;
      note.className = `dlg-note ${kind}`;
    };
    const discard = (parts) => Object.values(parts || {}).forEach((id) => AE.discardAudio(id).catch(() => {}));

    function refresh() {
      act("start").disabled = !info || running;
      act("close").textContent = running ? L("Cancel") : L("Close");
      bar.hidden = !running;
      if (!info || running) return;
      act("start").textContent = info.installed ? L("Start|button") : L("Download & start");
      say(info.installed
        ? L("Everything happens on this computer, the audio is not sent anywhere. This is slow on older computers.")
        : L("This needs a model from github.com once ({size}). After that everything happens on this computer, the audio is not sent anywhere. This is slow on older computers.", { size: L("{n} MB", { n: Math.round(info.size / 1e6) }) }));
    }

    function step(text) {
      say(text);
      bar.firstChild.style.width = "0";
      AE.onProgress = ({ stage, percent }) => {
        if (cancelled || (stage !== "download" && stage !== "separate")) return;
        bar.firstChild.style.width = `${percent}%`;
        say(`${text} ${percent}%`);
      };
    }

    async function run() {
      running = true;
      cancelled = false;
      global.Desktop.reportIn(dlg, null);
      refresh();
      let result = null;
      let parts = null;
      let error = null;
      try {
        if (!info.installed) {
          step(L("Downloading the model…"));
          await AE.separate.download();
          info.installed = true;
        }
        if (!cancelled) {
          step(L("Separating voice and music…"));
          result = await AE.separate.run(await opts.wav());
        }
        if (result && !cancelled && opts.onDone) {
          parts = { voice: await AE.getAudio(result.voice), music: await AE.getAudio(result.music) };
        }
      } catch (err) {
        error = err;
      }
      AE.onProgress = null;
      running = false;
      if (cancelled || error || opts.onDone) discard(result);
      else ids = result;
      if (closed) return discard(ids);
      refresh();
      if (cancelled) return say(L("Cancelled"));
      if (error) {
        console.error(error);
        say(error.message, "error");
        return global.Desktop.reportIn(dlg, error.english || error.message, "separate voice and music");
      }
      if (parts) {
        dlg.close();
        return opts.onDone(parts);
      }
      unsaved = true;
      act("start").hidden = true;
      act("voice").hidden = act("music").hidden = false;
      say(L("Done. The voice and the music can now be saved separately."));
      act("voice").focus();
    }

    async function save(part, title) {
      const buttons = [act("voice"), act("music")];
      buttons.forEach((b) => (b.disabled = true));
      try {
        const name = await opts.save(await AE.getAudio(ids[part]), title);
        if (name) {
          unsaved = false;
          say(L("Saved {name}", { name }), "ok");
        }
      } catch (err) {
        console.error(err);
        say(err.message, "error");
        global.Desktop.reportIn(dlg, err.english || err.message, "save separated audio");
      }
      buttons.forEach((b) => (b.disabled = false));
    }

    async function close() {
      if (running) {
        cancelled = true;
        say(L("Cancelling…"));
        return AE.stopRunning().catch(() => {});
      }
      if (unsaved && !(await global.Desktop.ask(L("Discard voice and music?"), L("Neither of them was saved."), L("Discard")))) return;
      dlg.close();
    }

    act("close").addEventListener("click", close);
    act("voice").addEventListener("click", () => save("voice", L("Voice")));
    act("music").addEventListener("click", () => save("music", L("Music")));
    dlg.oncancel = (e) => {
      if (e.target !== dlg) return;
      e.preventDefault();
      close();
    };
    dlg.onclose = () => {
      closed = true;
      discard(ids);
      ids = null;
      dlg.innerHTML = "";
    };
    q("form").addEventListener("submit", (e) => {
      e.preventDefault();
      if (!act("start").disabled) run();
    });

    dlg.showModal();
    try {
      info = await AE.separate.info();
    } catch (err) {
      return say(err.message, "error");
    }
    refresh();
    act("start").focus();
  }

  global.Separate = { open };
})(window);
