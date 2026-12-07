# Common tasks. `make help` lists them.

SIDECAR := sidecar/tandem-gm

.DEFAULT_GOAL := help
.PHONY: help run run-release app release universal dev fake-phone build test lint fmt fmt-check sidecar sidecar-check check clean

help: ## List targets
	@grep -E '^[a-z-]+:.*## ' $(MAKEFILE_LIST) | awk -F':.*## ' '{printf "  \033[1m%-14s\033[0m %s\n", $$1, $$2}'

run: ## Build, bundle and launch Tandem.app (debug)
	scripts/run-macos.sh debug

run-release: ## Build, bundle and launch Tandem.app (release)
	scripts/run-macos.sh release

app: ## Bundle a debug Tandem.app into target/debug
	scripts/bundle-macos.sh debug

release: ## Bundle a release Tandem.app into target/release
	scripts/bundle-macos.sh release

universal: ## Bundle a universal (arm64 + x86_64) release app and tandem-cli
	scripts/bundle-macos.sh release --universal

dev: ## Run against a fake phone on 127.0.0.1:1760 (start `make fake-phone` first)
	TANDEM_DATA_DIR=/tmp/tandem-dev TANDEM_NO_DISCOVERY=1 TANDEM_PEER=127.0.0.1:1760 cargo run -p tandem

fake-phone: ## Run a fake phone for `make dev`
	cargo run -p tandem-cli -- fake-phone --port 1760 --chatty 20

build: ## Build the whole workspace
	cargo build --workspace

test: ## Run the workspace tests
	cargo test --workspace

lint: ## Clippy, warnings as errors (like CI)
	cargo clippy --workspace --all-targets -- -D warnings

fmt: ## Format Rust and Go code
	cargo fmt --all
	gofmt -w $(SIDECAR)

fmt-check: ## Check formatting without changing files
	cargo fmt --all --check
	@test -z "$$(gofmt -l $(SIDECAR))" || { gofmt -l $(SIDECAR); exit 1; }

sidecar: ## Build the Google Messages helper (needs Go)
	cd $(SIDECAR) && go build -trimpath -ldflags="-s -w" -o tandem-gm .

sidecar-check: ## Vet and test the Google Messages helper
	cd $(SIDECAR) && go vet ./... && go test ./...

check: fmt-check lint test sidecar-check ## Everything CI runs

clean: ## Remove build output
	cargo clean
	rm -f $(SIDECAR)/tandem-gm
