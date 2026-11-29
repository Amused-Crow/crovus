// Eigenaar: FE1. Kleine UI-hulpen zonder inline JS (CSP): meldingen sluiten, dialogen openen/sluiten.
(function () {
  "use strict";

  function dismiss(toast) {
    if (!toast || toast.classList.contains("is-leaving")) return;
    toast.classList.add("is-leaving");
    setTimeout(function () { toast.remove(); }, 220);
  }

  // ok-meldingen verdwijnen vanzelf; warn/error blijven tot je ze sluit.
  function arm(root) {
    (root || document).querySelectorAll('[data-toast="ok"]:not([data-armed])').forEach(function (t) {
      t.setAttribute("data-armed", "");
      setTimeout(function () { dismiss(t); }, 6000);
    });
  }

  document.addEventListener("click", function (e) {
    var el = e.target.closest("[data-dismiss], [data-dialog-open], [data-dialog-close]");
    if (!el) return;
    if (el.hasAttribute("data-dismiss")) dismiss(el.closest(".toast"));
    if (el.hasAttribute("data-dialog-open")) {
      var d = document.getElementById(el.getAttribute("data-dialog-open"));
      if (d && d.showModal) d.showModal();
    }
    if (el.hasAttribute("data-dialog-close")) {
      var dlg = el.closest("dialog");
      if (dlg) dlg.close();
    }
  });

  document.addEventListener("change", function (e) {
    if (!e.target.matches("[data-label-select-all]")) return;
    document.querySelectorAll("[data-label-select]").forEach(function (box) {
      box.checked = e.target.checked;
    });
  });

  // Klik op de achtergrond van een modaal venster sluit het.
  document.addEventListener("click", function (e) {
    if (e.target.tagName === "DIALOG" && e.target.classList.contains("modal")) {
      var r = e.target.getBoundingClientRect();
      if (e.clientX < r.left || e.clientX > r.right || e.clientY < r.top || e.clientY > r.bottom) e.target.close();
    }
  });

  document.addEventListener("DOMContentLoaded", function () { arm(); });
  document.addEventListener("htmx:afterSettle", function (e) { arm(e.target); });

  // Mobiel menu (popover) sluiten zodra je navigeert.
  document.addEventListener("htmx:beforeRequest", function () {
    var nav = document.getElementById("sidebar");
    if (nav && nav.matches && nav.matches(":popover-open")) nav.hidePopover();
  });
})();
