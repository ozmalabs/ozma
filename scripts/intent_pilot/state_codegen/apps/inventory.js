var stock = 500123;
var shipments = 0;
function units(boxes, size) { return boxes * size; }
function dispatch(boxes, size) { return units(boxes, size) + 1; }
function step(boxes, size) {
    stock = stock - dispatch(boxes, size);
    shipments = shipments + 1;
    return stock - shipments;
}
