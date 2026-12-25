/*
 * spectrogram.js — the spectrogram view of the clips in Advanced Mode.
 *
 * Only what is visible is computed: pictures ("tiles") of TILE columns at a hop close to the
 * zoom, in slices of a few milliseconds per frame, so that zooming, scrolling and playback stay
 * smooth on long files. Until a tile is ready, the nearest one of another zoom level is shown.
 */
(function (global) {
  "use strict";

  const N = 2048;               // window of one FFT
  const TILE = 256;             // columns per tile
  const ROWS = 192;
  const MIN_HOP = 32;
  const LOOKS = 4;              // windows per column at most, when a column is longer than one
  const SLICE_MS = 8;
  const MAX_TILES = 300;        // about 60 MB
  const LOW_HZ = 40;
  const HIGH_HZ = 20000;
  const FLOOR_DB = -96;
  const TOP_DB = -18;

  // ------------------------------------------------------------------------
  // Spectrum
  // ------------------------------------------------------------------------

  const hann = Float32Array.from({ length: N }, (_, i) => 0.5 - 0.5 * Math.cos((2 * Math.PI * i) / N));
  const cos = Float32Array.from({ length: N / 2 }, (_, i) => Math.cos((2 * Math.PI * i) / N));
  const sin = Float32Array.from({ length: N / 2 }, (_, i) => -Math.sin((2 * Math.PI * i) / N));
  const reversed = Uint16Array.from({ length: N }, (_, i) => {
    let r = 0;
    for (let b = 1; b < N; b <<= 1) r = (r << 1) | (i & b ? 1 : 0);
    return r;
  });
  const re = new Float32Array(N);
  const im = new Float32Array(N);

  function fft() {
    for (let i = 0; i < N; i++) {
      const j = reversed[i];
      if (j > i) {
        const a = re[i]; re[i] = re[j]; re[j] = a;
        const b = im[i]; im[i] = im[j]; im[j] = b;
      }
    }
    for (let half = 1; half < N; half <<= 1) {
      const step = N / 2 / half;
      for (let k = 0; k < half; k++) {
        const c = cos[k * step], s = sin[k * step];
        for (let i = k; i < N; i += half << 1) {
          const j = i + half;
          const x = re[j] * c - im[j] * s, y = re[j] * s + im[j] * c;
          re[j] = re[i] - x; im[j] = im[i] - y;
          re[i] += x; im[i] += y;
        }
      }
    }
  }

  const top = (rate) => Math.min(HIGH_HZ, rate / 2);
  /** Where a frequency is, from 0 at the bottom to 1 at the top. */
  const place = (hz, rate) => Math.log(hz / LOW_HZ) / Math.log(top(rate) / LOW_HZ);

  /** For every row from the top: its first and last bin, not rounded. */
  const bins = new Map();
  function binsOf(rate) {
    let b = bins.get(rate);
    if (!b) {
      const at = (row) => (LOW_HZ * Math.pow(top(rate) / LOW_HZ, 1 - row / ROWS) * N) / rate;
      b = Array.from({ length: ROWS }, (_, row) => [at(row + 1), at(row)]);
      bins.set(rate, b);
    }
    return b;
  }

  /** The levels (dB, 0 is a full-scale sine) of the rows of one column, all channels together. */
  function column(buffer, first, hop, out = new Float32Array(ROWS)) {
    const left = buffer.getChannelData(0);
    const right = buffer.numberOfChannels > 1 ? buffer.getChannelData(1) : null;
    const rows = binsOf(buffer.sampleRate);
    const looks = Math.min(LOOKS, Math.max(1, Math.ceil(hop / N)));
    const power = new Float32Array(N / 2 + 1);
    for (let l = 0; l < looks; l++) {
      const from = Math.round(first + (hop * (l + 0.5)) / looks) - N / 2;
      for (let i = 0; i < N; i++) {
        const s = from + i;
        const inside = s >= 0 && s < left.length;
        re[i] = inside ? left[s] * hann[i] : 0;
        im[i] = inside && right ? right[s] * hann[i] : 0;
      }
      fft();
      // Both channels went through one FFT; this is the sum of their power.
      for (let k = 0; k <= N / 2; k++) {
        const m = (N - k) % N;
        const p = (re[k] * re[k] + im[k] * im[k] + re[m] * re[m] + im[m] * im[m]) / 2;
        if (p > power[k]) power[k] = p;
      }
    }
    const scale = (right ? 0.5 : 1) * (4 / N) ** 2;
    for (let row = 0; row < ROWS; row++) {
      const [a, b] = rows[row];
      const mid = Math.min((a + b) / 2, N / 2 - 1);
      const k = Math.floor(mid);
      let p = power[k] + (power[k + 1] - power[k]) * (mid - k);
      for (let i = Math.ceil(a); i <= b && i <= N / 2; i++) p = Math.max(p, power[i]);
      out[row] = 10 * Math.log10(p * scale + 1e-20);
    }
    return out;
  }

  // ------------------------------------------------------------------------
  // Tiles
  // ------------------------------------------------------------------------

  /** Quiet to loud: background, dark green, the accent colour, white. */
  const colours = new Uint32Array(256);
  {
    const stops = [[0, 14, 14, 14], [0.35, 18, 62, 44], [0.8, 53, 220, 147], [1, 255, 255, 255]];
    for (let i = 0; i < 256; i++) {
      const x = i / 255;
      const n = Math.max(1, stops.findIndex((s) => s[0] >= x));
      const [a, b] = [stops[n - 1], stops[n]];
      const f = (x - a[0]) / (b[0] - a[0]);
      const [r, g, bl] = [1, 2, 3].map((c) => Math.round(a[c] + (b[c] - a[c]) * f));
      colours[i] = (255 << 24) | (bl << 16) | (g << 8) | r;
    }
  }

  const ids = new WeakMap();
  let nextId = 1;
  const tiles = new Map(); // "buffer:hop:index" -> canvas, the oldest use first
  let wanted = [];
  let job = null;          // { key, buffer, hop, index, column, image }
  let pumping = false;
  let onTile = () => {};

  function keyOf(buffer, hop, index) {
    if (!ids.has(buffer)) ids.set(buffer, nextId++);
    return `${ids.get(buffer)}:${hop}:${index}`;
  }

  function cached(key) {
    const tile = tiles.get(key);
    if (tile) {
      tiles.delete(key);
      tiles.set(key, tile);
    }
    return tile;
  }

  function work() {
    const until = performance.now() + SLICE_MS;
    const levels = new Float32Array(ROWS);
    let done = false;
    while (performance.now() < until) {
      if (!job || !wanted.some((w) => w.key === job.key)) {
        const next = wanted[0];
        if (!next) break;
        job = { ...next, column: 0, image: new ImageData(TILE, ROWS) };
        job.pixels = new Uint32Array(job.image.data.buffer);
      }
      const { buffer, hop, index, pixels } = job;
      column(buffer, (index * TILE + job.column) * hop, hop, levels);
      for (let row = 0; row < ROWS; row++) {
        const v = ((levels[row] - FLOOR_DB) / (TOP_DB - FLOOR_DB)) * 255;
        pixels[row * TILE + job.column] = colours[v < 0 ? 0 : v > 255 ? 255 : v | 0];
      }
      if (++job.column < TILE) continue;
      const canvas = document.createElement("canvas");
      canvas.width = TILE;
      canvas.height = ROWS;
      canvas.getContext("2d").putImageData(job.image, 0, 0);
      tiles.set(job.key, canvas);
      if (tiles.size > MAX_TILES) tiles.delete(tiles.keys().next().value);
      wanted = wanted.filter((w) => w.key !== job.key);
      job = null;
      done = true;
    }
    if (done) onTile();
    if (wanted.length) requestAnimationFrame(work);
    else pumping = false;
  }

  /** Forget what was still to be computed; the drawing that follows asks again for what it shows. */
  function begin() {
    wanted = [];
  }

  /**
   * Draw a buffer between two x positions. `x(sample)` tells where a sample is, `spp` how many
   * samples a pixel has.
   */
  function draw(g, buffer, { from, to, spp, x, y, height }) {
    const hop = Math.max(MIN_HOP, 2 ** Math.round(Math.log2(Math.max(1, spp))));
    const last = Math.ceil(buffer.length / hop / TILE) - 1;
    const first = Math.max(0, Math.floor(from / hop / TILE));
    g.imageSmoothingEnabled = true;

    /** Part of a tile, over the samples from a to b. Whole pixels, or the seams would show. */
    const put = (tile, sx, sw, a, b) => {
      const left = Math.round(x(a));
      const width = Math.round(x(b)) - left;
      if (width > 0) g.drawImage(tile, sx, 0, sw, ROWS, left, y, width, height);
    };

    for (let index = first; index <= Math.min(last, Math.floor(to / hop / TILE)); index++) {
      const start = index * TILE * hop;
      const key = keyOf(buffer, hop, index);
      const tile = cached(key);
      if (tile) {
        put(tile, 0, TILE, start, start + TILE * hop);
        continue;
      }
      wanted.push({ key, buffer, hop, index });
      let found = false;
      for (let n = 2; n <= 64 && !found; n *= 2) {
        const coarse = tiles.get(keyOf(buffer, hop * n, Math.floor(index / n)));
        if (coarse) put(coarse, ((index % n) * TILE) / n, TILE / n, start, start + TILE * hop);
        found = !!coarse;
      }
      for (let n = 2; n <= 4 && !found; n *= 2) {
        for (let i = 0; i < n; i++) {
          const fine = tiles.get(keyOf(buffer, hop / n, index * n + i));
          if (fine) put(fine, 0, TILE, start + (i * TILE * hop) / n, start + ((i + 1) * TILE * hop) / n);
          found = found || !!fine;
        }
      }
    }
    if (wanted.length && !pumping) {
      pumping = true;
      requestAnimationFrame(work);
    }
  }

  global.Spectrogram = {
    ROWS,
    begin,
    draw,
    column,
    place,
    top,
    get busy() { return pumping; },
    set onTile(f) { onTile = f; },
  };
})(window);
