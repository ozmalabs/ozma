(function (global) {
  "use strict";

  function makeRow(row) {
    const li = document.createElement("li");
    li.className = "row";
    li.dataset.id = String(row.id);
    li.dataset.revision = String(row.revision);

    const author = document.createElement("span");
    author.className = "author";
    author.textContent = row.author;

    const text = document.createElement("span");
    text.className = "text";
    text.textContent = row.text;

    li.append(author, text);
    return li;
  }

  function create(rowsEl) {
    function captureAnchor() {
      const top = rowsEl.scrollTop;
      for (const el of rowsEl.children) {
        if (el.offsetTop + el.offsetHeight > top) {
          return { id: el.dataset.id, offset: el.offsetTop - top };
        }
      }
      return null;
    }

    function restoreAnchor(anchor) {
      if (!anchor) return;
      for (const el of rowsEl.children) {
        if (el.dataset.id === anchor.id) {
          rowsEl.scrollTop = Math.max(0, el.offsetTop - anchor.offset);
          return;
        }
      }
    }

    function render(rows, preserveScroll) {
      const apply = () => {
        const fragment = document.createDocumentFragment();
        for (const row of rows) {
          fragment.appendChild(makeRow(row));
        }
        rowsEl.replaceChildren(fragment);
      };
      if (preserveScroll) {
        const anchor = captureAnchor();
        apply();
        restoreAnchor(anchor);
      } else {
        apply();
      }
    }

    return { render, captureAnchor, restoreAnchor };
  }

  global.OzmaMessageList = { create };
})(window);
