/*
 * meters.js — stereo L/R peak meter driven by two Web Audio AnalyserNodes.
 *
 *   const meter = new StereoMeter(audioContext, canvas);
 *   someNode.connect(meter.input);
 */
(function (global) {
  "use strict";

  const FLOOR_DB = -60;
  const CEIL_DB = 3;
  const HOLD_MS = 1200;
  const FALL_DB_PER_SEC = 28;
  const SCALE = [-48, -36, -24, -18, -12, -6, -3, 0];

  class StereoMeter {
    constructor(ctx, canvas) {
      this.ctx = ctx;
      this.canvas = canvas;
      this.input = ctx.createGain();
      this.splitter = ctx.createChannelSplitter(2);
      this.input.connect(this.splitter);
      this.analysers = [0, 1].map((ch) => {
        const a = ctx.createAnalyser();
        a.fftSize = 2048;
        a.smoothingTimeConstant = 0;
        this.splitter.connect(a, ch);
        return a;
      });
      this.buf = new Float32Array(this.analysers[0].fftSize);
      this.level = [FLOOR_DB, FLOOR_DB];
      this.hold = [FLOOR_DB, FLOOR_DB];
      this.holdAt = [0, 0];
      this.maxPeak = -Infinity;
      this.clipped = false;
      this.last = performance.now();
      this.running = false;
      canvas.parentElement.addEventListener("click", () => this.reset());
    }

    reset() {
      this.clipped = false;
      this.maxPeak = -Infinity;
      this.hold = [FLOOR_DB, FLOOR_DB];
      this.draw();
    }

    start() {
      if (this.running) return;
      this.running = true;
      const loop = () => {
        if (!this.running) return;
        this.update();
        this.draw();
        requestAnimationFrame(loop);
      };
      requestAnimationFrame(loop);
    }

    stop() {
      this.running = false;
    }

    update() {
      const now = performance.now();
      const dt = (now - this.last) / 1000;
      this.last = now;
      for (let ch = 0; ch < 2; ch++) {
        this.analysers[ch].getFloatTimeDomainData(this.buf);
        let peak = 0;
        for (let i = 0; i < this.buf.length; i++) {
          const v = Math.abs(this.buf[i]);
          if (v > peak) peak = v;
        }
        const db = peak > 0 ? 20 * Math.log10(peak) : -Infinity;
        if (db > this.maxPeak) this.maxPeak = db;
        if (db >= 0) this.clipped = true;
        // instant attack, linear-in-dB release
        const fallen = this.level[ch] - FALL_DB_PER_SEC * dt;
        this.level[ch] = Math.max(Math.max(db, FLOOR_DB), fallen);
        if (this.level[ch] >= this.hold[ch] || now - this.holdAt[ch] > HOLD_MS) {
          this.hold[ch] = this.level[ch];
          this.holdAt[ch] = now;
        }
      }
    }

    draw() {
      const c = this.canvas;
      const dpr = window.devicePixelRatio || 1;
      const cssW = c.clientWidth || 168;
      const cssH = c.clientHeight || 30;
      if (c.width !== Math.round(cssW * dpr)) {
        c.width = Math.round(cssW * dpr);
        c.height = Math.round(cssH * dpr);
      }
      const g = c.getContext("2d");
      g.setTransform(dpr, 0, 0, dpr, 0, 0);
      g.clearRect(0, 0, cssW, cssH);

      const left = 12;
      const ledW = 8;
      const right = cssW - ledW - 6;
      const span = right - left;
      const xOf = (db) => left + ((Math.min(CEIL_DB, Math.max(FLOOR_DB, db)) - FLOOR_DB) / (CEIL_DB - FLOOR_DB)) * span;
      const barH = 7;
      const rows = [2, 11];

      g.font = "11px ui-monospace, Menlo, monospace";
      g.textBaseline = "middle";
      g.fillStyle = "#9a9a9a";
      g.fillText("L", 2, rows[0] + barH / 2);
      g.fillText("R", 2, rows[1] + barH / 2);

      const x0db = xOf(0);
      const x6db = xOf(-6);
      for (let ch = 0; ch < 2; ch++) {
        const y = rows[ch];
        g.fillStyle = "#1e1e1e";
        g.fillRect(left, y, span, barH);
        const x = xOf(this.level[ch]);
        // green-ish (accent) up to -6, amber to 0, red above
        g.fillStyle = "#35dc93";
        g.fillRect(left, y, Math.min(x, x6db) - left, barH);
        if (x > x6db) {
          g.fillStyle = "#ffb43d";
          g.fillRect(x6db, y, Math.min(x, x0db) - x6db, barH);
        }
        if (x > x0db) {
          g.fillStyle = "#ff4d4d";
          g.fillRect(x0db, y, x - x0db, barH);
        }
        if (this.hold[ch] > FLOOR_DB + 0.5) {
          const hx = xOf(this.hold[ch]);
          g.fillStyle = this.hold[ch] >= 0 ? "#ff4d4d" : "#ffffff";
          g.fillRect(hx - 1, y, 1.5, barH);
        }
      }

      // scale
      const labels = span > 115 ? [-48, -24, -12, -6, 0] : span > 85 ? [-48, -24, -12, 0] : []; // as many as have room
      g.fillStyle = "#8a8a8a";
      g.textBaseline = "top";
      g.textAlign = "center";
      for (const db of SCALE) {
        const x = xOf(db);
        g.fillRect(x, rows[1] + barH, 1, labels.length ? 2 : 4);
        if (labels.includes(db)) {
          g.fillText(String(Math.abs(db)), x, rows[1] + barH + 1);
        }
      }
      g.textAlign = "left";

      // clip LED
      g.fillStyle = this.clipped ? "#ff4d4d" : "#2a2a2a";
      g.fillRect(cssW - ledW - 2, rows[0], ledW, rows[1] + barH - rows[0]);
    }
  }

  global.StereoMeter = StereoMeter;
})(window);
