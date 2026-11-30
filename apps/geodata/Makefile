# The geodata service's own tasks.
#
# `make -C apps/geodata test` is the command issues A7 and A8 name in their Verify
# blocks, and it runs the same thing the repository gate runs for this crate. Kept as a
# Makefile rather than left as `cargo test` so the command in the issue stays stable if the
# invocation ever needs another flag.

SHELL := /bin/bash
.DEFAULT_GOAL := help

.PHONY: test
test:
	@echo "==> cargo test"
	@cargo test
	@if [ -z "$${GEODATA_TEST_DATABASE_URL:-}" ]; then \
	  echo ""; \
	  echo "  note  GEODATA_TEST_DATABASE_URL is not set, so the import pipeline was NOT"; \
	  echo "        exercised against a database. The unit tests ran. CI supplies a"; \
	  echo "        postgis service, so CI always runs the whole suite."; \
	fi

.PHONY: help
help:
	@echo "MyOTA geodata service"
	@echo ""
	@echo "  make test    cargo test (set GEODATA_TEST_DATABASE_URL for the pipeline suite)"
