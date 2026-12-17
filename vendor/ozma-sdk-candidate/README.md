# Controller candidate dependencies

Offline snapshot of the MIT-licensed `ozmalabs/ozma-sdk` Rust workspace used
by the controller development checkout. Reproduce from the SDK repository:

```sh
git archive 7d965693da470a75a5b1d917247410177eeb4d53 rust LICENSE NOTICE | tar -x -C "$candidate_directory"
```

Keep this snapshot unmodified. It replaces the external `../../sdk-a5` checkout
dependency so even unrelated workspace packages can load on a clean clone.
The production `sdk` submodule is unchanged. Remove this directory and use the
reviewed SDK when provenance, two-consumer qualification and pin approval land.
