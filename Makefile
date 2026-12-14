.PHONY: dev test api-gen e2e build-release fmt clippy

fmt:
	mise exec -- cargo fmt --all

clippy:
	mise exec -- cargo clippy --workspace --all-targets -- -D warnings

test:
	mise exec -- cargo test --workspace

api-gen:
	mise exec -- cargo run -p kbots-cli -- openapi > web/openapi.json
	mise exec -- pnpm --dir web api:gen

dev:
	mise exec -- cargo run -p kbots-cli -- serve --dev-no-auth --emulator-mode

e2e:
	mise exec -- pnpm --dir web e2e

build-release:
	mise exec -- pnpm --dir web build
	mise exec -- cargo build --release -p kbots-cli
