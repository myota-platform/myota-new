# syntax=docker/dockerfile:1.7
#
# The Fleet watchdog.
#
# Static Go binary, distroless runtime — the same shape as the services, for the same reasons:
# nothing to exec into, no package manager, and a binary that needs no libc.
#
# **The one difference from a service image**: this program has no `replace` directives into
# `libs/`, so its build context is the module alone. Copying the shared libraries would rebuild
# it whenever an unrelated service changed a helper.
#
# The dependency tree is `client-go`, which is large. It is a CronJob image that runs for two
# seconds every ten minutes, so size costs nothing that matters; what it buys is a Kubernetes
# client with the API's own semantics instead of a hand-rolled one.

FROM golang:1.24-alpine AS build

WORKDIR /src

ENV CGO_ENABLED=0 \
    GOOS=linux \
    GOFLAGS=-mod=readonly

COPY apps/watchdog/go.mod apps/watchdog/go.sum ./apps/watchdog/

WORKDIR /src/apps/watchdog
RUN --mount=type=cache,target=/go/pkg/mod go mod download

COPY apps/watchdog/ ./

RUN --mount=type=cache,target=/go/pkg/mod \
    --mount=type=cache,target=/root/.cache/go-build \
    go build -trimpath -ldflags="-s -w" -o /out/watchdog .

FROM gcr.io/distroless/static-debian12:nonroot

COPY --from=build /out/watchdog /watchdog

# Non-root, as the distroless `nonroot` user. The job needs to delete Secrets in one namespace,
# which the Role grants — nothing here needs to be root.
USER nonroot:nonroot

ENTRYPOINT ["/watchdog"]
