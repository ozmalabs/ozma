# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
#
# Rust-first Phase 4 defaults. The Python node/softnode/agent trees remain the
# one-release rollback and are reachable through the explicit legacy targets.
#
#   make            # show targets
#   make build      # release binaries: ozma-node, ozma-virtual-node, ozma-multiseat
#   make test       # cargo test --workspace
#   make install-node
#   make demo       # Rust backend (default)
#   make demo-python  # legacy Python backend, one release

CARGO ?= cargo
PYTHON ?= python3
PREFIX ?= $(HOME)/.local
TARGET_DIR ?= target/release
RELEASE_BINS := ozma-node ozma-softnode ozma-multiseat

.DEFAULT_GOAL := help
.PHONY: help build test check check-package test-one test-debug fmt clippy install-node install-node-system \
        demo demo-python legacy-python ui

help:
	@echo "Ozma Rust-first developer targets"
	@echo ""
	@echo "  make build              release Rust node binaries (default runtime)"
	@echo "  make test               cargo test --workspace"
	@echo "  make check              cargo check --workspace --all-targets"
	@echo "  make check-package PKG=...  cargo check for one package and all targets"
	@echo "  make test-one PKG=... TEST=...  run one package integration test target"
	@echo "  make test-debug PKG=... TEST=...  full-symbol single-target test under gdb"
	@echo "  make fmt                cargo fmt --all -- --check (advisory today)"
	@echo "  make clippy             cargo clippy --workspace --all-targets"
	@echo "  make install-node       install Rust binaries into \$$PREFIX (default $(PREFIX))"
	@echo "  make install-node-system  system layout; run as root, no sudo inside"
	@echo "  make demo               demo with the Rust node backend (default)"
	@echo "  make demo-python        legacy Python softnode backend (one release)"
	@echo "  make legacy-python      print the deprecated Python rollback commands"
	@echo "  make ui                 build the controller web UI"
	@echo "  make media-client       build the native player and controller UI"
	@echo "  make media-test         test the media clients and controller"
	@echo "  make media-desktop-test test the Tk presentation under Xvfb"
	@echo "  make media-owner-test   test ownership, handoff and local recovery"
	@echo "  make media-cross-owner-test  rehearse Python/Rust transfer on temporary storage"
	@echo "  make media-confined-owner-test  repeat transfer with Linux filesystem confinement"
	@echo "  make media-parity-test  compare Rust with the Python media reference"
	@echo "  make media-contract-review  generate and verify both isolated ABI 1.6 candidates"
	@echo "  make media-admission-test OZMA_MEDIA_REVIEW_DIR=...  check both provisional candidate manifests"
	@echo "  make media-candidate-test  generate, verify and exercise both provisional policies"
	@echo "  make media-storage-isolation-test  check Linux Landlock writer confinement"

build:
	$(CARGO) build --release --bins $(addprefix -p ,$(RELEASE_BINS))

test:
	$(CARGO) test --workspace

check:
	$(CARGO) check --workspace --all-targets

# TEST selects an integration-test target. Set CARGO_TARGET_DIR to isolate
# full-symbol debugger builds from routine builds with reduced debug info.
check-package:
	@test -n "$(PKG)" || { echo "usage: make check-package PKG=<package>" >&2; exit 2; }
	$(CARGO) check --locked --package "$(PKG)" --all-targets

test-one:
	@test -n "$(PKG)" && test -n "$(TEST)" || { echo "usage: make test-one PKG=<package> TEST=<test-target>" >&2; exit 2; }
	$(CARGO) test --locked --package "$(PKG)" --test "$(TEST)"

test-debug:
	@test -n "$(PKG)" && test -n "$(TEST)" || { echo "usage: make test-debug PKG=<package> TEST=<test-target>" >&2; exit 2; }
	@set -eu; messages=$$(mktemp); trap 'rm -f "$$messages"' EXIT; \
	CARGO_PROFILE_TEST_DEBUG=2 $(CARGO) test --locked --package "$(PKG)" --test "$(TEST)" --no-run --message-format=json-render-diagnostics > "$$messages"; \
	bin=$$($(PYTHON) -c 'import json,sys; (exe,) = [m["executable"] for m in map(json.loads,sys.stdin) if m.get("executable") and m["target"]["kind"] == ["test"] and m["target"]["name"] == sys.argv[1]]; print(exe)' "$(TEST)" < "$$messages"); \
	gdb --args "$$bin" --test-threads=1

fmt:
	$(CARGO) fmt --all -- --check

clippy:
	$(CARGO) clippy --workspace --all-targets -- -D warnings

install-node: build
	scripts/install-rust.sh --from-target $(TARGET_DIR) --prefix $(PREFIX) \
		--bin-dir $(PREFIX)/bin

install-node-system:
	scripts/install-rust.sh --system --from-target $(TARGET_DIR)

demo:
	bash demo/run_demo.sh

demo-python:
	bash demo/run_demo.sh --python

legacy-python:
	@echo "Deprecated one-release Python rollback (default is Rust):"
	@echo "  uv pip install ozma-softnode && ozma-softnode --name my-desktop"
	@echo "  bash demo/run_demo.sh --python"
	@echo "  bash install.sh --legacy-python"

ui:
	cd controller/ui && npm run build

.PHONY: media-client media-test media-desktop-test media-owner-test media-parity-test
.PHONY: media-cross-owner-test media-confined-owner-test media-contract-review media-storage-isolation-test
media-storage-isolation-test:
	@test "$$(uname -s)" = Linux || { echo 'Linux with Landlock ABI 3 or later required' >&2; exit 1; }
	$(CARGO) test --locked -p ozma-capability --test media_storage_isolation --no-run
	@set -eu; log=$$(mktemp); trap 'rm -f "$$log"' EXIT; \
	timeout 90s $(CARGO) test --locked -p ozma-capability --test media_storage_isolation -- --ignored --exact private_root_handoff > "$$log" || { cat "$$log"; exit 1; }; \
	cat "$$log"; grep -q 'test result: ok. 1 passed; 0 failed;' "$$log"

.PHONY: media-admission-test media-candidate-test
define run_media_admission
PYTHON="$$($(PYTHON) -c 'import sys; print(sys.executable)')" OZMA_MEDIA_REVIEW_DIR="$$(realpath "$$out")" $(CARGO) test --locked -p ozma-controller --test media_candidate_admission -- --include-ignored --nocapture
endef
media-admission-test:
	@test -n "$(OZMA_MEDIA_REVIEW_DIR)" || { echo 'Set OZMA_MEDIA_REVIEW_DIR to the output of make media-contract-review' >&2; exit 1; }
	$(PYTHON) -B scripts/review_media_inventory.py "$(OZMA_MEDIA_REVIEW_DIR)" > /dev/null
	@out="$(OZMA_MEDIA_REVIEW_DIR)"; $(run_media_admission)

# The review date is part of the pinned inventory, independent of the run date.
media-contract-review media-candidate-test:
	@set -eu; \
	out=$$(mktemp -d "$${TMPDIR:-/tmp}/ozma-media-review.XXXXXXXX"); \
	echo "Media review directory: $$out"; \
	$(PYTHON) -B scripts/prepare_media_contract.py --out "$$out" \
		--as-of 2026-12-24 --recapture-m0 --media-abi16-candidate; \
	$(PYTHON) -B scripts/review_media_inventory.py "$$out" > "$$out/inventory-review.json"; \
	echo "Inventory verified; review cutover findings separately in $$out/report.json"; \
	if [ "$@" = media-candidate-test ]; then \
		$(run_media_admission); \
	fi

media-cross-owner-test:
	$(CARGO) build --locked --manifest-path ozma-media-parity/Cargo.toml --bin cross_owner_fixture
	$(PYTHON) -m pytest -q tests/unit/test_media_cross_owner.py
	$(PYTHON) scripts/qualify_media_cross_owner.py --helper "$${CARGO_TARGET_DIR:-ozma-media-parity/target}/debug/cross_owner_fixture"

media-confined-owner-test: media-storage-isolation-test
	$(CARGO) build --locked --manifest-path ozma-media-parity/Cargo.toml --bin cross_owner_fixture
	$(PYTHON) scripts/qualify_media_cross_owner.py --confined --helper "$${CARGO_TARGET_DIR:-ozma-media-parity/target}/debug/cross_owner_fixture"
	@set -eu; log=$$(mktemp); trap 'rm -f "$$log"' EXIT; \
	$(CARGO) test --locked --manifest-path ozma-media-parity/Cargo.toml --lib confined_signed_cross_owner_handoff -- --ignored > "$$log" || { cat "$$log"; exit 1; }; \
	cat "$$log"; grep -q 'test result: ok. 1 passed; 0 failed;' "$$log"

media-client: ui
	$(CARGO) build --locked --release --manifest-path ozma-media-native/Cargo.toml

media-test:
	$(CARGO) test --locked --manifest-path ozma-media-intent/Cargo.toml
	$(CARGO) test --locked --manifest-path ozma-media-native/Cargo.toml -- --test-threads=1
	$(PYTHON) -m pytest -q tests/unit/controller/test_jellyfin_*.py \
		tests/unit/controller/test_media_*.py tests/unit/controller/test_playback_owner_api.py \
		tests/unit/controller/test_content_ticket_binding.py tests/unit/controller/test_hls_preparation.py \
		tests/unit/controller/test_continue_watching.py \
		tests/unit/test_ozma_media_service.py tests/unit/test_packaged_media_owner.py \
		tests/unit/test_media_ticket_authority.py tests/unit/test_media_egress.py \
		tests/unit/test_media_cutover.py tests/unit/test_media_plan.py tests/unit/test_review_media_inventory.py \
		tests/unit/test_manifest_gen_guard_scope.py

media-desktop-test:
	$(CARGO) build --locked --manifest-path ozma-media-native/Cargo.toml
	cd ozma-media-desktop && xvfb-run -a $(PYTHON) -m unittest discover -s tests -t . -v

media-owner-test: media-client media-cross-owner-test
	$(PYTHON) -m pytest -q tests/unit/controller/test_playback_owner_api.py \
		tests/unit/controller/test_playback_fencing.py tests/unit/controller/test_shared_playback_api.py \
		tests/unit/controller/test_media_receiver_owner.py tests/unit/controller/test_media_receiver_api.py \
		tests/unit/test_media_rollback.py tests/unit/test_media_loaded_rollback.py \
		tests/unit/test_media_sustained.py \
		tests/unit/test_media_process_handoff.py \
		tests/unit/test_media_handoff.py
	$(PYTHON) scripts/qualify_media_handoff.py
	$(PYTHON) scripts/qualify_media_cookie_boundary.py
	$(PYTHON) scripts/qualify_media_receiver.py
	$(PYTHON) scripts/qualify_media_rollback.py

media-parity-test:
	$(CARGO) test --locked -p ozma-controller --test media_candidate_admission
	$(CARGO) test --locked --manifest-path tools/media-probe-consumer/Cargo.toml
	$(CARGO) test --locked -p ozma-controller --test media_descriptor
	$(CARGO) test --locked -p ozma-controller --test media_credential_edge
	PYTHON="$$($(PYTHON) -c 'import sys; print(sys.executable)')" $(CARGO) test --locked -p ozma-controller --test media_credential_edge -- \
		--ignored --exact live_jellyfin_stream_credentials_through_controller_edge
	$(CARGO) test --locked --manifest-path ozma-media-probe/Cargo.toml
	PYTHON="$$($(PYTHON) -c 'import sys; print(sys.executable)')" $(CARGO) test --locked --manifest-path ozma-media-probe/Cargo.toml -- --ignored
	$(CARGO) test --locked -p ozma-capability --test client_negotiation --test forward_r8 \
		--test abi16 --test vectors_r9 --test python_stdlib_wire \
		--test media_storage_handoff --test media_storage_recovery --test media_multi_store --test media_cookie_scope
	$(CARGO) test --locked --manifest-path ozma-media-parity/Cargo.toml
	$(CARGO) test --locked --manifest-path ozma-media-intent/qualification/Cargo.toml
	$(PYTHON) docs/media-migration/m0/capture.py --check
