// Independently authored pure safe-integer kernel for list window bounds.
// Given a window starting at offset with count rows out of total rows,
// return the number of rows remaining after the window.
function windowRemaining(offset, count, total) {
  return total - (offset + count);
}
