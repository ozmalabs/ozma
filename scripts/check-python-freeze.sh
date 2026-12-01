#!/usr/bin/env bash
set -euo pipefail

# The legacy node trees are retained for rollback, but are frozen at the
# feature boundary. CI passes the pull request base SHA so this check cannot
# be bypassed by a shallow checkout or a moving branch.
base_sha=${1:?usage: $0 <base-sha>}

if ! git cat-file -e "${base_sha}^{commit}" 2>/dev/null; then
  echo "python freeze check: base commit ${base_sha} is unavailable" >&2
  exit 2
fi

violations=()
while IFS=$'\t' read -r status path _; do
  [[ "$status" == A* || "$status" == C* || "$status" == R* ]] || continue
  # Use a path-aware regular expression instead of a single-level glob:
  # legacy trees contain nested modules (for example agent/multiseat/*.py),
  # and a feature-freeze check that misses those files can be bypassed by
  # placing a new implementation below a subdirectory.
  if [[ "$path" =~ ^(node|softnode|agent)/.*\.py$ ]]; then
    violations+=("$status $path")
  fi
done < <(git diff --name-status "${base_sha}...HEAD" -- node softnode agent)

if ((${#violations[@]})); then
  echo "Python node/agent feature freeze violation: new legacy files detected:" >&2
  printf '  %s\n' "${violations[@]}" >&2
  echo "Port the feature to Rust, or explicitly document a security/compatibility exception." >&2
  exit 1
fi

echo "Python node/agent feature freeze check passed."
