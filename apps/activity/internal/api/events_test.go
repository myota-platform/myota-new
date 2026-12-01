package api

import (
	"context"
	"crypto/ed25519"
	"encoding/json"
	"io"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"github.com/golang-jwt/jwt/v5"
	"github.com/google/uuid"

	"github.com/myota-platform/myota-new/libs/ops"
	"github.com/myota-platform/myota-new/libs/session"
)

// issuer is what the verifier requires. A token signed by a key of ours and issued by
// something else is not a Myota token.
const testIssuer = "myota-core"

// token mints an EdDSA token with the given audience and extra claims.
func token(t *testing.T, key ed25519.PrivateKey, audience string, extra jwt.MapClaims) string {
	t.Helper()
	claims := jwt.MapClaims{
		"iss": testIssuer,
		"iat": time.Now().Add(-time.Second).Unix(),
		"exp": time.Now().Add(time.Minute).Unix(),
	}
	if audience != "" {
		claims["aud"] = audience
	}
	for name, value := range extra {
		claims[name] = value
	}
	signed, err := jwt.NewWithClaims(jwt.SigningMethodEdDSA, claims).SignedString(key)
	if err != nil {
		t.Fatalf("signing: %v", err)
	}
	return signed
}

// harness builds the smallest API that answers the internal routes: a verifier with one
// static key, and a feed the test controls.
func harness(t *testing.T) (*API, ed25519.PrivateKey, *fakeLog) {
	t.Helper()
	public, private, err := ed25519.GenerateKey(nil)
	if err != nil {
		t.Fatalf("generating a key: %v", err)
	}
	verifier := session.NewVerifier(session.StaticKeys{"": public}, testIssuer)
	log := slog.New(slog.NewTextHandler(io.Discard, nil))
	store := &fakeLog{}
	return &API{Verifier: verifier, Log: log, Events: store}, private, store
}

// fakeLog is the EventLog the handler needs, with the answer written by the test.
type fakeLog struct {
	events   []ops.Enqueued
	more     bool
	acked    []string
	readErr  error
	ackErr   error
	lastType []string
}

func (f *fakeLog) ReadEvents(_ context.Context, _ int64, _ int, types []string) (ops.Feed, error) {
	f.lastType = types
	if f.readErr != nil {
		return ops.Feed{}, f.readErr
	}
	next := int64(0)
	if len(f.events) > 0 {
		next = f.events[len(f.events)-1].Seq
	}
	return ops.Feed{Events: f.events, NextSeq: next, More: f.more}, nil
}

func (f *fakeLog) AckEvents(_ context.Context, consumer, source string, seq int64) error {
	if f.ackErr != nil {
		return f.ackErr
	}
	f.acked = append(f.acked, consumer+":"+source)
	return nil
}

func call(t *testing.T, handler http.Handler, request *http.Request) *httptest.ResponseRecorder {
	t.Helper()
	recorder := httptest.NewRecorder()
	handler.ServeHTTP(recorder, request)
	return recorder
}

// The feed is not public. An event payload can carry a verification link, so an
// unauthenticated read inside the cluster is an unauthenticated read for anything that gets
// a pod — which is why the contract's `security: []` was corrected rather than implemented.
func TestTheFeedRequiresAServiceToken(t *testing.T) {
	api, private, _ := harness(t)
	router := api.Router()

	t.Run("no credential", func(t *testing.T) {
		response := call(t, router, httptest.NewRequest("GET", "/internal/events", nil))
		if response.Code != http.StatusUnauthorized {
			t.Fatalf("status = %d, want 401", response.Code)
		}
	})

	t.Run("a participant session is not a service", func(t *testing.T) {
		request := httptest.NewRequest("GET", "/internal/events", nil)
		request.Header.Set("authorization", "Bearer "+token(t, private, "participant", jwt.MapClaims{
			"sub": uuid.NewString(),
			"sid": uuid.NewString(),
		}))
		response := call(t, router, request)
		if response.Code != http.StatusUnauthorized {
			t.Fatalf("status = %d, want 401: a session must not read the feed", response.Code)
		}
	})

	t.Run("a service token", func(t *testing.T) {
		request := httptest.NewRequest("GET", "/internal/events", nil)
		request.Header.Set("authorization", "Bearer "+token(t, private, "service", jwt.MapClaims{
			"svc": "core",
		}))
		response := call(t, router, request)
		if response.Code != http.StatusOK {
			t.Fatalf("status = %d, want 200: %s", response.Code, response.Body.String())
		}
	})
}

// The envelope is the contract's: CloudEvents attributes flattened beside `data`, which is the
// event body out of the stored envelope.
func TestTheFeedReturnsTheContractsEnvelope(t *testing.T) {
	api, private, store := harness(t)
	id := uuid.New()
	store.events = []ops.Enqueued{{
		Event: ops.Event{
			ID:      id,
			Type:    "geodata.entity.published.v1",
			Subject: "entity:8f3c",
			Payload: json.RawMessage(`{"specversion":"1.0","time":"2026-12-01T10:00:00Z","data":{"entityId":"8f3c"}}`),
		},
		Seq:       412,
		Partition: 3,
	}}

	request := httptest.NewRequest("GET", "/internal/events?after=0&limit=10", nil)
	request.Header.Set("authorization", "Bearer "+token(t, private, "service", jwt.MapClaims{"svc": "core"}))
	response := call(t, api.Router(), request)
	if response.Code != http.StatusOK {
		t.Fatalf("status = %d: %s", response.Code, response.Body.String())
	}

	var body struct {
		Events  []map[string]any `json:"events"`
		NextSeq int64            `json:"nextSeq"`
		More    bool             `json:"more"`
	}
	if err := json.Unmarshal(response.Body.Bytes(), &body); err != nil {
		t.Fatalf("decoding: %v", err)
	}
	if len(body.Events) != 1 {
		t.Fatalf("events = %d, want 1", len(body.Events))
	}
	event := body.Events[0]
	if event["id"] != id.String() {
		t.Errorf("id = %v, want %s", event["id"], id)
	}
	if event["type"] != "geodata.entity.published.v1" {
		t.Errorf("type = %v", event["type"])
	}
	if event["seq"] != float64(412) {
		t.Errorf("seq = %v, want 412", event["seq"])
	}
	if event["partition"] != float64(3) {
		t.Errorf("partition = %v, want 3", event["partition"])
	}
	data, ok := event["data"].(map[string]any)
	if !ok || data["entityId"] != "8f3c" {
		t.Errorf("data = %v, want the payload's data", event["data"])
	}
	if body.NextSeq != 412 {
		t.Errorf("nextSeq = %d, want 412", body.NextSeq)
	}
}

// The contract's `EventTypes` is one comma-separated parameter.
func TestTheTypesFilterIsCommaSeparated(t *testing.T) {
	api, private, store := harness(t)

	request := httptest.NewRequest("GET", "/internal/events?types=a.v1,%20b.v1", nil)
	request.Header.Set("authorization", "Bearer "+token(t, private, "service", jwt.MapClaims{"svc": "core"}))
	if response := call(t, api.Router(), request); response.Code != http.StatusOK {
		t.Fatalf("status = %d", response.Code)
	}
	if len(store.lastType) != 2 || store.lastType[0] != "a.v1" || store.lastType[1] != "b.v1" {
		t.Fatalf("types = %v, want [a.v1 b.v1]", store.lastType)
	}
}

func TestAnAcknowledgementIsRecorded(t *testing.T) {
	api, private, store := harness(t)
	body := strings.NewReader(`{"consumer":"activity","source":"core","seq":91}`)
	request := httptest.NewRequest("POST", "/internal/events/ack", body)
	request.Header.Set("authorization", "Bearer "+token(t, private, "service", jwt.MapClaims{"svc": "activity"}))

	response := call(t, api.Router(), request)
	if response.Code != http.StatusNoContent {
		t.Fatalf("status = %d: %s", response.Code, response.Body.String())
	}
	if len(store.acked) != 1 || store.acked[0] != "activity:core" {
		t.Fatalf("acked = %v", store.acked)
	}

	// A body without the required fields is refused rather than recorded.
	bad := strings.NewReader(`{"consumer":"","source":"core","seq":1}`)
	request = httptest.NewRequest("POST", "/internal/events/ack", bad)
	request.Header.Set("authorization", "Bearer "+token(t, private, "service", jwt.MapClaims{"svc": "activity"}))
	if response := call(t, api.Router(), request); response.Code != http.StatusBadRequest {
		t.Fatalf("status = %d, want 400", response.Code)
	}
}

// The readiness and contract endpoints exist under `/internal`, so every service answers the
// same probe path the chart and the gateway use.
func TestTheInternalReadinessAndContractAreServed(t *testing.T) {
	api, _, _ := harness(t)
	router := api.Router()

	for _, path := range []string{"/healthz", "/internal/healthz"} {
		if response := call(t, router, httptest.NewRequest("GET", path, nil)); response.Code != http.StatusOK {
			t.Fatalf("%s status = %d", path, response.Code)
		}
	}

	response := call(t, router, httptest.NewRequest("GET", "/internal/openapi.json", nil))
	if response.Code != http.StatusOK {
		t.Fatalf("contract status = %d", response.Code)
	}
	var document map[string]any
	if err := json.Unmarshal(response.Body.Bytes(), &document); err != nil {
		t.Fatalf("the contract is not JSON: %v", err)
	}
	if document["openapi"] == nil {
		t.Fatalf("the document has no openapi field")
	}
}
