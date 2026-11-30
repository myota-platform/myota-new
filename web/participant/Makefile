# The participant app's own tasks.
#
# `make -C web/participant build` is the command P2's Verify block names. Thin wrappers so
# the commands in the issue stay stable if the invocation ever needs another flag.

SHELL := /bin/bash
.DEFAULT_GOAL := help

NPM ?= npm

.PHONY: install
install:
	@$(NPM) ci

.PHONY: build
build: install
	@$(NPM) run build
	@echo "built dist/"

.PHONY: test
test: install
	@$(NPM) test

.PHONY: dev
dev:
	@$(NPM) run dev

.PHONY: help
help:
	@echo "MyOTA participant app"
	@echo ""
	@echo "  make build   npm ci && vite build  → dist/"
	@echo "  make test    vitest (the client's rules)"
	@echo "  make dev     vite dev server"
