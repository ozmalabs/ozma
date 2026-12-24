var products = new Map();
function step(action) {
    if (action[0] === 0) {
        products.set(action[1], {sku: action[1], details: {price: action[2], categories: action[3]}});
        return products.size;
    }
    if (action[0] === 1) {
        products.delete(action[1]);
        return products.size;
    }
    return Array.from(products.values())
        .filter(item => item.details.price >= action[1] && item.details.categories.includes(action[2]))
        .sort((left, right) => left.details.price - right.details.price || left.sku - right.sku)
        .slice(0, action[3])
        .map(item => [item.sku, item.details.price * 100, item.details.categories.length]);
}
