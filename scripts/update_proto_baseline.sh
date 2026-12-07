#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-only
# Baselines belong to tagged SDK sources, not the runtime working tree.
set -eu
cat >&2 <<'MSG'
The protobuf baseline is maintained in ozmalabs/ozma-sdk.
Follow the pinned SDK release procedure in spec/proto/README.md:
https://github.com/ozmalabs/ozma-sdk/blob/e27ce8b206747ff826175b828ef4c6ee95b0bba0/spec/proto/README.md
Then adopt the reviewed SDK revision via a runtime submodule update.
No files were changed.
MSG
exit 1
