.PHONY: check dev-docs dev-desktop dev-nsh build-desktop
.PHONY: check-tools check-nsh-version check-nsh check-appkit
.PHONY: check-history check-history-metrics check-history-exact check-overview check-cleanup
.PHONY: release-macos release-windows release-publish

NSH_MANIFEST := apps/desktop/ext/cursor-byok-native/Cargo.toml

check: check-tools
	node .github/scripts/check-release.mjs
	node --test .github/scripts/*.test.mjs
	python3 -B -m unittest discover -s support/release -p "test_*.py"
	cargo fmt --all -- --check
	cargo clippy --locked --workspace --all-targets -- -D warnings
	cargo test --locked --workspace --all-targets
	npm --prefix apps/docs run check
	$(MAKE) check-nsh

dev-docs:
	npm --prefix apps/docs run dev

dev-desktop: check-nsh-version
	cd apps/desktop && nsh run

dev-nsh: dev-desktop

build-desktop: check-nsh-version
	cd apps/desktop && nsh build

check-tools: check-nsh-version

check-nsh-version:
	node .github/scripts/check-nsh.mjs $(NSH_MANIFEST)

check-appkit: check-nsh-version
	node support/appkit/run.mjs "$$(command -v nsh)"

check-nsh: check-nsh-version
	cargo fmt --manifest-path $(NSH_MANIFEST) -- --check
	cargo clippy --locked --manifest-path $(NSH_MANIFEST) --all-targets -- -D warnings
	cargo test --locked --manifest-path $(NSH_MANIFEST)
	cd apps/desktop && nsh check
	cd apps/desktop && nsh test
	cd apps/desktop && nsh build

check-history:
	cargo test --locked -p cursor-server --lib -- million_call_page_p95 --ignored --nocapture

check-history-metrics:
	cargo test --locked -p cursor-server --lib -- store::call_page::benchmark::metrics::million_metric_page_p95 --ignored --exact --nocapture

check-history-exact:
	cargo test --locked -p cursor-server --lib -- store::call_page::benchmark::exact::million_exact_id_page_p95 --ignored --exact --nocapture

check-overview:
	cargo test --locked -p cursor-server --lib -- store::call_page::benchmark::metrics::million_overview_p95 --ignored --exact --nocapture

check-cleanup:
	cargo test --locked -p cursor-server --lib -- store::storage::preview::benchmark::million_record_cleanup --ignored --exact --nocapture

# Release channel on Aliyun OSS. The logic lives in support/release/release.py so each
# recipe stays one quiet line. The key's password, if any, comes from
# TAURI_SIGNING_PRIVATE_KEY_PASSWORD; nothing prompts for it.
UPDATER_KEY ?= $(HOME)/.config/cursor-byok/updater-private.key
MACOS_TARGET ?= aarch64-apple-darwin
# The DMG needs a desktop session (hdiutil mounts/packs the volume). Set empty to skip it.
MACOS_INSTALLER ?= dmg
RELEASE_TOOL := python3 -B support/release/release.py

release-macos:
	@$(RELEASE_TOOL) build-macos --key $(UPDATER_KEY) --target $(MACOS_TARGET) $(if $(MACOS_INSTALLER),,--no-installer)

# Packages an executable built on Windows and signs it here, so the private key never leaves this machine.
release-windows:
	@test -n "$(WINDOWS_EXE)" || { echo "usage: make release-windows WINDOWS_EXE=/path/cursor-byok-desktop.exe [WINDOWS_SETUP=/path/to/setup.exe]" >&2; exit 1; }
	@$(RELEASE_TOOL) build-windows --key $(UPDATER_KEY) --exe "$(WINDOWS_EXE)" $(if $(WINDOWS_SETUP),--setup "$(WINDOWS_SETUP)")

release-publish:
	@$(RELEASE_TOOL) publish
