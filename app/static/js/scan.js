// Eigenaar: FE1. Scanner- en toetsenbordhulp (SPEC §6.1). Hoort bij macro ui.scan_input:
//   <input data-scan data-scan-url=.. data-scan-target=.. data-scan-mode="issue|return"> binnen een groter formulier.
// Een USB/Bluetooth-scanner typt de code en drukt Enter. Hier:
//  - Enter POST alleen de code via htmx.ajax ({name: code, _csrf}), nooit het omliggende formulier;
//  - wachtrij: snel achter elkaar scannen verliest niets (één verzoek tegelijk, veld meteen weer leeg);
//  - Enter op een leeg veld klikt de eerste zichtbare [data-scan-continue] ("Verder"): de hele flow kan zonder muis;
//  - code staat al in een rij met data-codes (tag/serienummer/IMEI, gescheiden door spatie of |):
//      mode "issue"  → rij licht op, melding data-scan-dup, geen verzoek;
//      mode "return" → checkbox in die rij aangevinkt, melding data-scan-added, geen verzoek;
//  - fout-fragment (macro ui.scan_error) komt onder het veld i.p.v. in de lijst; veld schudt, telefoon trilt;
//  - nieuwe rij licht op, melding data-scan-added ({name} = data-scan-label van de rij);
//  - na elke swap gaat de focus terug naar het scanveld, tenzij je in een ander veld bezig bent;
//  - typt de scanner terwijl niets focus heeft, dan gaat de invoer alsnog naar het scanveld.
//  - cameraknop [data-scan-camera=<id scanveld>]: opent venster <id>-cam met de achtercamera; zxing-wasm
//    (static/vendor/zxing, lokaal, pas bij eerste gebruik geladen) leest de code, die dan dezelfde wachtrij ingaat.
// Verder: [data-remove-row] haalt de rij tr[data-codes] weg; [data-picker-input]: Enter volgt [data-pick-first]
// in het resultaat (aria-controls, standaard #picker), pijltjes lopen door de [data-pick]-links.
(function () {
  "use strict";

  var queue = [];
  var busy = false;

  function visible(el) { return !!el && el.offsetParent !== null; }
  function first(sel) {
    var list = document.querySelectorAll(sel);
    for (var i = 0; i < list.length; i++) if (visible(list[i])) return list[i];
    return null;
  }
  function scanField() { return first("input[data-scan]"); }
  function csrf() {
    var m = document.querySelector('meta[name="csrf-token"]');
    return m ? m.content : "";
  }
  function norm(s) { return String(s || "").trim().toLowerCase(); }
  function q(sel) { try { return sel ? document.querySelector(sel) : null; } catch (e) { return null; } }
  function wrapOf(input) { return input.closest("[data-scan-wrap]"); }
  function msgBox(input) { return document.getElementById(input.id + "-msg"); }

  function say(input, kind, text) {
    var box = msgBox(input);
    if (!box) return;
    box.innerHTML = "";
    if (!text) return;
    var div = document.createElement("div");
    div.className = kind === "error" ? "is-error" : "is-ok";
    if (kind === "error") div.setAttribute("role", "alert");
    div.innerHTML = '<svg class="icon" aria-hidden="true"><use href="/static/img/icons.svg#' +
      (kind === "error" ? "circle-alert" : "circle-check") + '"></use></svg>';
    var span = document.createElement("span");
    span.textContent = text;
    div.appendChild(span);
    box.appendChild(div);
  }

  function shake(input) {
    var w = wrapOf(input);
    if (w) { w.classList.remove("is-shake"); void w.offsetWidth; w.classList.add("is-shake"); }
    if (navigator.vibrate) navigator.vibrate([60, 40, 60]);
  }

  function flashRow(row, cls) {
    row.classList.remove("is-new", "is-hit");
    void row.offsetWidth;
    row.classList.add(cls);
    row.scrollIntoView({ block: "nearest", behavior: "smooth" });
  }

  function findRow(scope, code) {
    var rows = (scope || document).querySelectorAll("[data-codes]");
    for (var i = 0; i < rows.length; i++) {
      if (norm(rows[i].getAttribute("data-codes")).split(/[\s|]+/).indexOf(code) !== -1) return rows[i];
    }
    return null;
  }
  function label(row, fallback) { return (row.getAttribute("data-scan-label") || fallback || "").trim(); }
  function fill(tpl, name, code) { return tpl.split("{name}").join(name).split("{code}").join(code); }

  // Code staat al in de lijst: lokaal afhandelen, geen verzoek. true = klaar.
  function local(input, raw) {
    var row = findRow(q(input.getAttribute("data-scan-target")), norm(raw));
    if (!row) return false;
    if (input.getAttribute("data-scan-mode") === "return") {
      var box = row.querySelector('input[type="checkbox"]');
      if (box && !box.checked) { box.checked = true; box.dispatchEvent(new Event("change", { bubbles: true })); }
      flashRow(row, "is-new");
      var tpl = input.getAttribute("data-scan-added");
      say(input, "ok", tpl ? fill(tpl, label(row, raw), raw) : "");
    } else {
      flashRow(row, "is-hit");
      var dup = input.getAttribute("data-scan-dup");
      if (dup) say(input, "error", fill(dup, label(row, raw), raw));
      shake(input);
    }
    return true;
  }

  function send(input, code) {
    if (!window.htmx) return Promise.resolve();
    var values = { _csrf: csrf() };
    values[input.name] = code;
    input.__scanCode = code;
    return htmx.ajax("POST", input.getAttribute("data-scan-url"), {
      source: input,
      target: input.getAttribute("data-scan-target"),
      swap: input.getAttribute("data-scan-swap") || "beforeend",
      values: values,
      headers: { "X-CSRF-Token": csrf() }
    }).catch(function () {});
  }

  function pump(input) {
    if (busy || !queue.length) return;
    busy = true;
    var w = wrapOf(input);
    if (w) w.classList.add("is-busy");
    var code = queue.shift();
    var p = local(input, code) ? Promise.resolve() : send(input, code);
    p.then(function () {
      busy = false;
      if (w) w.classList.remove("is-busy");
      var a = document.activeElement;
      if (!a || a === document.body || a === input) input.focus();
      pump(input);
    });
  }

  function picks(input) {
    var box = q("#" + (input.getAttribute("aria-controls") || "picker"));
    return box ? Array.prototype.slice.call(box.querySelectorAll("[data-pick]")) : [];
  }

  document.addEventListener("keydown", function (e) {
    var t = e.target;
    if (!t.matches) return;
    if (t.matches("input[data-scan]")) {
      if (e.key !== "Enter" || e.isComposing) return;
      e.preventDefault();            // nooit zelf het omliggende formulier versturen
      e.stopPropagation();
      var code = t.value.trim();
      t.value = "";
      if (code) { queue.push(code); pump(t); return; }
      if (!busy && !queue.length) { var next = first("[data-scan-continue]"); if (next) next.click(); }
      return;
    }
    if (t.matches("[data-picker-input]")) {
      if (e.key === "Enter" && !e.isComposing) {
        e.preventDefault();          // zoeken gebeurt al tijdens het typen
        var box = q("#" + (t.getAttribute("aria-controls") || "picker"));
        var hit = box && box.querySelector("[data-pick-first]");
        if (hit) hit.click();
      } else if (e.key === "ArrowDown") {
        var p = picks(t);
        if (p.length) { e.preventDefault(); p[0].focus(); }
      }
      return;
    }
    if (t.matches("[data-pick]") && (e.key === "ArrowDown" || e.key === "ArrowUp")) {
      var pi = document.querySelector("[data-picker-input]");
      var list = pi ? picks(pi) : [];
      var i = list.indexOf(t);
      e.preventDefault();
      if (e.key === "ArrowDown" && i < list.length - 1) list[i + 1].focus();
      else if (e.key === "ArrowUp") (i > 0 ? list[i - 1] : pi).focus();
      return;
    }
    // Niets heeft focus en er komt een gewoon teken binnen (scanner): naar het scanveld.
    var a = document.activeElement;
    if ((!a || a === document.body) && e.key.length === 1 && !e.ctrlKey && !e.metaKey && !e.altKey) {
      var f = scanField();
      if (f && !document.querySelector("dialog[open]")) { f.focus(); f.value += e.key; e.preventDefault(); }
    }
  }, true);

  // Fout-fragment van een scan naar de melding onder het veld in plaats van in de lijst.
  document.addEventListener("htmx:beforeSwap", function (e) {
    var src = e.detail.requestConfig && e.detail.requestConfig.elt;
    if (!src || !src.matches || !src.matches("input[data-scan]")) return;
    if ((e.detail.serverResponse || "").indexOf("data-scan-error") !== -1) {
      var box = msgBox(src);
      if (box) { e.detail.target = box; e.detail.swapOverride = "innerHTML"; }
      shake(src);
    }
  });

  document.addEventListener("htmx:afterSwap", function (e) {
    var src = e.detail.requestConfig && e.detail.requestConfig.elt;
    if (!src || !src.matches || !src.matches("input[data-scan]")) return;
    if (e.detail.target === msgBox(src)) return;
    var rows = e.detail.target.querySelectorAll("[data-codes]");
    var row = rows.length ? rows[rows.length - 1] : null;
    if (!row) return;
    flashRow(row, "is-new");
    var tpl = src.getAttribute("data-scan-added");
    say(src, "ok", tpl ? fill(tpl, label(row, src.__scanCode), src.__scanCode || "") : "");
  });

  // ---------- camera ----------
  var zxing = null;
  function loadZxing() {
    if (!zxing) zxing = new Promise(function (ok, fail) {
      var s = document.createElement("script");
      s.src = "/static/vendor/zxing/zxing-reader.js";
      s.onerror = fail;
      s.onload = function () {
        // ponytail: wasm altijd van deze server (offline); de bibliotheek wijst standaard naar een CDN.
        window.ZXingWASM.prepareZXingModule({
          overrides: { locateFile: function (p, prefix) { return /\.wasm$/.test(p) ? "/static/vendor/zxing/" + p : prefix + p; } },
          fireImmediately: true
        }).then(function () { ok(window.ZXingWASM); }, fail);
      };
      document.head.appendChild(s);
    });
    zxing.catch(function () { zxing = null; });
    return zxing;
  }
  function canUseCamera() { return !!(navigator.mediaDevices && navigator.mediaDevices.getUserMedia); }

  function openCamera(input) {
    var dlg = document.getElementById(input.id + "-cam");
    if (!dlg || !dlg.showModal) return;
    var video = dlg.querySelector("video");
    var msg = dlg.querySelector("[data-cam-msg]");
    var hint = msg.getAttribute("data-cam-hint") || msg.textContent;
    msg.setAttribute("data-cam-hint", hint);
    msg.textContent = hint;
    var stream = null, timer = null, stopped = false;
    function stop() {
      stopped = true;
      clearTimeout(timer);
      if (stream) stream.getTracks().forEach(function (t) { t.stop(); });
      video.srcObject = null;
    }
    dlg.addEventListener("close", stop, { once: true });
    dlg.showModal();
    Promise.all([
      navigator.mediaDevices.getUserMedia({ video: { facingMode: { ideal: "environment" } }, audio: false }),
      loadZxing()
    ]).then(function (r) {
      stream = r[0];
      if (stopped) return stop();
      video.srcObject = stream;
      video.play().catch(function () {});
      var canvas = document.createElement("canvas");
      var ctx = canvas.getContext("2d", { willReadFrequently: true });
      function tick() {
        if (stopped) return;
        if (video.readyState < 2 || !video.videoWidth) { timer = setTimeout(tick, 200); return; }
        canvas.width = video.videoWidth;
        canvas.height = video.videoHeight;
        ctx.drawImage(video, 0, 0);
        r[1].readBarcodes(ctx.getImageData(0, 0, canvas.width, canvas.height), { tryHarder: true, maxNumberOfSymbols: 1 })
          .then(function (res) {
            var hit = null;
            for (var i = 0; i < res.length; i++) if (res[i].isValid && res[i].text.trim()) { hit = res[i].text.trim(); break; }
            if (!hit || stopped) { timer = setTimeout(tick, 150); return; }
            dlg.close();
            if (navigator.vibrate) navigator.vibrate(40);
            queue.push(hit);
            pump(input);
          }, function () { timer = setTimeout(tick, 400); });
      }
      tick();
    }, function () {
      if (!stopped) msg.textContent = msg.getAttribute("data-cam-error");
    });
  }

  function showCameraButtons() {
    if (!canUseCamera()) return;
    var list = document.querySelectorAll("[data-scan-camera][hidden]");
    for (var i = 0; i < list.length; i++) list[i].hidden = false;
  }
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", showCameraButtons);
  else showCameraButtons();
  document.addEventListener("htmx:afterSettle", showCameraButtons);

  // Rij uit een nog niet opgeslagen lijst halen; cameraknop.
  document.addEventListener("click", function (e) {
    var cam = e.target.closest("[data-scan-camera]");
    if (cam) { openCamera(document.getElementById(cam.getAttribute("data-scan-camera"))); return; }
    var b = e.target.closest("[data-remove-row]");
    if (!b) return;
    var row = b.closest("tr[data-codes], [data-codes]");
    if (row) row.remove();
    var f = scanField();
    if (f) f.focus();
  });

  // Na andere swaps: focus terug naar het scanveld, tenzij je in een ander veld of venster bezig bent.
  document.addEventListener("htmx:afterSettle", function () {
    var a = document.activeElement;
    var busyElsewhere = a && a !== document.body && a.matches("input, select, textarea, [contenteditable], canvas, a, button");
    if (busyElsewhere || document.querySelector("dialog[open]")) return;
    var f = scanField();
    if (f) f.focus({ preventScroll: true });
  });
})();
