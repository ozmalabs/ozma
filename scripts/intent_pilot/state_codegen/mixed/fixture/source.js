var store = Object.create(null);

function step(event) {
  var op = event[0];
  if (op === 0) {
    var id = String(event[1]);
    var score = event[2];
    var tags = event[3];
    var copy = [];
    if (Array.isArray(tags)) {
      for (var i = 0; i < tags.length; i++) copy.push(String(tags[i]));
    }
    store[id] = { score: score, tags: copy };
    return Object.keys(store).length;
  }
  if (op === 1) {
    var removeId = String(event[1]);
    if (Object.prototype.hasOwnProperty.call(store, removeId)) {
      delete store[removeId];
      return 1;
    }
    return 0;
  }
  if (op === 2) {
    var threshold = event[1];
    var tag = String(event[2]);
    var limit = event[3];
    var ids = Object.keys(store).sort();
    var out = [];
    for (var j = 0; j < ids.length; j++) {
      var item = store[ids[j]];
      if (item.score >= threshold && item.tags.indexOf(tag) !== -1) {
        out.push(ids[j]);
      }
    }
    if (limit > 0 && out.length > limit) out = out.slice(0, limit);
    return out;
  }
  return 0;
}
