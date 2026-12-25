/*
 * audio_buffer.js — pure AudioBuffer utilities (no DOM, no editor state).
 *
 * Buffers are treated as immutable: every edit returns a NEW AudioBuffer, so
 * the undo/redo stacks can safely hold references to previous versions.
 */
(function (global) {
  "use strict";

  const PEAK_BLOCK = 256; // samples summarised per peak-cache entry

  const clamp = (v, lo, hi) => (v < lo ? lo : v > hi ? hi : v);

  function makeBuffer(channels, length, sampleRate) {
    return new AudioBuffer({
      numberOfChannels: Math.max(1, channels),
      length: Math.max(1, Math.floor(length)),
      sampleRate,
    });
  }

  // ------------------------------------------------------------------------
  // WAV decoding
  // ------------------------------------------------------------------------

  /**
   * Parse a RIFF/WAVE file into an AudioBuffer at the file's own sample rate.
   * Supports PCM 8/16/24/32-bit, IEEE float 32/64 and WAVE_FORMAT_EXTENSIBLE.
   * Returns null if the data isn't a WAV this parser understands.
   */
  function parseWav(arrayBuffer) {
    const view = new DataView(arrayBuffer);
    if (view.byteLength < 12) return null;
    const tag = (o) => String.fromCharCode(view.getUint8(o), view.getUint8(o + 1), view.getUint8(o + 2), view.getUint8(o + 3));
    if (tag(0) !== "RIFF" || tag(8) !== "WAVE") return null;

    let offset = 12;
    let fmt = null;
    let dataOffset = -1;
    let dataSize = 0;

    while (offset + 8 <= view.byteLength) {
      const id = tag(offset);
      let size = view.getUint32(offset + 4, true);
      const body = offset + 8;
      if (id === "fmt ") {
        let format = view.getUint16(body, true);
        const channels = view.getUint16(body + 2, true);
        const sampleRate = view.getUint32(body + 4, true);
        const bits = view.getUint16(body + 14, true);
        if (format === 0xfffe && size >= 40) format = view.getUint16(body + 24, true); // sub-format GUID
        fmt = { format, channels, sampleRate, bits };
      } else if (id === "data") {
        dataOffset = body;
        // Streams sometimes write 0 / 0xFFFFFFFF as a placeholder size.
        const remaining = view.byteLength - body;
        dataSize = size === 0 || size > remaining ? remaining : size;
        break;
      }
      offset = body + size + (size & 1);
    }

    if (!fmt || dataOffset < 0 || !fmt.channels || !fmt.sampleRate) return null;
    const { format, channels, sampleRate, bits } = fmt;
    const bytes = bits >> 3;
    const frameBytes = bytes * channels;
    if (!frameBytes) return null;
    const frames = Math.floor(dataSize / frameBytes);

    let read;
    if (format === 3 && bits === 32) read = (o) => view.getFloat32(o, true);
    else if (format === 3 && bits === 64) read = (o) => view.getFloat64(o, true);
    else if (format === 1 && bits === 16) read = (o) => view.getInt16(o, true) / 32768;
    else if (format === 1 && bits === 24) read = (o) => {
      const v = view.getUint8(o) | (view.getUint8(o + 1) << 8) | (view.getInt8(o + 2) << 16);
      return v / 8388608;
    };
    else if (format === 1 && bits === 32) read = (o) => view.getInt32(o, true) / 2147483648;
    else if (format === 1 && bits === 8) read = (o) => (view.getUint8(o) - 128) / 128;
    else return null;

    const out = makeBuffer(channels, frames, sampleRate);
    const data = [];
    for (let c = 0; c < channels; c++) data.push(out.getChannelData(c));

    // Fast path for little-endian float32 at an aligned offset (what the backend sends).
    if (format === 3 && bits === 32 && dataOffset % 4 === 0) {
      const interleaved = new Float32Array(arrayBuffer, dataOffset, frames * channels);
      if (channels === 1) {
        data[0].set(interleaved);
      } else {
        for (let i = 0, j = 0; i < frames; i++) {
          for (let c = 0; c < channels; c++) data[c][i] = interleaved[j++];
        }
      }
      return out;
    }

    let o = dataOffset;
    for (let i = 0; i < frames; i++) {
      for (let c = 0; c < channels; c++, o += bytes) data[c][i] = read(o);
    }
    return out;
  }

  /** WAV via our own parser (keeps native sample rate); anything else via Web Audio. */
  async function decode(arrayBuffer, audioContext) {
    const parsed = parseWav(arrayBuffer);
    if (parsed) return parsed;
    return audioContext.decodeAudioData(arrayBuffer.slice(0));
  }

  // ------------------------------------------------------------------------
  // Editing
  // ------------------------------------------------------------------------

  /**
   * Tell crash recovery which audio of an edit's result already existed, so that it need
   * not be stored again. `parts` covers `out` in order: [source, from, to] for samples
   * copied unchanged, [null, from, to] for new ones (only their number counts).
   */
  function derived(out, parts) {
    if (api.onDerived) api.onDerived(out, parts);
  }

  /**
   * Ripple-delete samples [start, end) and return a new buffer.
   *
   * The splice is smoothed with a linear crossfade of `fadeMs`: the audio that
   * would have continued after `start` fades out while the audio from `end`
   * fades in, so the output keeps the exact length (len - (end - start)) and
   * there is no discontinuity. Cuts at the very start/end of the file get a
   * short fade-in/out instead, since there's nothing to crossfade with.
   */
  function rippleDelete(buffer, start, end, fadeMs = 5) {
    const len = buffer.length;
    const channels = buffer.numberOfChannels;
    const sr = buffer.sampleRate;
    start = clamp(Math.round(start), 0, len);
    end = clamp(Math.round(end), start, len);
    const cut = end - start;
    if (cut <= 0) return buffer;

    const outLen = len - cut;
    const out = makeBuffer(channels, outLen, sr);
    if (outLen <= 0) return out; // everything removed: one silent sample

    const fadeN = Math.max(1, Math.round((sr * fadeMs) / 1000));

    for (let c = 0; c < channels; c++) {
      const src = buffer.getChannelData(c);
      const dst = out.getChannelData(c);
      dst.set(src.subarray(0, start), 0);
      dst.set(src.subarray(end), start);

      if (start > 0 && end < len) {
        // Interior splice: crossfade pre-cut continuation -> post-cut audio.
        const n = Math.min(fadeN, len - end);
        for (let i = 0; i < n; i++) {
          const t = (i + 1) / (n + 1);
          dst[start + i] = src[start + i] * (1 - t) + src[end + i] * t;
        }
      } else if (start === 0) {
        const n = Math.min(fadeN, outLen);
        for (let i = 0; i < n; i++) dst[i] *= (i + 1) / (n + 1);
      } else {
        const n = Math.min(fadeN, outLen);
        for (let i = 0; i < n; i++) dst[outLen - 1 - i] *= (i + 1) / (n + 1);
      }
    }
    const n = Math.min(fadeN, end < len ? len - end : outLen);
    derived(out, end < len
      ? [[buffer, 0, start], [null, 0, n], [buffer, end + n, len]]
      : [[buffer, 0, outLen - n], [null, 0, n]]);
    return out;
  }

  /** Copy samples [start, end) into a new buffer. */
  function slice(buffer, start, end) {
    start = clamp(Math.round(start), 0, buffer.length);
    end = clamp(Math.round(end), start, buffer.length);
    const out = makeBuffer(buffer.numberOfChannels, end - start, buffer.sampleRate);
    for (let c = 0; c < buffer.numberOfChannels; c++) {
      out.getChannelData(c).set(buffer.getChannelData(c).subarray(start, end));
    }
    return out;
  }

  /** Keep only samples [start, end); edges that were cut get a short fade against clicks. */
  function crop(buffer, start, end, fadeMs = 5) {
    start = clamp(Math.round(start), 0, buffer.length);
    end = clamp(Math.round(end), start, buffer.length);
    const out = slice(buffer, start, end);
    const n = Math.min(Math.max(1, Math.round((buffer.sampleRate * fadeMs) / 1000)), out.length >> 1);
    for (let c = 0; c < out.numberOfChannels; c++) {
      const d = out.getChannelData(c);
      for (let i = 0; i < n; i++) {
        const g = (i + 1) / (n + 1);
        if (start > 0) d[i] *= g;
        if (end < buffer.length) d[d.length - 1 - i] *= g;
      }
    }
    const head = start > 0 ? n : 0;
    const tail = end < buffer.length ? n : 0;
    derived(out, [[null, 0, head], [buffer, start + head, end - tail], [null, 0, tail]]);
    return out;
  }

  /** Range between the first and last sample louder than `db` (any channel), or null if none is. */
  function soundBounds(buffer, db = -50) {
    const limit = Math.pow(10, db / 20);
    let first = buffer.length;
    let last = -1;
    for (let c = 0; c < buffer.numberOfChannels; c++) {
      const d = buffer.getChannelData(c);
      for (let i = 0; i < first; i++) if (Math.abs(d[i]) > limit) { first = i; break; }
      for (let i = d.length - 1; i > last; i--) if (Math.abs(d[i]) > limit) { last = i; break; }
    }
    return last < 0 ? null : { start: first, end: last + 1 };
  }

  // ------------------------------------------------------------------------
  // Markers: sorted, immutable arrays of { pos, name } (pos in samples)
  // ------------------------------------------------------------------------

  /** Markers after ripple-deleting [start, end): those inside go, later ones move left. */
  function markersAfterCut(markers, start, end) {
    const out = [];
    for (const m of markers) {
      if (m.pos > start && m.pos < end) continue;
      const pos = m.pos >= end ? m.pos - (end - start) : m.pos;
      if (!out.length || out[out.length - 1].pos !== pos) out.push({ ...m, pos });
    }
    return out;
  }

  /** Markers after keeping only [start, end). */
  function markersAfterCrop(markers, start, end) {
    return markers.filter((m) => m.pos >= start && m.pos < end).map((m) => ({ ...m, pos: m.pos - start }));
  }

  /** Split [0, length) at the markers: [{ start, end, name }], in order, never empty. */
  function sections(markers, length) {
    const cuts = markers.filter((m) => m.pos < length);
    if (!cuts.length || cuts[0].pos > 0) cuts.unshift({ pos: 0, name: "" });
    return cuts.map((m, i) => ({ start: m.pos, end: i + 1 < cuts.length ? cuts[i + 1].pos : length, name: m.name }));
  }

  /**
   * Quiet stretches between sounds: every channel at or below `db` for at least
   * `minSeconds`. Silence at the very start or end is not a gap. Works in 5 ms steps.
   */
  function findGaps(buffer, db, minSeconds) {
    const limit = Math.pow(10, db / 20);
    const step = Math.max(1, Math.round(buffer.sampleRate * 0.005));
    const minLen = minSeconds * buffer.sampleRate;
    const data = [];
    for (let c = 0; c < buffer.numberOfChannels; c++) data.push(buffer.getChannelData(c));
    const gaps = [];
    let soundEnd = -1; // end of the last loud step, -1 before any sound
    for (let s = 0; s < buffer.length; s += step) {
      const e = Math.min(s + step, buffer.length);
      let loud = false;
      for (const d of data) {
        for (let i = s; i < e && !loud; i++) loud = Math.abs(d[i]) > limit;
        if (loud) break;
      }
      if (!loud) continue;
      if (soundEnd >= 0 && s - soundEnd >= minLen) gaps.push({ start: soundEnd, end: s });
      soundEnd = e;
    }
    return gaps;
  }

  /**
   * The quietest steady stretch (up to 0.8 s), as { start, end, db }, or null. Digital
   * silence doesn't count, and a fade is only used if nothing steadier exists.
   * Pauses regularly to keep the page responsive; `cancelled()` stops the search.
   */
  async function quietest(buffer, cancelled = () => false) {
    const step = Math.round(buffer.sampleRate * 0.05);
    const blocks = Math.floor(buffer.length / step);
    const span = Math.min(16, blocks);
    if (span < 3) return null;
    const level = new Float32Array(blocks); // mean square
    const data = [];
    for (let c = 0; c < buffer.numberOfChannels; c++) data.push(buffer.getChannelData(c));
    let pause = 0;
    for (let b = 0; b < blocks; b++) {
      let sum = 0;
      for (const d of data) for (let i = b * step, e = i + step; i < e; i++) sum += d[i] * d[i];
      level[b] = sum / (step * data.length);
      pause += step * data.length;
      if (pause > 1 << 22) {
        pause = 0;
        await new Promise((r) => setTimeout(r));
        if (cancelled()) return null;
      }
    }
    const best = [null, null]; // [steady, any]
    for (let b = 0; b + span <= blocks; b++) {
      let lo = Infinity;
      let hi = 0;
      for (let i = b; i < b + span; i++) {
        if (level[i] < lo) lo = level[i];
        if (level[i] > hi) hi = level[i];
      }
      if (!(lo > 1e-12)) continue; // -120 dB: nothing recorded here
      const hit = { start: b * step, end: (b + span) * step, db: 10 * Math.log10(hi) };
      if (hi / lo <= 4 && (!best[0] || hit.db < best[0].db)) best[0] = hit;
      if (!best[1] || hit.db < best[1].db) best[1] = hit;
    }
    return best[0] || best[1];
  }

  /** Copy with a short linear fade at both ends. */
  function fadeEdges(buffer, seconds) {
    const out = slice(buffer, 0, buffer.length);
    const n = Math.min(Math.round(seconds * buffer.sampleRate), buffer.length >> 1);
    for (let c = 0; c < out.numberOfChannels; c++) {
      const d = out.getChannelData(c);
      for (let i = 0; i < n; i++) {
        d[i] *= (i + 1) / (n + 1);
        d[d.length - 1 - i] *= (i + 1) / (n + 1);
      }
    }
    return out;
  }

  // ------------------------------------------------------------------------
  // Peaks
  // ------------------------------------------------------------------------

  /** Min/max summary per PEAK_BLOCK samples, per channel, for fast zoomed-out drawing. */
  class PeakCache {
    constructor(buffer) {
      this.buffer = buffer;
      this.block = PEAK_BLOCK;
      this.channels = [];
      const blocks = Math.ceil(buffer.length / PEAK_BLOCK);
      for (let c = 0; c < buffer.numberOfChannels; c++) {
        const data = buffer.getChannelData(c);
        const min = new Float32Array(blocks);
        const max = new Float32Array(blocks);
        for (let b = 0; b < blocks; b++) {
          const s0 = b * PEAK_BLOCK;
          const s1 = Math.min(s0 + PEAK_BLOCK, data.length);
          let lo = 1, hi = -1;
          for (let i = s0; i < s1; i++) {
            const v = data[i];
            if (v < lo) lo = v;
            if (v > hi) hi = v;
          }
          min[b] = lo;
          max[b] = hi;
        }
        this.channels.push({ data, min, max });
      }
    }

    /** Min/max of channel `c` over sample range [s0, s1). Returns [min, max] or null. */
    range(c, s0, s1) {
      const ch = this.channels[c];
      const len = ch.data.length;
      s0 = Math.max(0, Math.floor(s0));
      s1 = Math.min(len, Math.ceil(s1));
      if (s1 <= s0) {
        if (s0 >= len) return null;
        s1 = s0 + 1;
      }
      let lo = 1, hi = -1;
      const B = this.block;
      if (s1 - s0 >= B * 2) {
        // head (partial block), full blocks, tail (partial block)
        const b0 = Math.ceil(s0 / B);
        const b1 = Math.floor(s1 / B);
        for (let i = s0; i < b0 * B; i++) { const v = ch.data[i]; if (v < lo) lo = v; if (v > hi) hi = v; }
        for (let b = b0; b < b1; b++) { if (ch.min[b] < lo) lo = ch.min[b]; if (ch.max[b] > hi) hi = ch.max[b]; }
        for (let i = b1 * B; i < s1; i++) { const v = ch.data[i]; if (v < lo) lo = v; if (v > hi) hi = v; }
      } else {
        for (let i = s0; i < s1; i++) { const v = ch.data[i]; if (v < lo) lo = v; if (v > hi) hi = v; }
      }
      return [lo, hi];
    }
  }

  // ------------------------------------------------------------------------
  // WAV encoding (32-bit float, for sending the edit to the backend)
  // ------------------------------------------------------------------------

  function encodeWavBlob(buffer) {
    const channels = buffer.numberOfChannels;
    const frames = buffer.length;
    const sr = buffer.sampleRate;
    const dataBytes = frames * channels * 4;

    const header = new ArrayBuffer(44);
    const v = new DataView(header);
    const str = (o, s) => { for (let i = 0; i < s.length; i++) v.setUint8(o + i, s.charCodeAt(i)); };
    str(0, "RIFF");
    v.setUint32(4, 36 + dataBytes, true);
    str(8, "WAVE");
    str(12, "fmt ");
    v.setUint32(16, 16, true);
    v.setUint16(20, 3, true); // IEEE float
    v.setUint16(22, channels, true);
    v.setUint32(24, sr, true);
    v.setUint32(28, sr * channels * 4, true);
    v.setUint16(32, channels * 4, true);
    v.setUint16(34, 32, true);
    str(36, "data");
    v.setUint32(40, dataBytes, true);

    // Interleave in chunks so peak memory stays bounded for long files.
    const parts = [header];
    const CHUNK = 1 << 18; // frames
    const src = [];
    for (let c = 0; c < channels; c++) src.push(buffer.getChannelData(c));
    for (let f0 = 0; f0 < frames; f0 += CHUNK) {
      const n = Math.min(CHUNK, frames - f0);
      const chunk = new Float32Array(n * channels);
      if (channels === 1) {
        chunk.set(src[0].subarray(f0, f0 + n));
      } else {
        for (let i = 0, j = 0; i < n; i++) {
          for (let c = 0; c < channels; c++) chunk[j++] = src[c][f0 + i];
        }
      }
      parts.push(chunk);
    }
    return new Blob(parts, { type: "audio/wav" });
  }

  // ------------------------------------------------------------------------
  // Time formatting
  // ------------------------------------------------------------------------

  /** Seconds -> "MM:SS.mmm" (minutes keep counting past 59). */
  function formatTime(seconds) {
    if (!isFinite(seconds) || seconds < 0) seconds = 0;
    const totalMs = Math.round(seconds * 1000);
    const m = Math.floor(totalMs / 60000);
    const s = Math.floor((totalMs % 60000) / 1000);
    const ms = totalMs % 1000;
    return global.I18n.decimal(`${String(m).padStart(2, "0")}:${String(s).padStart(2, "0")}.${String(ms).padStart(3, "0")}`);
  }

  const api = {
    PEAK_BLOCK,
    clamp,
    makeBuffer,
    parseWav,
    decode,
    derived,
    rippleDelete,
    slice,
    crop,
    soundBounds,
    markersAfterCut,
    markersAfterCrop,
    sections,
    findGaps,
    quietest,
    fadeEdges,
    PeakCache,
    encodeWavBlob,
    formatTime,
    onDerived: null, // set by recovery.js
  };
  global.AudioBufferUtils = api;
})(window);
