var total = 0;
function scale(x, y) { return x * y; }
function step(amount, rate) {
    total = total + scale(amount, rate);
    return total;
}
