# syntax=docker/dockerfile:1.7
#
# The activity service.
#
# Same shape as the gateway's image — static Go binary, distroless runtime — because the
# build is the same and a second pattern would be a second thing to get wrong.
#
# The module replaces two libraries by path (`libs/ops` for the outbox, `libs/session` for the
# token verifier), so their sources are copied into the layout the `replace` directives name.
# Copying the whole repository would put every service's source in this build's context and
# cache; copying three directories keeps a change to `geodata` from rebuilding `activity`.

FROM golang:1.24-alpine AS build

WORKDIR /src

ENV CGO_ENABLED=0 \
    GOOS=linux \
    GOFLAGS=-mod=readonly

COPY apps/activity/go.mod apps/activity/go.sum ./apps/activity/
COPY libs/ops/go/go.mod libs/ops/go/go.sum ./libs/ops/go/
COPY libs/ops/go/*.go ./libs/ops/go/
COPY libs/ops/go/sql ./libs/ops/go/sql
COPY libs/session/go/go.mod libs/session/go/go.sum ./libs/session/go/
COPY libs/session/go/*.go ./libs/session/go/

WORKDIR /src/apps/activity
RUN --mount=type=cache,target=/go/pkg/mod go mod download

COPY apps/activity/ ./

RUN --mount=type=cache,target=/go/pkg/mod \
    --mount=type=cache,target=/root/.cache/go-build \
    go build -trimpath -ldflags="-s -w" -o /out/activity .

FROM gcr.io/distroless/static-debian12:nonroot

COPY --from=build /out/activity /activity

USER nonroot:nonroot

EXPOSE 8080

ENTRYPOINT ["/activity"]
