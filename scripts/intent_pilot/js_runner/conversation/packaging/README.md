# Conversation source archive packaging

`package.py` builds a standalone, deterministic, source-only tarball for the
JS conversation pilot. It uses only the Python 3 standard library.

## Usage

From this directory (or any working directory):

```sh
python3 package.py --out /path/to/ozma-js-conversation-source.tar.gz
```

The source tree is resolved relative to the script location:

- repository root: `ozma/`
- runner root: `ozma/scripts/intent_pilot/js_runner/`
- output archive prefix: `ozma-js-conversation/`

The destination is created exclusively. If `--out` already exists as a file,
directory or symlink (including a dangling symlink), the builder exits nonzero
without modifying it. Missing parent directories are created. The archive is
written to a private temporary file in the destination directory, verified,
and then published atomically; temporary files are removed on success or
failure.

## Packaged source

Only these paths are considered:

- `host/` recursively
- `dispatch/` recursively
- `preview/package-lock.json` only
- `session/newer/probe.py` only
- `conversation/demo/` recursively
- `conversation/profile/` recursively
- `conversation/engine24/portable.sh`, `conversation/acceptance.json` and
  `conversation/attribution/observer.cjs` (exact files only)
- `conversation/README.md` if available, also copied to the archive root as
  `README.md`
- `ozma/COPYING` as archive root `COPYING` and `ozma/LICENSE.txt` as archive
  root `LICENSE.txt`

Files retain their relative paths under `ozma-js-conversation/`. The builder
does not package itself or other files under `conversation/packaging/`.

## Filtering and safety

- Allowlist: Rust, C/C++ bridge files, JS preload/ESM/CJS sources, Python,
  JSON manifests and graphs, Cargo files, shell scripts, Markdown/text and
  lockfiles.
- Excluded content: binaries and archive/object/bytecode suffixes, `node_modules`,
  `target`, `results`, `vendor`, `__pycache__`, `out`, `build`, `dist`,
  `.venv`, `coverage`, `output(s)`, `logs`, hidden files/directories,
  `@github`/`copilot` trees, symlinks, non-UTF-8 or NUL-containing files,
  binary magic headers, and files larger than 1 MiB (`1048576` bytes).
- Required files are checked explicitly: project `COPYING` and `LICENSE.txt`,
  host and dispatch `Cargo.toml`, host `build.rs`, host and dispatch Rust
  sources, `dispatch/preload.cjs`, `preview/package-lock.json`,
  `session/newer/probe.py`, `conversation/engine24/portable.sh`,
  `conversation/acceptance.json` and
  `conversation/attribution/observer.cjs`. `conversation/demo/` and
  `conversation/profile/` must each contain at least one allowlisted source
  file.
- The archived file list is sorted, and archive metadata is normalized
  (regular files only, mtime 0, uid/gid 0, empty names, mode `0755` for `.sh`
  and `0644` otherwise; gzip mtime 0). Identical source bytes therefore produce
  identical archive bytes.
- After writing, the archive is reopened and checked for regular-file type,
  safe relative names inside the prefix, allowed scope/extensions, sorted
  unique members, text content, size limit and required files.

## Tests

The offline tests use temporary mock trees only; they do not read the live
demo/profile siblings.

```sh
python3 -m unittest discover -s tests -v
# or
python3 tests/test_package.py
```

Tests cover deterministic bytes across repeated builds and changed source
timestamps/permissions, exact filtered contents, root `README.md`/`COPYING`/`LICENSE.txt`
mapping, optional README behavior, binary/oversize/symlink exclusions, missing
required sources, and refusal to overwrite existing files, symlinks and
directories.
