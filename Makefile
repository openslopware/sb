.PHONY: check fix run c4 appimage appimage-nogst appimage-docker help

# Ubuntu baseline for appimage-docker; older means wider glibc compatibility.
# 24.04 = glibc 2.39 (default), 26.04 = 2.43. 22.04 cannot build: libspa 0.10
# needs SPA headers newer than its PipeWire 0.3.48 ships.
UBUNTU ?= 24.04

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

appimage: ## Build the release binary, pack an AppImage into target/appimage/ and smoke-test it
	cargo build --release -p samplebrowser
	packaging/appimage/make-appimage.sh
	packaging/appimage/verify-appimage.sh

appimage-nogst: ## Build the release binary WITHOUT GStreamer (PipeWire output), pack and smoke-test a gst-free AppImage
	cargo build --release -p samplebrowser --no-default-features --features pipewire-output,pipewire-input,fake-output
	GST_FREE=1 packaging/appimage/make-appimage.sh
	GST_FREE=1 packaging/appimage/verify-appimage.sh

appimage-docker: ## Build the AppImage on Ubuntu $(UBUNTU) in Docker (override: make appimage-docker UBUNTU=26.04)
	mkdir -p target/appimage
	docker build --build-arg UBUNTU_VERSION=$(UBUNTU) \
		--build-arg VCS_REF=$$(git rev-parse --short HEAD) \
		--build-arg WITH_LIBAV=$${WITH_LIBAV:-0} \
		-f packaging/appimage/Dockerfile -t samplebrowser-appimage:ubuntu$(UBUNTU) .
	docker run --rm -u $$(id -u):$$(id -g) -v $(CURDIR)/target/appimage:/out \
		samplebrowser-appimage:ubuntu$(UBUNTU) sh -c 'cp /build/target/appimage/*.AppImage /out/'

help: ## List available targets
	@awk -F ':.*## ' '/^[a-zA-Z0-9_-]+:.*## / {printf "%-8s %s\n", $$1, $$2}' $(MAKEFILE_LIST)
