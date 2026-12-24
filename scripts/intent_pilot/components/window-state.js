// Host-independent shared state. The host owns input, storage and rendering.
(function (host) {
  "use strict";
  function create(rows, size) {
    let page = 1;
    function select(next) {
      if (!Number.isSafeInteger(next) || next < 1 || next > Math.ceil(rows.length / size)) {
        throw new RangeError("invalid page");
      }
      page = next;
      const start = (page - 1) * size;
      return rows.slice(start, start + size);
    }
    function current() {
      return page;
    }
    return { select: select, current: current };
  }
  host.OzmaWindowState = { create: create };
})(globalThis);
