/*
 * formats.js — the formats audio can be saved in, for every dialog that asks for one, and the
 * dialog for title and artist.
 */
(function (global) {
  "use strict";

  const { L, N } = window.I18n;

  const rates = (...list) => list.map((k) => [k, `${k} kbps`]);
  // Per format: what can be chosen, and what is chosen at first.
  const FORMATS = {
    wav: { text: "WAV", setting: "bitDepth", first: 24, choices: [[16, "16-bit PCM"], [24, "24-bit PCM"], [32, N("32-bit float")]] },
    mp3: { text: "MP3", setting: "bitrate", first: 320, choices: rates(128, 192, 256, 320) },
    flac: { text: "FLAC", setting: "bitDepth", first: 24, choices: [[16, "16-bit"], [24, "24-bit"]] },
    m4a: { text: "M4A (AAC)", setting: "bitrate", first: 256, choices: rates(128, 192, 256, 320) },
    opus: { text: "Opus", setting: "bitrate", first: 160, choices: rates(96, 128, 160, 192, 256) },
  };
  const firstQuality = () => Object.fromEntries(Object.entries(FORMATS).map(([id, f]) => [id, f.first]));

  function fillFormats(select, value) {
    select.replaceChildren(...Object.entries(FORMATS).map(([id, f]) => new Option(f.text, id)));
    select.value = value;
  }

  /** Bit depths or bitrates of a format. */
  function fillQuality(select, format, value) {
    select.replaceChildren(...FORMATS[format].choices.map(([v, text]) => new Option(L(text), v)));
    select.value = String(value);
  }

  /** Ask for title and artist; `onSave` gets { title, artist }. */
  function openTags(tags, onSave) {
    const dlg = document.getElementById("tags-dialog");
    dlg.innerHTML = `
      <form method="dialog">
        <div class="dlg-head"><h2 class="dlg-title">Title &amp; Artist</h2></div>
        <div class="dlg-body">
          <div class="field wide"><label for="tg-title">Title</label><input id="tg-title" type="text" maxlength="300" spellcheck="false"></div>
          <div class="field wide"><label for="tg-artist">Artist</label><input id="tg-artist" type="text" maxlength="300" spellcheck="false"></div>
          <p class="dlg-note">Written into exported files. Empty fields are left out.</p>
        </div>
        <div class="dlg-foot">
          <button type="button" class="btn" data-act="cancel">Cancel</button>
          <button type="submit" class="btn primary">Apply</button>
        </div>
      </form>`;
    window.I18n.translate(dlg);
    const q = (s) => dlg.querySelector(s);
    q("#tg-title").value = tags.title || "";
    q("#tg-artist").value = tags.artist || "";
    q('[data-act="cancel"]').addEventListener("click", () => dlg.close());
    q("form").addEventListener("submit", () => onSave({ title: q("#tg-title").value.trim(), artist: q("#tg-artist").value.trim() }));
    dlg.showModal();
    q("#tg-title").focus();
  }

  global.Formats = { FORMATS, firstQuality, fillFormats, fillQuality, openTags };
})(window);
