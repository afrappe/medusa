.PHONY: certs lint test test-query run-server run-agent run-mcp build-wasm-sample sign-wasm compile-config ui-install ui-typecheck ui-lint ui-test ui-build run-ui

WASM_PLUGIN_OUT := target/wasm-plugins/icmp-probe.wasm
WASM_SIGN_KEY := .dev-certs/wasm-signing.key
WASM_SIGN_PUB := .dev-certs/wasm-signing.pub

certs:
	./scripts/gen-dev-certs.sh

lint:
	cargo fmt --all -- --check
	cargo clippy --workspace --all-targets -- -D warnings

test:
	cargo test --workspace

test-query:
	cargo test -p query

run-server:
	cargo run -p core-server

run-agent:
	cargo run -p edge-agent

run-mcp:
	cargo run -p core-server -- --mcp-stdio

build-wasm-sample:
	cargo build --manifest-path plugins/icmp-probe/Cargo.toml --target wasm32-wasip2 --release
	mkdir -p target/wasm-plugins
	cp plugins/icmp-probe/target/wasm32-wasip2/release/icmp_probe.wasm $(WASM_PLUGIN_OUT)

sign-wasm: build-wasm-sample
	@test -f $(WASM_SIGN_KEY) || cargo run -p cfgc -- keygen --private $(WASM_SIGN_KEY) --public $(WASM_SIGN_PUB)
	cargo run -p cfgc -- sign --key $(WASM_SIGN_KEY) --wasm $(WASM_PLUGIN_OUT) --output $(WASM_PLUGIN_OUT).sig
	cargo run -p cfgc -- verify --pubkey $(WASM_SIGN_PUB) --wasm $(WASM_PLUGIN_OUT) --sig $(WASM_PLUGIN_OUT).sig

compile-config:
	cargo run -p cfgc -- compile --input examples/vantage-point.yaml --output target/vantage-point.bin

ui-install:
	npm --prefix ui install

ui-typecheck:
	npm --prefix ui run typecheck

ui-lint:
	npm --prefix ui run lint

ui-test:
	npm --prefix ui run test

ui-build:
	npm --prefix ui run build

run-ui:
	npm --prefix ui run dev
