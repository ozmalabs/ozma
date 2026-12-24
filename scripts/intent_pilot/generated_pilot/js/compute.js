// Independently authored pure integer kernel for the graph-derived Rust pilot.
// Runs unchanged in Node.js and in a Firefox Playwright page.
function mix(a, b, c) {
  return (a * 3 + b * (c - 7)) - (a - c) * 2 + -(-b);
}
