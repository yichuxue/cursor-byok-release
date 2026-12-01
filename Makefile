.PHONY: check dev-docs dev-server dev-desktop build-server build-desktop build-docker
.PHONY: release-macos release-windows release-publish

check:
	node .github/scripts/check-release.mjs
	node --test .github/scripts/*.test.mjs
	python3 -B -m unittest discover -s support/release -p "test_*.py"
	cargo fmt --all -- --check
	cargo clippy --workspace --all-targets -- -D warnings
	cargo test --workspace --all-targets
	npm --prefix apps/docs run check

dev-docs:
	npm --prefix apps/docs run dev

dev-server:
	cargo run --package cursor-server --bin cursor-server

dev-desktop:
	cargo run --package cursor-byok-desktop

build-server:
	cargo build --release --package cursor-server --bin cursor-server

build-desktop:
	cargo build --release --package cursor-byok-desktop

build-docker:
	docker build --tag cursor-byok:local .

# Release channel on Aliyun OSS. RELEASING.md has the full procedure; the logic
# lives in support/release/release.py so each recipe stays one quiet line. The key's
# password, if any, comes from TAURI_SIGNING_PRIVATE_KEY_PASSWORD; nothing prompts for it.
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
