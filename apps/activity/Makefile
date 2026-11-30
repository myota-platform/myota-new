# The activity service's own tasks.
#
# `make -C apps/activity test` is the command P5's Verify block names, and it runs the same
# thing the repository gate runs for this module. Kept as a Makefile rather than left as
# `go test ./...` so the command in the issue stays stable if the invocation needs a flag.

SHELL := /bin/bash
.DEFAULT_GOAL := help

.PHONY: test
test:
	@echo "==> go test ./..."
	@go test ./...
	@if [ -z "$${ACTIVITY_TEST_DATABASE_URL:-}" ]; then \
	  echo ""; \
	  echo "  note  ACTIVITY_TEST_DATABASE_URL is not set, so the activation flow was NOT"; \
	  echo "        exercised against a database. The unit tests ran. CI supplies a"; \
	  echo "        postgres service, so CI always runs the whole suite."; \
	fi

.PHONY: build
build:
	@go build -trimpath -o bin/activity .
	@echo "built bin/activity"

.PHONY: fmt
fmt:
	@test -z "$$(gofmt -l .)" || { echo "gofmt wants to change:"; gofmt -l .; exit 1; }

.PHONY: lint
lint:
	@go vet ./...
	@echo "vet: ok"

.PHONY: help
help:
	@echo "MyOTA activity service"
	@echo ""
	@echo "  make test    go test ./...          (needs ACTIVITY_TEST_DATABASE_URL for the flow)"
	@echo "  make build   go build → bin/activity"
	@echo "  make fmt     gofmt check"
	@echo "  make lint    go vet"
