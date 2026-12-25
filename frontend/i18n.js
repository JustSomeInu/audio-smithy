/*
 * i18n.js — texts in the user's language. The English text is the key, de.js has the German ones,
 * and what is missing there stays English. `cargo test` checks that every text used has an entry
 * (src-tauri/src/language_tests.rs), so keys must be written out: L("…"), Ln(n, "one …", "{n} …"),
 * N("…") for a text that is translated later, or plainly in index.html and in the templates given
 * to translate(). "Text|note" tells apart what is one word in English only.
 */
(function (global) {
  "use strict";

  const DICTIONARIES = { de: new Map(Object.entries(global.DE)) };
  const mac = /Mac|iPhone|iPad/.test(navigator.platform);
  let language = "en";
  let system = "en";

  /** Marks a text that is passed to L() elsewhere. */
  const N = (text) => text;

  /** The text in the user's language, with {name} filled in from `values`. */
  function L(key, values = {}) {
    const text = DICTIONARIES[language]?.get(key) ?? key.replace(/\|\w+$/, "");
    return text.replace(/\{(\w+)\}/g, (all, name) => values[name] ?? all);
  }

  /** One of two texts by number, which is {n} in both. */
  const Ln = (n, one, many, values) => L(n === 1 ? one : many, { n, ...values });

  // ------------------------------------------------------------------------
  // Numbers and dates
  // ------------------------------------------------------------------------

  /** A number or time as text, with the decimal sign of the language. */
  const decimal = (text) => (language === "de" ? String(text).replace(".", ",") : String(text));
  const locale = () => (language === "de" ? "de-DE" : system === "de" ? "en" : undefined);
  const dateTime = (ms) => new Date(ms).toLocaleString(locale());
  const clockTime = (ms) => new Date(ms).toLocaleTimeString(locale());

  // ------------------------------------------------------------------------
  // The page
  // ------------------------------------------------------------------------

  /** Key names as on the user's keyboard. */
  const keys = (text) => (mac ? text : text.replace("⌘⇧", `${L("Ctrl")}+${L("Shift")}+`).replace("⌘", `${L("Ctrl")}+`));

  function setAttribute(node, name, text) {
    if (name === "data-tip") {
      node.setAttribute(name, keys(text));
      node.setAttribute("aria-label", keys(text));
    } else node.setAttribute(name, text);
  }

  /** Every text and labelling attribute below `root`, as [set, English text]. */
  function textsOf(root) {
    const found = [];
    const add = (text, set) => {
      if (/\p{L}/u.test(text)) found.push([set, text.trim().replace(/\s+/g, " ")]);
    };
    const visit = (node) => {
      if (node.nodeType === Node.TEXT_NODE) {
        const [, before, after] = /^(\s*)[^]*?(\s*)$/.exec(node.data);
        return add(node.data, (text) => { node.data = before + text + after; });
      }
      if (node.nodeType !== Node.ELEMENT_NODE || node.tagName === "SCRIPT") return;
      for (const name of ["data-tip", "title", "placeholder", "aria-label"]) {
        if (node.hasAttribute(name)) add(node.getAttribute(name), (text) => setAttribute(node, name, text));
      }
      node.childNodes.forEach(visit);
    };
    visit(root);
    return found;
  }

  /** Translate what a template has just put into `root`, before anything of the user is in it. */
  function translate(root) {
    for (const [set, key] of textsOf(root)) set(L(key));
  }

  const page = textsOf(document.body);

  /** `wanted`: "auto" follows Smithy Hub, then the system, else "en" or "de". */
  function setLanguage(wanted) {
    system = /^de\b/i.test(global.SMITHY_LANGUAGE || navigator.languages?.[0] || navigator.language || "") ? "de" : "en";
    language = wanted === "de" || wanted === "en" ? wanted : system;
    document.documentElement.lang = language;
    for (const [set, key] of page) set(L(key));
    document.dispatchEvent(new Event("language"));
  }

  // ------------------------------------------------------------------------
  // Messages from the backend, which speaks English only
  // ------------------------------------------------------------------------

  let patterns = null;

  /** Every entry with {names} as an expression, those with the most text first. */
  function messagePatterns() {
    if (patterns) return patterns;
    const escaped = (s) => s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
    const fixed = (key) => key.replace(/\{\w+\}/g, "").length;
    patterns = [...DICTIONARIES.de.keys()]
      .filter((key) => /\{\w+\}/.test(key) && fixed(key) > 3)
      .sort((a, b) => fixed(b) - fixed(a))
      .map((key) => ({
        key,
        names: [...key.matchAll(/\{(\w+)\}/g)].map((m) => m[1]),
        expression: new RegExp(`^${key.split(/\{\w+\}/).map(escaped).join("([^]+?)")}$`),
      }));
    return patterns;
  }

  /** A message from the backend in the user's language. What is not known, as from FFmpeg, stays. */
  function message(text) {
    if (language === "en" || DICTIONARIES[language].has(text)) return L(text);
    for (const { key, names, expression } of messagePatterns()) {
      const m = expression.exec(text);
      if (m) return L(key, Object.fromEntries(names.map((name, i) => [name, name === "e" ? message(m[i + 1]) : m[i + 1]])));
    }
    return text;
  }

  /** An error to show; `english` is what goes into a report. */
  const error = (english) => Object.assign(new Error(message(english)), { english });

  global.I18n = {
    L, Ln, N, decimal, dateTime, clockTime, keys, translate, setLanguage, message, error,
    get language() { return language; },
  };
  setLanguage("auto"); // until the settings are read
})(window);
