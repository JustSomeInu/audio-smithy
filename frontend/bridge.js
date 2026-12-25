/*
 * bridge.js — the frontend's only link to the native Rust backend.
 *
 * Wraps `window.__TAURI__.core.invoke` (enabled by `withGlobalTauri`).
 * Audio travels as raw binary IPC bodies; text options ride in request
 * headers (URI-encoded). FFmpeg progress arrives as `ffmpeg-progress` events
 * and is appended to whichever busy overlay is showing.
 */
(function (global) {
  "use strict";

  const { L } = global.I18n;

  const T = global.__TAURI__;
  const available = !!(T && T.core && T.core.invoke);

  function invoke(cmd, args, options) {
    if (!available) {
      return Promise.reject(new Error("The native audio backend is unavailable. Run the desktop app (cargo tauri dev)."));
    }
    // Rust errors arrive as plain English strings: normalise to Error for the UI.
    return T.core.invoke(cmd, args, options).catch((e) => {
      throw global.I18n.error(typeof e === "string" ? e : (e && e.message) || String(e));
    });
  }

  const enc = (v) => encodeURIComponent(String(v));

  const tagHeaders = ({ title, artist } = {}) => ({ ...(title && { "x-title": enc(title) }), ...(artist && { "x-artist": enc(artist) }) });

  async function toBytes(data) {
    if (data instanceof Uint8Array) return data;
    if (data instanceof Blob) return new Uint8Array(await data.arrayBuffer());
    return new Uint8Array(data);
  }

  // ------------------------------------------------------------------ progress

  if (available && T.event) {
    T.event.listen("ffmpeg-progress", ({ payload }) => {
      if (AE.onProgress) AE.onProgress(payload);
      for (const id of ["busy-text", "adv-busy-text"]) {
        const el = document.getElementById(id);
        if (!el || el.offsetParent === null) continue; // overlay hidden
        const base = el.textContent.replace(/\s+\d{1,3}%$/, "");
        el.textContent = `${base} ${payload.percent}%`;
      }
    });
  }

  // ----------------------------------------------------------------------- API

  const AE = {
    available,

    health: () => invoke("health"),

    /** Decode any media file to float WAV. Resolves to { id, name, original_name, source }. */
    async importFile(file) {
      if (!(file instanceof Blob)) return invoke("import_opened", { id: file.id }); // from takeOpened
      const bytes = new Uint8Array(await file.arrayBuffer());
      return invoke("import_audio", bytes, { headers: { "x-file-name": enc(file.name || "audio") } });
    },

    /** Ask for files. True if some were chosen; they come with takeOpened. */
    chooseFiles: (multiple) => invoke("choose_files", { multiple, title: L("Open audio") }),

    /** Files the system handed over since the last call: [{ id, name }], for importFile. */
    takeOpened: () => invoke("take_opened"),

    /** The decoded WAV of an import (ArrayBuffer). */
    getAudio: (id) => invoke("get_audio", { id }),

    /**
     * Encode a rendered WAV and save it via the native save dialog.
     * Resolves to { path, file_name }; path is null if the user cancelled.
     */
    async exportAudio(wav, { format = "wav", filename = "edit", bitDepth, bitrate, sampleRate, savePath, tags } = {}) {
      const headers = { "x-format": format, "x-filename": enc(filename), ...tagHeaders(tags) };
      if (bitDepth) headers["x-bit-depth"] = String(bitDepth);
      if (bitrate) headers["x-bitrate"] = String(bitrate);
      if (sampleRate) headers["x-sample-rate"] = String(sampleRate);
      if (savePath) headers["x-save-path"] = enc(savePath); // honoured only in --ui-self-test
      return invoke("export_audio", await toBytes(wav), { headers });
    },

    /** Ask for the folder that exportSection writes to. Resolves to its path, or null if cancelled. */
    pickExportFolder: () => invoke("pick_export_folder", { title: L("Save to") }),

    /** Encode one section into the picked folder; an existing file is never replaced. */
    async exportSection(wav, { format = "wav", filename = "section", tags } = {}) {
      return invoke("export_section", await toBytes(wav), {
        headers: { "x-format": format, "x-filename": enc(filename), ...tagHeaders(tags) },
      });
    },

    /** Run an FFmpeg effect over a WAV; resolves to the processed WAV (ArrayBuffer). */
    async applyEffect(wav, effect, params) {
      return invoke("apply_effect", await toBytes(wav), {
        headers: { "x-effect": effect, "x-params": enc(JSON.stringify(params || {})) },
      });
    },

    /** Measure a WAV of pure noise for reduceNoise. Resolves to { level_db (null for silence), spread_db }. */
    learnNoise: async (wav) => invoke("learn_noise", await toBytes(wav)),

    /** Reduce the learned noise by `reduction` dB; returns `keep` frames after `lead`, the rest is context. */
    async reduceNoise(wav, { reduction, lead, keep }) {
      return invoke("reduce_noise", await toBytes(wav), {
        headers: { "x-reduction-db": String(reduction), "x-lead": String(lead), "x-keep": String(keep) },
      });
    },

    /** Store and measure a WAV. Resolves to { id, loudness: { integrated, true_peak, range } }. */
    measureLoudness: async (wav) => invoke("measure_loudness", await toBytes(wav)),

    /** Resolves to { id, before, after, gain_db, limited }; fetch the result with getAudio(id). */
    normalizeLoudness: (id, targetLufs, ceilingDb) => invoke("normalize_loudness", { id, targetLufs, ceilingDb }),
    discardAudio: (id) => invoke("discard_audio", { id }),

    // Used by speech.js only.
    speech: {
      /** Resolves to { problem, models: [{ id, name, size, installed }], default_model, languages: [[code, name]] }. */
      info: () => invoke("speech_info"),
      download: (model) => invoke("speech_download", { model }),
      /** Resolves to { language, cues: [{ start, end, text }] }, in seconds. */
      toText: async (wav, { model, language }) => invoke("speech_to_text", await toBytes(wav), { headers: { "x-model": model, "x-language": language } }),
    },
    // Used by separate.js only.
    separate: {
      /** Resolves to { installed, size }. */
      info: () => invoke("separate_info"),
      download: () => invoke("separate_download"),
      /** Resolves to { voice, music }, ids for getAudio and discardAudio. */
      run: async (wav) => invoke("separate_voice", await toBytes(wav)),
    },
    /** Stop the download or other long work of this kind that is running. */
    stopRunning: () => invoke("stop_running"),
    /** Ask where to save a text. Resolves to the file's name, or null if cancelled. */
    saveText: (name, extension, text) => invoke("save_text", { name, extension, text }),

    /** Silence as float WAV (ArrayBuffer). */
    generateSilence: (duration, sampleRate, channels) => invoke("generate_silence", { duration, sampleRate, channels }),

    // Crash recovery; used by recovery.js only.
    recovery: {
      /** Resolves to { folder, limit, bytes, sessions: [{ id, path, bytes, summary, missing, damaged }] }. */
      list: (starting = false) => invoke("recovery_list", { starting }),
      /** Take over a crashed session. Resolves to its project (JSON text). */
      open: (id) => invoke("recovery_open", { id }),
      readAudio: (id, block) => invoke("recovery_read_audio", { id, block }),
      writeAudio: (id, { channels, frames }, block, bytes) => invoke("recovery_write_audio", bytes, {
        headers: { "x-audio-id": id, "x-channels": String(channels), "x-frames": String(frames), "x-block": String(block) },
      }),
      save: (project) => invoke("recovery_save", { project }),
      /** Delete stored audio that neither `keep` nor the saved project needs. Resolves to the ids that are left. */
      prune: (keep) => invoke("recovery_prune", { keep }),
      discard: (id) => invoke("recovery_discard", { id }),
      clear: () => invoke("recovery_clear"),
      release: () => invoke("recovery_release"),
    },

    // Recording from a microphone; used by record.js and recovery.js only.
    recording: {
      /** The microphones that can be chosen: [{ id, name }]. Opens none of them. */
      microphones: () => invoke("list_microphones"),
      /** Resolves to { id, microphone, fallback }. Levels come as `record:level` events. */
      start: (microphone, gainDb) => invoke("record_start", { microphone, gainDb }),
      gain: (gainDb) => invoke("record_gain", { gainDb }),
      /** Whether it ended by itself, e.g. because the microphone was unplugged. */
      ended: () => invoke("record_ended"),
      /** Resolves to { id, rate, channels, frames, saved_at, silent, error }. */
      stop: () => invoke("record_stop"),
      /** Interleaved float samples (ArrayBuffer). */
      read: (id, from, frames) => invoke("recording_read", { id, from, frames }),
      /** Recordings a crash left behind; claim one before reading it. */
      left: () => invoke("recordings_left"),
      claim: (id) => invoke("recording_claim", { id }),
      discard: (id) => invoke("recording_discard", { id }),
    },

    /** Called with { stage, percent } while FFmpeg works; set by the batch dialog. */
    onProgress: null,
    /** Ask for the batch input or output folder. Resolves to the one now in effect, or null. */
    pickBatchFolder: (output) => invoke("pick_batch_folder", { output, title: output ? L("Save to") : L("Choose the folder to convert") }),
    /** Resolves to { files: [relative path], other, unreadable, truncated }. */
    scanBatch: (subfolders) => invoke("scan_batch", { subfolders }),
    /** Convert one scanned file. Resolves to { file_name, loudness, unmeasurable }. */
    convertBatchFile: (run, index, options) => invoke("convert_batch_file", { run, index, options }),
    cancelBatch: (run) => invoke("cancel_batch", { run }),

    /** A batch conversion or a mixdown ended: { done, failed, cancelled }. Resolves to { sound, … }. */
    workEnded: (batch, tally) => invoke("work_ended", { batch, tally }),
    cancelSleep: () => invoke("cancel_sleep"),
    /** Text of an error report without the names in `files`. */
    errorReport: (error, files, context) => invoke("error_report", { error, files, context }),

    getPreferences: () => invoke("get_preferences"),
    newerVersion: () => invoke("newer_version"),
    openDownloadPage: () => invoke("open_download_page"),
    setPreferences: (update) => invoke("set_preferences", { update }),
  };

  global.AE = AE;

  // ------------------------------------------------------------------ self-test
  // Run by the Rust side when launched with `--ui-self-test`. Drives the real
  // UI code paths (Simple + Advanced) through the native backend.

  global.__AE_SELFTEST__ = async function (opts = {}) {
    const AB = global.AudioBufferUtils;
    const checks = {};
    const check = (name, cond, detail) => {
      checks[name] = cond ? true : detail === undefined ? false : `FAIL: ${detail}`;
    };
    const peakDb = (buf) => {
      let m = 0;
      for (let c = 0; c < buf.numberOfChannels; c++) {
        const d = buf.getChannelData(c);
        for (let i = 0; i < d.length; i++) m = Math.max(m, Math.abs(d[i]));
      }
      return 20 * Math.log10(m);
    };
    let error = null;
    try {
      const health = await AE.health();
      check("health", health.ok, health.detail);

      const sr = 44100;
      const tone = new AudioBuffer({ numberOfChannels: 2, length: sr, sampleRate: sr });
      for (let c = 0; c < 2; c++) {
        const d = tone.getChannelData(c);
        for (let i = 0; i < sr; i++) d[i] = 0.5 * Math.sin((2 * Math.PI * 440 * i) / sr);
      }
      const wav = AB.encodeWavBlob(tone);
      const file = new File([wav], "self test tone.wav", { type: "audio/wav" });

      // Simple Mode import path (editor.js -> import_audio -> get_audio -> parseWav)
      await global.editor.loadFile(file);
      const st = global.editor.state;
      check("simple_import", st.buffer && st.buffer.length === sr && st.buffer.sampleRate === sr,
        st.buffer ? `${st.buffer.length} @ ${st.buffer.sampleRate}` : "no buffer");

      // Simple Mode cut (pure client side, must still work)
      st.selection = { start: 11025, end: 22050 };
      global.editor.cutSelection();
      check("simple_cut", st.buffer.length === sr - 11025, st.buffer.length);
      global.editor.undo();
      check("simple_undo", st.buffer.length === sr, st.buffer.length);

      // Markers follow the edit and split it into files (folder given, so no dialog)
      global.editor.setMarkers([{ pos: 22050, name: "Second" }]);
      const parts = await global.editor.exportSections(AB.sections(st.markers, st.buffer.length));
      check("export_sections", parts && parts.length === 2 && parts[1].file_name === "self test tone - 02 Second.wav",
        JSON.stringify(parts));

      // Effects
      const norm = AB.parseWav(await AE.applyEffect(wav, "normalize", { mode: "normalize", target_db: -1 }));
      check("effect_normalize", norm && Math.abs(peakDb(norm) + 1) < 0.02, norm && peakDb(norm).toFixed(3));
      const fast = AB.parseWav(await AE.applyEffect(wav, "speed", { mode: "speed", factor: 2 }));
      check("effect_speed", fast && Math.abs(fast.length - sr / 2) < sr * 0.01, fast && fast.length);
      let rejected = false;
      try { await AE.applyEffect(wav, "evil", {}); } catch (e) { rejected = /Effect must be one of/.test(e.english); }
      check("effect_rejects_unknown", rejected);

      // Noise reduction: hiss alone, then the same hiss under a tone
      const noisy = new AudioBuffer({ numberOfChannels: 1, length: sr * 2, sampleRate: sr });
      noisy.getChannelData(0).forEach((_, i, d) => {
        d[i] = (Math.random() - 0.5) * 0.02 + (i < sr ? 0 : 0.5 * Math.sin((2 * Math.PI * 440 * i) / sr));
      });
      await AE.learnNoise(AB.encodeWavBlob(AB.slice(noisy, 0, sr / 2)));
      const cleaned = await global.NoiseReduction.cleanAll(noisy, 20, () => true);
      const quiet = peakDb(AB.slice(noisy, 0, sr * 0.8)) - peakDb(AB.slice(cleaned, 0, sr * 0.8));
      const kept = peakDb(cleaned);
      check("noise_reduction", cleaned.length === noisy.length && quiet > 15 && Math.abs(kept + 6) < 0.3,
        `${cleaned.length} samples, noise -${quiet.toFixed(1)} dB, tone ${kept.toFixed(2)} dB`);

      // Loudness
      const loud = await global.Loudness.normalizeWav(wav, -16);
      check("loudness", Math.abs(loud.after.integrated + 16) < 0.2 && loud.after.true_peak <= -1, JSON.stringify(loud.after));

      // Silence generator
      const sil = AB.parseWav(await AE.generateSilence(0.5, 48000, 2));
      check("generate_silence", sil && sil.length === 24000 && sil.sampleRate === 48000, sil && sil.length);

      // Advanced Mode: import as a track and mix down offline
      await global.Advanced.importFiles([file]);
      const tracks = global.Advanced.state.tracks;
      check("advanced_import", tracks.length >= 1 && tracks[tracks.length - 1].clips.length === 1, tracks.length);
      // Spectrogram: the loudest row is the one of the tone
      const { Spectrogram } = global;
      const levels = [...Spectrogram.column(tone, sr / 2, 4096)];
      const loudest = levels.indexOf(Math.max(...levels));
      const expected = Math.floor((1 - Spectrogram.place(440, sr)) * Spectrogram.ROWS);
      check("spectrogram", Math.abs(loudest - expected) <= 3 && Math.abs(levels[loudest] + 6) < 1.5 &&
        levels[10] < -80, JSON.stringify([loudest, expected, levels[loudest], levels[10]]));

      const mix = await global.Advanced.renderMix(0, 1, 48000);
      check("advanced_mixdown", mix.length === 48000 && mix.sampleRate === 48000, mix.length);

      // Batch convert: the two sections exported above, into a new folder
      await AE.pickBatchFolder(false);
      await AE.pickBatchFolder(true);
      const found = await AE.scanBatch(true);
      const batch = await AE.convertBatchFile(1, 1, { format: "flac", bitDepth: 24 });
      check("batch_convert", found.files.length === 2 && batch.file_name === "self test tone - 02 Second.flac",
        JSON.stringify([found, batch]));

      // Crash recovery: store the work, then restore it as after a crash
      const same = (a, b) => a.length === b.length && a.getChannelData(1).every((v, i) => v === b.getChannelData(1)[i]);
      const [edited, clip] = [st.buffer, tracks[tracks.length - 1].clips[0].buffer];
      await global.Recovery.saveNow();
      const { sessions } = await AE.recovery.list(true);
      const lost = sessions.length === 1 && (await global.Recovery.restore(sessions[0].id));
      const back = global.Advanced.state.tracks;
      check("crash_recovery", lost === 0 && st.buffer !== edited && same(st.buffer, edited) &&
        st.markers.length === 1 && same(back[back.length - 1].clips[0].buffer, clip), JSON.stringify([sessions, lost]));

      // Export through the native encoder (path given, so no dialog)
      if (opts.exportPath) {
        const res = await AE.exportAudio(AB.encodeWavBlob(mix), {
          format: "mp3", filename: "selftest", bitrate: 192, sampleRate: 48000, savePath: opts.exportPath,
        });
        check("export_mp3", res && res.path === opts.exportPath, JSON.stringify(res));
      }

      // Preferences round trip (writes back the current values only)
      const prefs = await AE.getPreferences();
      const saved = await AE.setPreferences({ mode: prefs.mode });
      check("preferences", saved.mode === prefs.mode && "export_format" in saved, JSON.stringify(saved));
    } catch (e) {
      error = (e && e.message) || String(e);
    }
    const ok = !error && Object.values(checks).every((v) => v === true);
    await invoke("self_test_report", { report: { ok, checks, error } });
  };
})(window);
