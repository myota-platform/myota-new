package config

import (
	"errors"
	"strings"
	"testing"
)

func lookup(values map[string]string) func(string) (string, bool) {
	return func(name string) (string, bool) {
		value, ok := values[name]
		return value, ok
	}
}

func base() map[string]string {
	return map[string]string{
		"ACTIVITY_LISTEN_ADDR":     "0.0.0.0:8080",
		"ACTIVITY_DB_HOST":         "myota-activity-pgbouncer",
		"ACTIVITY_DB_PORT":         "6432",
		"ACTIVITY_DB_NAME":         "myota_activity",
		"ACTIVITY_DB_USER":         "myota",
		"ACTIVITY_DB_PASSWORD":     "not-a-real-password",
		"ACTIVITY_CORE_URL":        "http://core:8080",
		"ACTIVITY_TOKEN_ISSUER":    "myota-core",
		"ACTIVITY_SERVICE_CLIENTS": `{"activity":"a-secret-of-at-least-thirty-two-characters"}`,
	}
}

func TestACompleteConfigurationLoads(t *testing.T) {
	config, err := fromLookup(lookup(base()))
	if err != nil {
		t.Fatalf("fromLookup: %v", err)
	}
	if config.Issuer != "myota-core" {
		t.Errorf("issuer = %q", config.Issuer)
	}
	if config.JWKSURL != "http://core:8080/internal/auth/jwks" {
		t.Errorf("JWKSURL = %q", config.JWKSURL)
	}
	// The catalogue is a different Service from `core`, so it has its own address and a
	// default that only works inside the cluster.
	if config.GeodataURL != "http://geodata:8080" {
		t.Errorf("GeodataURL = %q", config.GeodataURL)
	}
	// The password arrives as a Secret and is assembled here; it must never be logged.
	if strings.Contains(config.String(), "not-a-real-password") {
		t.Errorf("String() leaks the password: %s", config.String())
	}
	if config.DatabaseURL != "postgres://myota:not-a-real-password@myota-activity-pgbouncer:6432/myota_activity?sslmode=disable" {
		t.Errorf("DatabaseURL = %q", config.DatabaseURL)
	}
}

func TestAMissingVariableIsNamed(t *testing.T) {
	values := base()
	delete(values, "ACTIVITY_DB_PASSWORD")
	_, err := fromLookup(lookup(values))
	if !errors.Is(err, ErrMissing) {
		t.Fatalf("err = %v, want ErrMissing", err)
	}
	if !strings.Contains(err.Error(), "ACTIVITY_DB_PASSWORD") {
		t.Errorf("the error does not name the variable: %v", err)
	}
}

func TestASecretTooShortIsRefused(t *testing.T) {
	// A credential compared for equality is guessable if it is short, and this one is
	// compared for equality by `core`.
	values := base()
	values["ACTIVITY_SERVICE_CLIENTS"] = `{"activity":"short"}`
	if _, err := fromLookup(lookup(values)); !errors.Is(err, ErrMalformed) {
		t.Fatalf("err = %v, want ErrMalformed", err)
	}
}

func TestAnAbsentServiceSecretIsMissingRatherThanEmpty(t *testing.T) {
	// The JSON object is present but has no entry for this service: a deployment that renamed
	// the service and not its credential. Refused at startup, not at the first activation.
	values := base()
	values["ACTIVITY_SERVICE_CLIENTS"] = `{"geodata":"a-secret-of-at-least-thirty-two-characters"}`
	if _, err := fromLookup(lookup(values)); !errors.Is(err, ErrMalformed) {
		t.Fatalf("err = %v, want ErrMalformed", err)
	}
}

func TestASingleSecretIsAcceptedForATest(t *testing.T) {
	values := base()
	delete(values, "ACTIVITY_SERVICE_CLIENTS")
	values["ACTIVITY_SERVICE_SECRET"] = "a-single-secret-for-a-local-run-1234"
	config, err := fromLookup(lookup(values))
	if err != nil {
		t.Fatalf("fromLookup: %v", err)
	}
	if config.ServiceSecret != "a-single-secret-for-a-local-run-1234" {
		t.Errorf("ServiceSecret = %q", config.ServiceSecret)
	}
}
