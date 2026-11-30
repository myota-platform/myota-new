// Package config reads the deployment's configuration from the environment.
//
// Discrete variables rather than one connection string, for the reason every service here
// uses them: the password arrives as a Secret reference and everything else is readable
// configuration. A DSN puts a credential in a value somebody pastes into a ticket.
//
// Every variable is required unless it says otherwise, and a missing one stops the process
// at startup rather than at the first request that needs it. A replica that starts without
// its database passes its liveness probe and fails every request, which is the failure mode
// the first A1 deploy had.
package config

import (
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"strings"
	"time"
)

// Config is everything the service reads from its environment.
type Config struct {
	// ListenAddr is the address the API binds, e.g. `0.0.0.0:8080`.
	ListenAddr string
	// DatabaseURL is assembled from the discrete parts, never supplied as one string.
	DatabaseURL string
	// CoreURL is `core`'s base URL, for the callsign question.
	CoreURL string
	// GeodataURL is the catalogue's base URL, for the entity captured at activation start.
	GeodataURL string
	// ServiceName is this service's name in the client-credentials exchange.
	ServiceName string
	// ServiceSecret is its credential for that exchange.
	ServiceSecret string
	// Issuer is the `iss` claim a participant token must carry.
	Issuer string
	// JWKSURL is where `core` publishes its signing keys.
	JWKSURL string
	// KeyRefresh bounds how long a fetched key set is trusted.
	KeyRefresh time.Duration
	// The records bucket, for award certificates. A missing credential is not fatal at
	// startup — the service still serves awards and progress — and issuing one returns a
	// named error rather than a pod that will not start.
	S3Endpoint        string
	S3SigningEndpoint string
	S3Region          string
	S3BucketRecords   string
	S3AccessKey       string
	S3SecretKey       string
	// LogLevel is `debug`, `info`, `warn` or `error`, for the one log line format the
	// operator reads. Unknown values fall back to `info` rather than failing: a typo in a log
	// level must not stop a service that is otherwise configured.
	LogLevel string
}

// Errors Load can return, so a caller can tell a missing variable from a malformed one.
var (
	// ErrMissing means a required variable is absent or blank.
	ErrMissing = errors.New("config: a required variable is missing")
	// ErrMalformed means a variable is present and not usable.
	ErrMalformed = errors.New("config: a variable is malformed")
)

// Load reads the environment.
func Load() (Config, error) {
	return fromLookup(os.LookupEnv)
}

// fromLookup is Load over an injectable lookup, so the tests can state a configuration
// without mutating the process environment — which the Go test runner shares between
// parallel tests.
func fromLookup(lookup func(string) (string, bool)) (Config, error) {
	optional := func(name, fallback string) string {
		if value, ok := lookup(name); ok && strings.TrimSpace(value) != "" {
			return strings.TrimSpace(value)
		}
		return fallback
	}

	get := func(name string) (string, error) {
		value, ok := lookup(name)
		if !ok || strings.TrimSpace(value) == "" {
			return "", fmt.Errorf("%w: %s", ErrMissing, name)
		}
		return strings.TrimSpace(value), nil
	}

	listenAddr, err := get("ACTIVITY_LISTEN_ADDR")
	if err != nil {
		return Config{}, err
	}
	host, err := get("ACTIVITY_DB_HOST")
	if err != nil {
		return Config{}, err
	}
	port, err := get("ACTIVITY_DB_PORT")
	if err != nil {
		return Config{}, err
	}
	name, err := get("ACTIVITY_DB_NAME")
	if err != nil {
		return Config{}, err
	}
	user, err := get("ACTIVITY_DB_USER")
	if err != nil {
		return Config{}, err
	}
	password, err := get("ACTIVITY_DB_PASSWORD")
	if err != nil {
		return Config{}, err
	}
	coreURL, err := get("ACTIVITY_CORE_URL")
	if err != nil {
		return Config{}, err
	}
	// The catalogue is a separate Service from `core`, so its address is its own variable
	// with the in-cluster Service name as the default — the only value that works inside the
	// cluster and useless outside it, which is the point.
	geodataURL := "http://geodata:8080"
	if value, ok := lookup("ACTIVITY_GEODATA_URL"); ok && strings.TrimSpace(value) != "" {
		geodataURL = strings.TrimRight(strings.TrimSpace(value), "/")
	}
	issuer, err := get("ACTIVITY_TOKEN_ISSUER")
	if err != nil {
		return Config{}, err
	}

	serviceName := "activity"
	if value, ok := lookup("ACTIVITY_SERVICE_NAME"); ok && strings.TrimSpace(value) != "" {
		serviceName = strings.TrimSpace(value)
	}

	// The credential is one entry of a JSON object shared by every service, so a service
	// reads its own entry rather than being given a per-service variable that would have to
	// be duplicated in the chart.
	secret := ""
	if raw, ok := lookup("ACTIVITY_SERVICE_CLIENTS"); ok && strings.TrimSpace(raw) != "" {
		var clients map[string]string
		if err := json.Unmarshal([]byte(raw), &clients); err != nil {
			return Config{}, fmt.Errorf("%w: ACTIVITY_SERVICE_CLIENTS is not a JSON object: %v",
				ErrMalformed, err)
		}
		secret = clients[serviceName]
		if len(secret) < 32 {
			return Config{}, fmt.Errorf(
				"%w: ACTIVITY_SERVICE_CLIENTS gives %q no secret of at least 32 characters",
				ErrMalformed, serviceName)
		}
	} else if value, ok := lookup("ACTIVITY_SERVICE_SECRET"); ok && strings.TrimSpace(value) != "" {
		// A single variable, for a test or a local run. The deployment uses the JSON object.
		secret = strings.TrimSpace(value)
	}
	if secret == "" {
		return Config{}, fmt.Errorf("%w: ACTIVITY_SERVICE_CLIENTS (or ACTIVITY_SERVICE_SECRET)",
			ErrMissing)
	}

	logLevel := "info"
	if value, ok := lookup("ACTIVITY_LOG_LEVEL"); ok && strings.TrimSpace(value) != "" {
		switch strings.ToLower(strings.TrimSpace(value)) {
		case "debug", "info", "warn", "error":
			logLevel = strings.ToLower(strings.TrimSpace(value))
		}
	}

	keyRefresh := 60 * time.Second
	if raw, ok := lookup("ACTIVITY_JWKS_TTL_SECONDS"); ok && strings.TrimSpace(raw) != "" {
		seconds, err := time.ParseDuration(strings.TrimSpace(raw) + "s")
		if err != nil || seconds <= 0 {
			return Config{}, fmt.Errorf("%w: ACTIVITY_JWKS_TTL_SECONDS is not a positive number",
				ErrMalformed)
		}
		keyRefresh = seconds
	}

	return Config{
		ListenAddr:        listenAddr,
		DatabaseURL:       fmt.Sprintf("postgres://%s:%s@%s:%s/%s?sslmode=disable", user, password, host, port, name),
		CoreURL:           strings.TrimRight(coreURL, "/"),
		GeodataURL:        geodataURL,
		ServiceName:       serviceName,
		ServiceSecret:     secret,
		Issuer:            issuer,
		JWKSURL:           strings.TrimRight(coreURL, "/") + "/internal/auth/jwks",
		KeyRefresh:        keyRefresh,
		LogLevel:          logLevel,
		S3Endpoint:        optional("ACTIVITY_S3_ENDPOINT", ""),
		S3SigningEndpoint: optional("ACTIVITY_S3_SIGNING_ENDPOINT", ""),
		S3Region:          optional("ACTIVITY_S3_REGION", "us-east-1"),
		S3BucketRecords:   optional("ACTIVITY_S3_BUCKET_RECORDS", ""),
		S3AccessKey:       optional("ACTIVITY_S3_ACCESS_KEY", ""),
		S3SecretKey:       optional("ACTIVITY_S3_SECRET_KEY", ""),
	}, nil
}

// String renders the configuration for a log line, with the credentials left out.
func (c Config) String() string {
	return fmt.Sprintf("listen=%s core=%s geodata=%s issuer=%s jwksTTL=%s",
		c.ListenAddr, c.CoreURL, c.GeodataURL, c.Issuer, c.KeyRefresh)
}
