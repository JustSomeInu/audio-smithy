/*
 * menu.js — the "⋯" menu in both status bars and the start screen's folder button.
 */
(function () {
  "use strict";

  const menu = document.getElementById("more-menu");
  const buttons = [...document.querySelectorAll(".more-btn")];
  const items = [...menu.querySelectorAll(".menu-item")];
  const open = { batch: () => window.Batch.open(), recovery: () => window.Recovery.openSettings(), settings: () => window.Desktop.openSettings() };

  function toggle(show) {
    if (menu.hidden === !show) return;
    menu.hidden = !show;
    for (const b of buttons) b.setAttribute("aria-expanded", String(show));
    if (show) items[0].focus();
  }

  for (const b of buttons) b.addEventListener("click", () => toggle(menu.hidden));
  for (const item of items) {
    item.addEventListener("click", () => {
      toggle(false);
      open[item.dataset.open]();
    });
  }
  document.getElementById("btn-batch").addEventListener("click", open.batch);
  document.addEventListener("pointerdown", (e) => {
    if (!e.target.closest(".more-menu, .more-btn")) toggle(false);
  });
  menu.addEventListener("keydown", (e) => {
    const shown = items.filter((item) => item.offsetParent);
    const i = shown.indexOf(document.activeElement);
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      shown[(i + (e.key === "ArrowDown" ? 1 : shown.length - 1)) % shown.length].focus();
    } else if (e.key === "Escape") {
      toggle(false);
      buttons.find((b) => b.offsetParent).focus();
    } else if (e.key === "Enter" || e.key === " ") {
      document.activeElement.click();
    } else return;
    e.preventDefault();
    e.stopPropagation(); // not a shortcut while the menu has the focus
  });
})();
