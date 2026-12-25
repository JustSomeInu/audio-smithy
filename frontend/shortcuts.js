/*
 * shortcuts.js — the keyboard shortcut sheet ("?"), showing the current mode's keys.
 * The keys themselves are handled in editor.js and advanced.js.
 */
(function () {
  "use strict";

  const { L, N, keys } = window.I18n;

  const mac = /Mac|iPhone|iPad/.test(navigator.platform);
  const mod = (k) => `⌘${k}`; // shown as on the user's keyboard
  const modShift = (k) => `⌘⇧${k}`;

  const PLAYBACK = [N("Playback"), [
    [N("Play / pause"), N("Space")],
    [N("Stop and return"), N("Enter")],
    [N("Loop"), "L"],
    [N("Go to start / end"), N("Home / End")],
  ]];
  const VIEW = [N("View"), [
    [N("Zoom in / out"), "+ / −"],
    [N("Zoom at pointer"), mac ? N("⌘ + wheel") : N("Ctrl + wheel")],
    [N("Zoom to selection"), "Z"],
    [N("Zoom to fit"), "0"],
  ]];
  const HISTORY = [
    [N("Undo"), mod("Z")],
    [N("Redo"), modShift("Z")],
  ];
  const HELP = [N("Show this sheet"), "?"];

  const SHEETS = {
    simple: [
      PLAYBACK,
      [N("Edit"), [
        [N("Cut selection"), N("Backspace")],
        [N("Trim to selection or silent ends"), "T"],
        ...HISTORY,
        [N("Select all"), mod("A")],
        [N("Extend selection"), N("Shift + click")],
        [N("Clear selection"), N("Esc")],
      ]],
      [N("Whole file"), [
        [N("Reduce noise"), "N"],
        [N("Normalize loudness"), "U"],
      ]],
      [N("Markers"), [
        [N("Add / remove at playhead"), "M"],
        [N("Previous / next marker"), ", / ."],
        [N("Select section"), N("Double-click")],
        [N("Split export"), modShift("E")],
      ]],
      VIEW,
      [N("File"), [[N("Open"), mod("O")], [N("Record"), "R"], [N("Export"), mod("E")], HELP]],
    ],
    advanced: [
      PLAYBACK,
      [N("Edit"), [
        [N("Cut selection"), N("Backspace")],
        [N("Split clip at playhead"), mod("B")],
        ...HISTORY,
        [N("Select all"), mod("A")],
        [N("Clear selection"), N("Esc")],
      ]],
      [VIEW[0], [...VIEW[1], [N("Waveform / spectrogram"), "S"]]],
      [N("File"), [[N("Import"), mod("O")], [N("Record"), "R"], [N("Export mix"), mod("E")], HELP]],
    ],
  };

  const dlg = document.getElementById("keys-dialog");

  function open() {
    const advanced = window.Advanced.active;
    dlg.innerHTML = `
      <form method="dialog">
        <div class="dlg-head">
          <h2 class="dlg-title">Keyboard Shortcuts</h2>
          <span class="dlg-target">${advanced ? "Advanced Mode" : "Simple Mode"}</span>
        </div>
        <div class="keys-body"></div>
        <div class="dlg-foot"><button type="submit" class="btn primary">Close</button></div>
      </form>`;
    window.I18n.translate(dlg);
    const body = dlg.querySelector(".keys-body");
    for (const [title, rows] of SHEETS[advanced ? "advanced" : "simple"]) {
      const group = document.createElement("section");
      const head = document.createElement("div");
      head.className = "dlg-section";
      head.textContent = L(title);
      group.appendChild(head);
      for (const [action, key] of rows) {
        const row = document.createElement("div");
        row.className = "key-row";
        row.append(L(action), Object.assign(document.createElement("kbd"), { textContent: keys(L(key)) }));
        group.appendChild(row);
      }
      body.appendChild(group);
    }
    dlg.showModal();
  }

  for (const id of ["btn-keys", "adv-keys"]) document.getElementById(id).addEventListener("click", open);

  window.addEventListener("keydown", (e) => {
    if (e.key !== "?" || e.metaKey || e.ctrlKey) return;
    if (dlg.open) {
      e.preventDefault();
      dlg.close();
      return;
    }
    const a = document.activeElement;
    if (document.querySelector("dialog[open]") || (a && /^(INPUT|TEXTAREA|SELECT)$/.test(a.tagName))) return;
    e.preventDefault();
    open();
  });
})();
