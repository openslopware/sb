.PHONY: check fix run c4 appimage help

check: ## Check formatting, lint and run all tests (default)
	cargo fmt --all --check
	cargo clippy --workspace --all-targets --all-features -- -D warnings
	cargo test --workspace --all-features

fix: ## Apply fmt and clippy fixes
	cargo fmt --all
	cargo clippy --workspace --all-targets --all-features --fix --allow-dirty --allow-staged

run: ## Run the release build
	cargo run --release -p samplebrowser --

c4: ## Browse the architecture model with LikeC4
	npx -y likec4 start architecture

appimage: ## Pack the release binary and its GStreamer runtime into target/appimage/
	packaging/appimage/make-appimage.sh

help: ## List available targets
	@awk -F ':.*## ' '/^[a-zA-Z0-9_-]+:.*## / {printf "%-8s %s\n", $$1, $$2}' $(MAKEFILE_LIST)
