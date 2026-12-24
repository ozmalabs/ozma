(function (host) {
  "use strict";
  function create(listRoot, pagerRoot, rows) {
    const state = host.OzmaWindowState.create(rows, 2);
    const list = host.OzmaMessageList.create(listRoot);
    const calls = [];
    function show(next) {
      const visible = state.select(next);
      list.render(visible, false);
      calls.push(next);
    }
    const pager = host.OzmaPager.create(pagerRoot, show);
    pager.render(1, Math.ceil(rows.length / 2));
    show(1);
    function snapshot() {
      return { page: state.current(), calls: calls.slice() };
    }
    return { snapshot: snapshot };
  }
  host.OzmaChannel = { create: create };
})(window);
