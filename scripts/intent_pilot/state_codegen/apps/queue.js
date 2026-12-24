var rows = new Map();
function step(event) {
    if (event[0] === 0) {
        rows.set(event[1], {id: event[1], meta: {score: event[2], tags: event[3]}});
        return rows.size;
    }
    if (event[0] === 1) {
        rows.delete(event[1]);
        return rows.size;
    }
    return Array.from(rows.values())
        .filter(row => row.meta.score >= event[1] && row.meta.tags.includes(event[2]))
        .sort((a, b) => b.meta.score - a.meta.score || a.id - b.id)
        .slice(0, event[3])
        .map(row => [row.id, row.meta.score * 2, row.meta.tags.length]);
}
