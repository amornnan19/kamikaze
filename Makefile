BIN := target/release/kamikaze
PREFIX ?= $(HOME)/.local
ARGS ?=

.PHONY: help run list build test lint install uninstall clean screenshots

help: ## Show available targets
	@grep -E '^[a-z]+:.*##' $(MAKEFILE_LIST) | awk -F':.*## ' '{printf "  make %-10s %s\n", $$1, $$2}'

run: build ## Open the TUI (make run ARGS=~/some/path)
	@$(BIN) $(ARGS)

list: build ## Print a text report, including global caches
	@$(BIN) --list --global $(ARGS)

build: ## Build the release binary
	cargo build --release

test: ## Run tests
	cargo test

lint: ## Run clippy and rustfmt check
	cargo clippy -- -D warnings
	cargo fmt --check

install: build ## Install to $(PREFIX)/bin
	install -d $(PREFIX)/bin
	install -m 755 $(BIN) $(PREFIX)/bin/kamikaze

uninstall: ## Remove the installed binary
	rm -f $(PREFIX)/bin/kamikaze

clean: ## Remove build outputs
	cargo clean

screenshots: ## Regenerate the README images from the real TUI
	sh scripts/screenshots.sh
