// Eigenaar: FE1. Handtekeningvak voor [data-signature] (macro ui.signature_pad). Basis: poc/signature.
// - Pointer Events (vinger, pen, muis), touch-action:none in CSS zodat de pagina niet scrolt.
// - Scherp op elk scherm (devicePixelRatio); lijnen worden als punten bewaard en opnieuw getekend
//   bij draaien/resize, zonder vervorming (uniforme schaal).
// - Bij versturen: PNG-data-URL (bijgesneden, transparant, max. 2x) in het verborgen veld.
//   Leeg en verplicht → versturen geblokkeerd met melding. Een knop met data-sig-skip of formnovalidate
//   (bv. "printen en op papier tekenen") slaat de controle over.
// - Tweede klik op versturen terwijl het eerste verzoek loopt, wordt genegeerd.
(function () {
  "use strict";

  var MIN_INK = 20; // px lijnlengte; een tik of vlekje telt niet als handtekening

  function Pad(root) {
    this.root = root;
    this.canvas = root.querySelector("canvas");
    this.ctx = this.canvas.getContext("2d");
    this.field = root.querySelector("[data-sig-value]");
    this.error = root.querySelector("[data-sig-error]");
    this.strokes = [];     // [[{x,y}, ...], ...] in CSS-px van `ref`
    this.ref = null;       // {w,h} van het vak toen de eerste lijn begon
    this.ink = 0;
    this.current = null;
    this.color = getComputedStyle(root).getPropertyValue("--signature-ink").trim() || "#1c2330";
    this.resize();
    this.bind();
  }

  Pad.prototype.scale = function () {
    if (!this.ref) return 1;
    return Math.min(this.w / this.ref.w, this.h / this.ref.h);
  };

  Pad.prototype.resize = function () {
    var r = this.canvas.getBoundingClientRect();
    if (!r.width || !r.height) return;
    var dpr = window.devicePixelRatio || 1;
    this.w = r.width; this.h = r.height;
    this.canvas.width = Math.round(r.width * dpr);
    this.canvas.height = Math.round(r.height * dpr);
    this.ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    this.redraw();
  };

  Pad.prototype.style = function (ctx, s) {
    ctx.lineWidth = 2.6 * s;
    ctx.lineCap = "round";
    ctx.lineJoin = "round";
    ctx.strokeStyle = this.color;
    ctx.fillStyle = this.color;
  };

  // Vloeiende lijn: kwadratische curves via de middens tussen punten.
  Pad.prototype.drawStroke = function (ctx, pts, s, ox, oy) {
    ox = ox || 0; oy = oy || 0;
    if (pts.length === 1) {
      ctx.beginPath();
      ctx.arc(pts[0].x * s - ox, pts[0].y * s - oy, 1.4 * s, 0, Math.PI * 2);
      ctx.fill();
      return;
    }
    ctx.beginPath();
    ctx.moveTo(pts[0].x * s - ox, pts[0].y * s - oy);
    for (var i = 1; i < pts.length - 1; i++) {
      var mx = (pts[i].x + pts[i + 1].x) / 2, my = (pts[i].y + pts[i + 1].y) / 2;
      ctx.quadraticCurveTo(pts[i].x * s - ox, pts[i].y * s - oy, mx * s - ox, my * s - oy);
    }
    var l = pts[pts.length - 1];
    ctx.lineTo(l.x * s - ox, l.y * s - oy);
    ctx.stroke();
  };

  Pad.prototype.redraw = function () {
    var ctx = this.ctx, s = this.scale();
    ctx.clearRect(0, 0, this.w, this.h);
    this.style(ctx, s);
    for (var i = 0; i < this.strokes.length; i++) this.drawStroke(ctx, this.strokes[i], s);
  };

  Pad.prototype.point = function (e) {
    var r = this.canvas.getBoundingClientRect(), s = this.scale();
    return { x: (e.clientX - r.left) / s, y: (e.clientY - r.top) / s };
  };

  Pad.prototype.bind = function () {
    var self = this, c = this.canvas;
    c.addEventListener("pointerdown", function (e) {
      if (e.pointerType === "mouse" && e.button !== 0) return;
      e.preventDefault();
      c.setPointerCapture(e.pointerId);
      if (!self.ref) self.ref = { w: self.w, h: self.h };
      self.current = [self.point(e)];
      self.strokes.push(self.current);
      self.root.classList.add("is-active");
      self.redraw();
    });
    c.addEventListener("pointermove", function (e) {
      if (!self.current) return;
      var evs = e.getCoalescedEvents ? e.getCoalescedEvents() : [e];
      for (var i = 0; i < evs.length; i++) {
        var p = self.point(evs[i]), last = self.current[self.current.length - 1];
        var d = Math.hypot(p.x - last.x, p.y - last.y);
        if (d < 0.6) continue;
        self.ink += d;
        self.current.push(p);
      }
      self.redraw();
    });
    function stop() {
      if (!self.current) return;
      self.current = null;
      self.root.classList.remove("is-active");
      self.changed();
    }
    c.addEventListener("pointerup", stop);
    c.addEventListener("pointercancel", stop);
    c.addEventListener("lostpointercapture", stop);

    var clear = this.root.querySelector("[data-sig-clear]");
    if (clear) clear.addEventListener("click", function () { self.clear(); c.focus(); });

    if (window.ResizeObserver) new ResizeObserver(function () { self.resize(); }).observe(c);
    else window.addEventListener("resize", function () { self.resize(); });
  };

  Pad.prototype.hasInk = function () { return this.ink >= MIN_INK; };

  Pad.prototype.changed = function () {
    this.root.classList.toggle("has-ink", this.strokes.length > 0);
    if (this.hasInk()) this.showError(false);
    this.field.value = "";
  };

  Pad.prototype.clear = function () {
    this.strokes = []; this.ref = null; this.ink = 0; this.field.value = "";
    this.root.classList.remove("has-ink");
    this.redraw();
  };

  Pad.prototype.showError = function (on) {
    this.root.classList.toggle("has-error", on);
    if (this.error) this.error.hidden = !on;
  };

  // PNG van alleen de getekende lijnen, bijgesneden met wat marge, op 2x schaal (klein genoeg voor < 1 MB).
  Pad.prototype.toDataURL = function () {
    var minX = Infinity, minY = Infinity, maxX = -Infinity, maxY = -Infinity;
    this.strokes.forEach(function (st) {
      st.forEach(function (p) {
        if (p.x < minX) minX = p.x; if (p.y < minY) minY = p.y;
        if (p.x > maxX) maxX = p.x; if (p.y > maxY) maxY = p.y;
      });
    });
    var pad = 8, k = 2;
    var out = document.createElement("canvas");
    out.width = Math.max(1, Math.ceil((maxX - minX + pad * 2) * k));
    out.height = Math.max(1, Math.ceil((maxY - minY + pad * 2) * k));
    var ctx = out.getContext("2d");
    this.style(ctx, k);
    var ox = (minX - pad) * k, oy = (minY - pad) * k;
    for (var i = 0; i < this.strokes.length; i++) this.drawStroke(ctx, this.strokes[i], k, ox, oy);
    return out.toDataURL("image/png");
  };

  var pads = new WeakMap();
  function init(scope) {
    (scope || document).querySelectorAll("[data-signature]").forEach(function (el) {
      if (!pads.has(el)) pads.set(el, new Pad(el));
    });
  }

  // Capture-fase op document: draait vóór htmx (hx-boost) de formulierwaarden verzamelt.
  document.addEventListener("submit", function (e) {
    var form = e.target;
    var roots = form.querySelectorAll("[data-signature]");
    if (!roots.length) return;
    if (form.hasAttribute("data-submitting")) { e.preventDefault(); e.stopImmediatePropagation(); return; }
    var sub = e.submitter;
    var skip = sub && (sub.hasAttribute("data-sig-skip") || sub.hasAttribute("formnovalidate"));
    for (var i = 0; i < roots.length; i++) {
      var pad = pads.get(roots[i]);
      if (!pad) continue;
      if (pad.hasInk()) { pad.field.value = pad.toDataURL(); continue; }
      pad.field.value = "";
      if (!skip && roots[i].hasAttribute("data-required")) {
        e.preventDefault(); e.stopImmediatePropagation();
        pad.showError(true);
        pad.canvas.focus();
        pad.canvas.scrollIntoView({ block: "center", behavior: "smooth" });
        return;
      }
    }
    form.setAttribute("data-submitting", "");
  }, true);

  function release(e) {
    var f = e.detail && e.detail.elt && e.detail.elt.closest && e.detail.elt.closest("form");
    if (f) f.removeAttribute("data-submitting");
  }
  document.addEventListener("htmx:afterRequest", release);
  window.addEventListener("pageshow", function () {
    document.querySelectorAll("form[data-submitting]").forEach(function (f) { f.removeAttribute("data-submitting"); });
  });

  document.addEventListener("DOMContentLoaded", function () { init(); });
  document.addEventListener("htmx:load", function (e) { init(e.target); });
  window.CrovusSignature = { init: init }; // ponytail: alleen voor tests/debug
})();
