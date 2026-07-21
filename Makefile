.PHONY: build lint dev

lint:
	@npx -y prettier --write .
	@cargo fmt
	@cargo clippy

build: lint
	@cargo build

# Run a local dev server using ./tmp for application and data directories
dev:
	@mkdir -p ./tmp/app ./tmp/data
	@APPLICATION_HOST=localhost SERVER_HOST=127.0.0.1 APPLICATION_DIR=./tmp/app DATA_DIR=./tmp/data STATIC_FILES_DIR=server/static SERVER_PORT=4444 \
		cargo run --package server
