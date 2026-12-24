// Changed-operation control: count is subtracted from offset instead of added
// to offset inside the window end. Used only to prove the trace check is
// sensitive to a changed native operation.
function windowRemaining(offset, count, total) {
  return total - (offset - count);
}
