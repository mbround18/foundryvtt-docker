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
	@echo "Stopping any process on ports 4444/4445 if present"
	@for p in 4444 4445; do \
		pid=$$(ss -ltnp 2>/dev/null | awk '/:$${p} / {print $$6}' | sed -n 's/.*pid=\([0-9]*\),.*/\1/p'); \
		if [ -n "$$pid" ]; then echo "Killing PID $$pid on port $$p" && kill $$pid || true; fi; \
	done
	@APPLICATION_HOST=localhost SERVER_HOST=127.0.0.1 APPLICATION_DIR=./tmp/app DATA_DIR=./tmp/data STATIC_FILES_DIR=server/static SERVER_PORT=4444 \
		cargo run --package server
