.PHONY: certs lint test run-server run-agent build-wasm-sample sign-wasm compile-config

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

run-server:
	cargo run -p core-server

run-agent:
	cargo run -p edge-agent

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
