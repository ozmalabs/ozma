var subtotal = 0;
var discounts = 0;
function price(quantity, cents) { return quantity * cents; }
function rebate(quantity, cents) { return price(quantity, cents) - quantity; }
function step(quantity, cents) {
    subtotal = subtotal + price(quantity, cents);
    discounts = discounts + rebate(quantity, cents);
    return subtotal - discounts;
}
