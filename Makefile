.PHONY: check dev-desktop dev-nsh build-desktop
.PHONY: check-tools check-nsh-version check-nsh
.PHONY: release-macos release-windows release-publish

DESKTOP_MANIFEST := apps/desktop/Cargo.toml
LOCAL_NSH_BIN := $(firstword $(wildcard $(CURDIR)/target/nsh-*/nsh/bin))
ifneq ($(LOCAL_NSH_BIN),)
export PATH := $(LOCAL_NSH_BIN):$(PATH)
endif
RELEASE_TARGETS := aarch64-apple-darwin x86_64-apple-darwin x86_64-pc-windows-msvc x86_64-unknown-linux-gnu

check: check-tools
	node .github/scripts/check-release.mjs
	node --test .github/scripts/*.test.mjs
	python3 -B -m unittest discover -s support/release -p "test_*.py"
	cargo fmt --all -- --check
	cargo clippy --locked --workspace --all-targets -- -D warnings
	cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
	cargo test --locked --workspace --exclude nsh-app-cursor-byok
	cargo test --locked -p nsh-app-cursor-byok --lib
	@for target in $(RELEASE_TARGETS); do \
		cargo tree --locked --manifest-path $(DESKTOP_MANIFEST) --package nsh-app-cursor-byok --target "$$target" --edges normal,build --prefix none >/dev/null || exit 1; \
	done
	@host_target=$$(rustc -vV | sed -n 's/^host: //p' | tr -d '\r'); \
		evidence_dir=$$(python3 -B support/release/evidence.py desktop --target "$$host_target" | tr -d '\r') && rm -rf "$$evidence_dir"
	$(MAKE) check-nsh

dev-desktop: check-nsh-version
	cd apps/desktop && nsh run

dev-nsh: dev-desktop

build-desktop: check-nsh-version
	cd apps/desktop && nsh build

check-tools: check-nsh-version

check-nsh-version:
	node .github/scripts/check-nsh.mjs $(DESKTOP_MANIFEST)

check-nsh: check-nsh-version
	cd apps/desktop && nsh check
	cd apps/desktop && nsh test
	cd apps/desktop && nsh build

# Release channel on Aliyun OSS. The logic lives in support/release/release.py so each
# recipe stays one quiet line. The key's password, if any, comes from
# TAURI_SIGNING_PRIVATE_KEY_PASSWORD; nothing prompts for it.
UPDATER_KEY ?= $(HOME)/.config/cursor-byok/updater-private.key
MACOS_TARGET ?= aarch64-apple-darwin
# The DMG needs a desktop session (hdiutil mounts/packs the volume). Set empty to skip it.
MACOS_INSTALLER ?= dmg
RELEASE_TOOL := python3 -B support/release/release.py

release-macos:
	@$(RELEASE_TOOL) build-macos --target $(MACOS_TARGET) $(if $(MACOS_INSTALLER),,--no-installer)

# Packages an executable built on Windows into the staging directory.
release-windows:
	@test -n "$(WINDOWS_EXE)" || { echo "usage: make release-windows WINDOWS_EXE=/path/cursor-byok-desktop.exe [WINDOWS_SETUP=/path/to/setup.exe]" >&2; exit 1; }
	@$(RELEASE_TOOL) build-windows --exe "$(WINDOWS_EXE)" $(if $(WINDOWS_SETUP),--setup "$(WINDOWS_SETUP)")

release-publish:
	@$(RELEASE_TOOL) publish --key $(UPDATER_KEY)
