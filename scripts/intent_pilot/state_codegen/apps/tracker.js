var position = 0;
var velocity = 1;
var ticks = 0;
function delta(speed, duration) { return speed * duration; }
function step(acceleration, duration) {
    velocity = velocity + delta(acceleration, duration);
    position = position + delta(velocity, duration);
    ticks = ticks + 1;
    return position + ticks;
}
