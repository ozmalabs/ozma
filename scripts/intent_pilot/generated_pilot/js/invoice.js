// Unit price and discount are integer cents; the caller supplies the quantity.
function mix(price, quantity, discount) {
  return price * quantity - discount;
}
