(function (global) {
  "use strict";

  function normalize(value, count) {
    let total = Math.floor(count);
    if (!(total >= 1)) {
      total = 1;
    }

    let page = Math.floor(value);
    if (!(page >= 1)) {
      page = 1;
    }
    if (page > total) {
      page = total;
    }

    return { page: page, total: total };
  }

  function create(root, onChange) {
    let page = 1;
    let total = 1;

    const nav = document.createElement("nav");
    nav.className = "ozma-pager";
    nav.setAttribute("aria-label", "Pagination");

    const prev = document.createElement("button");
    prev.type = "button";
    prev.className = "ozma-pager-prev";
    prev.textContent = "Previous";

    const status = document.createElement("span");
    status.className = "ozma-pager-status";
    status.setAttribute("role", "status");
    status.setAttribute("aria-live", "polite");

    const next = document.createElement("button");
    next.type = "button";
    next.className = "ozma-pager-next";
    next.textContent = "Next";

    nav.append(prev, status, next);
    root.replaceChildren(nav);

    function paint() {
      status.textContent = "Page " + String(page) + " of " + String(total);
      prev.disabled = page <= 1;
      next.disabled = page >= total;
      nav.dataset.page = String(page);
      nav.dataset.total = String(total);
    }

    function move(delta) {
      const target = page + delta;
      if (target < 1 || target > total) {
        return;
      }
      page = target;
      paint();
      if (typeof onChange === "function") {
        onChange(page);
      }
    }

    prev.addEventListener("click", function () {
      move(-1);
    });

    next.addEventListener("click", function () {
      move(1);
    });

    function render(value, count) {
      const bounds = normalize(value, count);
      page = bounds.page;
      total = bounds.total;
      paint();
      return { page: page, total: total };
    }

    render(1, 1);
    return { render: render };
  }

  global.OzmaPager = { create: create };
})(window);
