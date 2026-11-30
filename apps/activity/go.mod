module github.com/myota-platform/myota-new/apps/activity

go 1.24

require (
	github.com/google/uuid v1.6.0
	github.com/jackc/pgx/v5 v5.7.6
	github.com/myota-platform/myota-new/libs/ops v0.0.0
	github.com/myota-platform/myota-new/libs/session v0.0.0
)

require (
	github.com/golang-jwt/jwt/v5 v5.3.1 // indirect
	github.com/jackc/pgpassfile v1.0.0 // indirect
	github.com/jackc/pgservicefile v0.0.0-20240606120523-5a60cdf6a761 // indirect
	github.com/jackc/puddle/v2 v2.2.2 // indirect
	golang.org/x/crypto v0.37.0 // indirect
	golang.org/x/sync v0.13.0 // indirect
	golang.org/x/text v0.24.0 // indirect
)

// The shared modules are in this repository, built from the same commit as the service. A
// version number would let the image contain one revision of the outbox and the token
// verifier and another of the service.
replace (
	github.com/myota-platform/myota-new/libs/ops => ../../libs/ops/go
	github.com/myota-platform/myota-new/libs/session => ../../libs/session/go
)
