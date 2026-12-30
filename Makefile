.PHONY: certs lint test run-server run-agent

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
