# Connect client and widget repository

The public Ozma repository contains the Connect client boundary and local
widget support. Connect's hosted service, account APIs, hosted asset storage,
submission/review routes, and cloud operations belong in the private
`ozmaconnect` repository.

Ozma can install, validate, cache, and render local widget packs without a
Connect account or network access. Optional repository sync uses the public
index and archive formats through the local asset repository; it verifies
signatures when policy requires them and keeps its cache available offline.
The client does not contain Connect signing secrets or server code.

The widget repository is a free Git repository for community-submitted and
open-source UI components. Contributions are reviewed through the repository's
normal Git workflow. It is a source repository, with contributions reviewed as Git changes. Alpha access to
hosted Connect is invite-only; billing endpoints and UI remain explicit free
stubs and do not process payments.

The private Connect copy of hosted asset service code is intentionally not
mounted by its application while its schema and licence are reviewed. This
keeps the public Ozma controller independent of that service and avoids
implying that a hosted asset API is available today.

For local pack formats and validation, see [publishing.md](publishing.md).
For controller-side cache and sync behavior, see [operations.md](operations.md).
