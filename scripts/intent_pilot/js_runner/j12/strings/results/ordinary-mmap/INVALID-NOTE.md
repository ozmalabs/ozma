# Historical ordinary-file mmap evidence — corrections

These files are the unmodified prior J12 strings run (ordinary-file mmap,
writable-alias boundary not kernel-sealed) preserved for history. Keep them
labelled as historical evidence.

Review found two defects in the prior synthetic benchmark:

1. The `unique` label was invalid: the block generator used
   `base = (turnIndex * 131 + line * 17) % 251`, so content repeated every 251
   turns. Only 251 of the 650 turns had distinct content.
2. The stock baseline used `String.fromCharCode.apply` in 4,096-unit chunks and
   concatenation, adding temporary chunk allocation/copies; it was not the
   efficient stock construction baseline.

The new run (one directory up) verifies 650 distinct SHA-256 block hashes for
`unique`, uses stock `Buffer.toString('utf16le')`, includes a repeated
single-primitive reuse baseline, uses sealed memfd backing, and charges sealed
copy/resident bytes separately from PSS. These historical files were not
edited.
