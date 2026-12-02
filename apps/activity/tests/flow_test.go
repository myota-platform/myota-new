// Package activity_test drives the service through its HTTP surface, over a real PostgreSQL.
//
// The three acceptance criteria of P5 are properties of SQL and of the order the handler
// applies it in, so they are exercised here rather than with a mock:
//
//   - replaying the same QSO request creates one row;
//   - closing an activation twice is a 409, not a second event;
//   - a participant cannot read or write another participant's activation (404).
//
// `geodata` and `core` are stood in for by two small fakes, because what `activity` owes them
// is a shape, not their behaviour: an entity that is published, and a callsign that is
// verified. Their real behaviour is tested in their own suites.
package activity_test

import (
	"context"
	"crypto/ed25519"
	"crypto/rand"
	"encoding/json"
	"io"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"os"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/golang-jwt/jwt/v5"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5/pgxpool"

	"github.com/myota-platform/myota-new/apps/activity/internal/activations"
	"github.com/myota-platform/myota-new/apps/activity/internal/api"
	"github.com/myota-platform/myota-new/apps/activity/internal/awards"
	"github.com/myota-platform/myota-new/apps/activity/internal/upstream"
	"github.com/myota-platform/myota-new/libs/session"
)

// Place is one catalogue entry the fake will serve.
type Place struct {
	ID          uuid.UUID
	ProgrammeID uuid.UUID
	Name        string
	Elevation   *float64
	Published   bool
}

// FakeGeodata answers `GET /v1/entities/{id}` the way the catalogue does.
type FakeGeodata struct {
	mu     sync.Mutex
	places map[uuid.UUID]Place
	server *httptest.Server
}

func newFakeGeodata(t *testing.T) *FakeGeodata {
	t.Helper()
	fake := &FakeGeodata{places: map[uuid.UUID]Place{}}
	mux := http.NewServeMux()
	mux.HandleFunc("GET /v1/entities/{id}", func(w http.ResponseWriter, r *http.Request) {
		id, err := uuid.Parse(r.PathValue("id"))
		if err != nil {
			w.WriteHeader(http.StatusNotFound)
			return
		}
		fake.mu.Lock()
		place, known := fake.places[id]
		fake.mu.Unlock()
		if !known || !place.Published {
			w.WriteHeader(http.StatusNotFound)
			return
		}
		_ = json.NewEncoder(w).Encode(map[string]any{
			"id":              place.ID,
			"programmeId":     place.ProgrammeID,
			"name":            place.Name,
			"status":          "published",
			"elevationMetres": place.Elevation,
		})
	})
	fake.server = httptest.NewServer(mux)
	t.Cleanup(fake.server.Close)
	return fake
}

func (f *FakeGeodata) add(place Place) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.places[place.ID] = place
}

// FakeCore answers the callsign question and the service-token exchange.
type FakeCore struct {
	mu       sync.Mutex
	verified map[uuid.UUID][]string
	scopes   map[uuid.UUID][]string
	server   *httptest.Server
}

func newFakeCore(t *testing.T) *FakeCore {
	t.Helper()
	fake := &FakeCore{verified: map[uuid.UUID][]string{}, scopes: map[uuid.UUID][]string{}}
	mux := http.NewServeMux()
	mux.HandleFunc("POST /internal/token", func(w http.ResponseWriter, r *http.Request) {
		_ = json.NewEncoder(w).Encode(map[string]any{
			"accessToken": "a-service-token",
			"expiresAt":   time.Now().Add(time.Minute).UTC().Format(time.RFC3339),
			"audience":    "service",
		})
	})
	mux.HandleFunc("POST /internal/authorize", func(w http.ResponseWriter, r *http.Request) {
		var body struct {
			AccountID uuid.UUID `json:"accountId"`
			Scope     string    `json:"scope"`
		}
		if err := json.NewDecoder(r.Body).Decode(&body); err != nil {
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		fake.mu.Lock()
		allowed := false
		for _, scope := range fake.scopes[body.AccountID] {
			if scope == body.Scope {
				allowed = true
			}
		}
		fake.mu.Unlock()
		_ = json.NewEncoder(w).Encode(map[string]any{
			"allowed":         allowed,
			"effectiveScopes": fake.scopes[body.AccountID],
			"reason":          map[bool]string{true: "", false: "scope_not_held"}[allowed],
		})
	})
	mux.HandleFunc("POST /internal/callsigns/verify", func(w http.ResponseWriter, r *http.Request) {
		var body struct {
			AccountID uuid.UUID `json:"accountId"`
			Callsign  string    `json:"callsign"`
		}
		if err := json.NewDecoder(r.Body).Decode(&body); err != nil {
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		fake.mu.Lock()
		held := false
		for _, callsign := range fake.verified[body.AccountID] {
			if strings.EqualFold(callsign, body.Callsign) {
				held = true
			}
		}
		fake.mu.Unlock()
		_ = json.NewEncoder(w).Encode(map[string]any{"verified": held})
	})
	fake.server = httptest.NewServer(mux)
	t.Cleanup(fake.server.Close)
	return fake
}

// grant makes `scope` available to `account`, the way a role grant would.
func (f *FakeCore) grant(account uuid.UUID, scope string) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.scopes[account] = append(f.scopes[account], scope)
}

func (f *FakeCore) verify(account uuid.UUID, callsign string) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.verified[account] = append(f.verified[account], callsign)
}

// FakeStore is the records bucket, in memory. Presigned URLs are shaped like the real ones —
// a signed query with an expiry — without the signing, which `internal/s3` tests separately.
type FakeStore struct {
	mu      sync.Mutex
	objects map[string][]byte
}

func newFakeStore() *FakeStore {
	return &FakeStore{objects: map[string][]byte{}}
}

func (f *FakeStore) Put(_ context.Context, key, _ string, body []byte) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.objects[key] = body
	return nil
}

func (f *FakeStore) PresignGet(key string, ttl time.Duration) (string, time.Time) {
	return "https://records.example.test/" + key + "?X-Amz-Signature=deadbeef&X-Amz-Expires=" +
		strconv.Itoa(int(ttl.Seconds())), time.Now().Add(ttl)
}

// Harness is a router over a real database.
type Harness struct {
	app     http.Handler
	pool    *pgxpool.Pool
	core    *FakeCore
	places  *FakeGeodata
	store   *FakeStore
	private ed25519.PrivateKey
}

// slogDiscard drops log output. A test that prints every refused token is a test whose
// failure is buried.
// slogDiscard drops log output: a test that prints every refused token buries its own
// failure. Only the assertions speak.
func slogDiscard() *slog.Logger {
	return slog.New(slog.NewTextHandler(io.Discard, nil))
}

// newHarness builds one, or skips when there is no database.
func newHarness(t *testing.T) *Harness {
	t.Helper()
	url := os.Getenv("ACTIVITY_TEST_DATABASE_URL")
	if strings.TrimSpace(url) == "" {
		t.Skip("ACTIVITY_TEST_DATABASE_URL is not set; the activation flow was not exercised")
	}

	ctx := context.Background()
	pool, err := pgxpool.New(ctx, url)
	if err != nil {
		t.Fatalf("connecting: %v", err)
	}
	t.Cleanup(pool.Close)

	// One test at a time: they share a database and the tables are truncated between them.
	if _, err := pool.Exec(ctx, `
		TRUNCATE activation, qso, qso_correction, award_definition, award_progress,
		         award_request, award_issuance, ops.outbox_event, ops.job CASCADE`); err != nil {
		t.Fatalf("truncating: %v", err)
	}

	core := newFakeCore(t)
	places := newFakeGeodata(t)

	// One key for this test binary, handed to the verifier as a static source: the JWKS
	// fetch is `core`'s behaviour and is covered by the session package's own tests.
	public, private, err := ed25519.GenerateKey(rand.Reader)
	if err != nil {
		t.Fatalf("generating a key: %v", err)
	}
	verifier := session.NewVerifier(session.StaticKeys{"test-key": public}, "myota-core")
	store := newFakeStore()
	coreClient := upstream.NewCore(core.server.URL, "activity", strings.Repeat("s", 40))
	handler := &api.API{
		Activations: activations.New(pool, upstream.NewGeodata(places.server.URL)),
		Core:        coreClient,
		Awards:      awards.New(pool, store),
		Verifier:    verifier,
		Log:         slogDiscard(),
		Pool:        pool,
	}
	return &Harness{
		app: handler.Router(), pool: pool, core: core, places: places, store: store,
		private: private,
	}
}

// token signs a token the way `core` does — the verifier's real path, not a mock of it.
func (h *Harness) token(t *testing.T, account uuid.UUID, audience session.Audience) string {
	t.Helper()
	now := time.Now()
	claims := jwt.MapClaims{
		"iss": "myota-core",
		"aud": string(audience),
		"sub": account.String(),
		"sid": uuid.NewString(),
		"jti": uuid.NewString(),
		"iat": now.Unix(),
		"exp": now.Add(10 * time.Minute).Unix(),
	}
	token := jwt.NewWithClaims(jwt.SigningMethodEdDSA, claims)
	token.Header["kid"] = "test-key"
	signed, err := token.SignedString(h.private)
	if err != nil {
		t.Fatalf("signing: %v", err)
	}
	return signed
}

// do sends a request and returns the status and decoded body.
func (h *Harness) do(t *testing.T, method, path, token string, body any) (int, map[string]any) {
	t.Helper()
	var reader *strings.Reader
	if body != nil {
		encoded, err := json.Marshal(body)
		if err != nil {
			t.Fatalf("encoding the body: %v", err)
		}
		reader = strings.NewReader(string(encoded))
	} else {
		reader = strings.NewReader("")
	}
	request := httptest.NewRequest(method, path, reader)
	if body != nil {
		request.Header.Set("content-type", "application/json")
	}
	if token != "" {
		request.Header.Set("authorization", "Bearer "+token)
	}

	recorder := httptest.NewRecorder()
	h.app.ServeHTTP(recorder, request)

	var decoded map[string]any
	if recorder.Body.Len() > 0 {
		_ = json.Unmarshal(recorder.Body.Bytes(), &decoded)
	}
	return recorder.Code, decoded
}

// ── the criteria ────────────────────────────────────────────────────────────

func TestAContactWithoutAClientIdIsAccepted(t *testing.T) {
	// `clientQsoId` is optional in the contract — a client that generates one gets a
	// replay-safe log, and one that does not still gets a contact. The column is nullable and
	// the scan was not, so this returned 500 for every caller that omitted it.
	h := newHarness(t)
	account := uuid.New()
	h.core.verify(account, "EA7KLK")
	place := h.newPlace(t)
	token := h.token(t, account, session.AudienceParticipant)

	status, activation := h.do(t, "POST", "/v1/activations", token, map[string]any{
		"callsign":    "EA7KLK",
		"entityId":    place.ID,
		"programmeId": place.ProgrammeID,
	})
	if status != http.StatusCreated {
		t.Fatalf("starting: %d %v", status, activation)
	}

	status, contact := h.do(t, "POST", "/v1/activations/"+activation["id"].(string)+"/qsos", token,
		map[string]any{
			"workedCallsign": "DL1ABC",
			"band":           "20M",
			"mode":           "CW",
		})
	if status != http.StatusCreated {
		t.Fatalf("a contact with no clientQsoId must be accepted: %d %v", status, contact)
	}
	if contact["id"] == nil {
		t.Fatalf("the contact was not returned: %v", contact)
	}
}

func TestReplayingTheSameContactCreatesOneRow(t *testing.T) {
	h := newHarness(t)
	account := uuid.New()
	h.core.verify(account, "EA7KLK")
	place := h.newPlace(t)

	token := h.token(t, account, session.AudienceParticipant)
	status, activation := h.do(t, "POST", "/v1/activations", token, map[string]any{
		"callsign":    "EA7KLK",
		"entityId":    place.ID,
		"programmeId": place.ProgrammeID,
	})
	if status != http.StatusCreated {
		t.Fatalf("starting: %d %v", status, activation)
	}
	id := activation["id"].(string)

	contact := map[string]any{
		"clientQsoId":    "the-screen-generated-this",
		"workedCallsign": "DL1ABC",
		"band":           "20M",
		"mode":           "CW",
		"workedAt":       time.Now().UTC().Format(time.RFC3339),
	}

	status, first := h.do(t, "POST", "/v1/activations/"+id+"/qsos", token, contact)
	if status != http.StatusCreated {
		t.Fatalf("the first contact: %d %v", status, first)
	}

	// The retry: same client id, same body. One row, and the answer says so with a 200.
	status, second := h.do(t, "POST", "/v1/activations/"+id+"/qsos", token, contact)
	if status != http.StatusOK {
		t.Fatalf("the replay: %d %v, want 200 (already recorded)", status, second)
	}
	if first["id"] != second["id"] {
		t.Errorf("the replay answered a different row: %v vs %v", first["id"], second["id"])
	}

	var rows int
	if err := h.pool.QueryRow(context.Background(),
		"SELECT count(*) FROM qso WHERE activation_id = $1", id).Scan(&rows); err != nil {
		t.Fatalf("counting: %v", err)
	}
	if rows != 1 {
		t.Errorf("%d rows for one contact, want 1", rows)
	}

	// And the activation's counters describe the rows, not the requests.
	status, read := h.do(t, "GET", "/v1/activations/"+id, token, nil)
	if status != http.StatusOK {
		t.Fatalf("reading: %d %v", status, read)
	}
	activationView := read["activation"].(map[string]any)
	if activationView["qsoCount"].(float64) != 1 {
		t.Errorf("qsoCount = %v after a retry, want 1", activationView["qsoCount"])
	}
	// 20M × CW is 2 × 3.
	if activationView["points"].(float64) != 6 {
		t.Errorf("points = %v, want 6", activationView["points"])
	}
}

func TestClosingTwiceIsAConflictAndPublishesOneEvent(t *testing.T) {
	h := newHarness(t)
	account := uuid.New()
	h.core.verify(account, "EA7KLK")
	place := h.newPlace(t)
	token := h.token(t, account, session.AudienceParticipant)

	status, activation := h.do(t, "POST", "/v1/activations", token, map[string]any{
		"callsign": "EA7KLK", "entityId": place.ID, "programmeId": place.ProgrammeID,
	})
	if status != http.StatusCreated {
		t.Fatalf("starting: %d %v", status, activation)
	}
	id := activation["id"].(string)

	status, closed := h.do(t, "POST", "/v1/activations/"+id+"/close", token, map[string]any{})
	if status != http.StatusOK {
		t.Fatalf("closing: %d %v", status, closed)
	}
	if closed["status"] != "closed" {
		t.Errorf("status = %v, want closed", closed["status"])
	}

	status, body := h.do(t, "POST", "/v1/activations/"+id+"/close", token, map[string]any{})
	if status != http.StatusConflict {
		t.Fatalf("closing twice: %d %v, want 409", status, body)
	}

	var events int
	if err := h.pool.QueryRow(context.Background(),
		"SELECT count(*) FROM ops.outbox_event WHERE type = 'activity.activation.closed.v1'",
	).Scan(&events); err != nil {
		t.Fatalf("counting events: %v", err)
	}
	if events != 1 {
		t.Errorf("%d closed events, want exactly 1", events)
	}

	// The event carries what a consumer needs to count an award without asking back.
	var payload []byte
	if err := h.pool.QueryRow(context.Background(),
		"SELECT payload FROM ops.outbox_event WHERE type = 'activity.activation.closed.v1'",
	).Scan(&payload); err != nil {
		t.Fatalf("reading the event: %v", err)
	}
	var decoded map[string]any
	if err := json.Unmarshal(payload, &decoded); err != nil {
		t.Fatalf("decoding: %v", err)
	}
	for _, field := range []string{"activationId", "callsign", "entityId", "qsoCount", "points"} {
		if _, ok := decoded[field]; !ok {
			t.Errorf("the event is missing %s: %v", field, decoded)
		}
	}
}

func TestAnotherParticipantsActivationIsNotFound(t *testing.T) {
	h := newHarness(t)
	owner := uuid.New()
	stranger := uuid.New()
	h.core.verify(owner, "EA7KLK")
	h.core.verify(stranger, "DL1ABC")
	place := h.newPlace(t)

	ownerToken := h.token(t, owner, session.AudienceParticipant)
	status, activation := h.do(t, "POST", "/v1/activations", ownerToken, map[string]any{
		"callsign": "EA7KLK", "entityId": place.ID, "programmeId": place.ProgrammeID,
	})
	if status != http.StatusCreated {
		t.Fatalf("starting: %d %v", status, activation)
	}
	id := activation["id"].(string)

	strangerToken := h.token(t, stranger, session.AudienceParticipant)

	// Read: not found, not forbidden. Telling a stranger an id exists is more than they need.
	if status, body := h.do(t, "GET", "/v1/activations/"+id, strangerToken, nil); status != http.StatusNotFound {
		t.Errorf("reading a stranger's activation: %d %v, want 404", status, body)
	}
	// Write.
	status, body := h.do(t, "POST", "/v1/activations/"+id+"/qsos", strangerToken, map[string]any{
		"workedCallsign": "EA7XYZ", "band": "40M", "mode": "SSB",
		"workedAt": time.Now().UTC().Format(time.RFC3339),
	})
	if status != http.StatusNotFound {
		t.Errorf("logging against a stranger's activation: %d %v, want 404", status, body)
	}
	// Close.
	if status, body := h.do(t, "POST", "/v1/activations/"+id+"/close", strangerToken, map[string]any{}); status != http.StatusNotFound {
		t.Errorf("closing a stranger's activation: %d %v, want 404", status, body)
	}

	var rows int
	if err := h.pool.QueryRow(context.Background(),
		"SELECT count(*) FROM qso WHERE activation_id = $1", id).Scan(&rows); err != nil {
		t.Fatalf("counting: %v", err)
	}
	if rows != 0 {
		t.Errorf("%d contacts were written by a stranger, want 0", rows)
	}
}

// ── the edges ───────────────────────────────────────────────────────────────

func TestAnUnverifiedCallsignCannotAttributeAnActivation(t *testing.T) {
	h := newHarness(t)
	account := uuid.New()
	h.core.verify(account, "EA7KLK")
	place := h.newPlace(t)
	token := h.token(t, account, session.AudienceParticipant)

	status, body := h.do(t, "POST", "/v1/activations", token, map[string]any{
		"callsign": "DL1ABC", "entityId": place.ID, "programmeId": place.ProgrammeID,
	})
	if status != http.StatusForbidden {
		t.Fatalf("an unverified callsign: %d %v, want 403", status, body)
	}
}

func TestAnUnpublishedPlaceCannotBeActivated(t *testing.T) {
	h := newHarness(t)
	account := uuid.New()
	h.core.verify(account, "EA7KLK")
	place := h.newPlace(t)
	h.places.add(Place{ID: place.ID, ProgrammeID: place.ProgrammeID, Name: "Retired", Published: false})
	token := h.token(t, account, session.AudienceParticipant)

	status, body := h.do(t, "POST", "/v1/activations", token, map[string]any{
		"callsign": "EA7KLK", "entityId": place.ID, "programmeId": place.ProgrammeID,
	})
	if status != http.StatusUnprocessableEntity {
		t.Fatalf("an unpublished place: %d %v, want 422", status, body)
	}
}

func TestAnAdministratorTokenIsRefused(t *testing.T) {
	h := newHarness(t)
	place := h.newPlace(t)
	token := h.token(t, uuid.New(), session.AudienceAdmin)

	status, body := h.do(t, "POST", "/v1/activations", token, map[string]any{
		"callsign": "EA7KLK", "entityId": place.ID, "programmeId": place.ProgrammeID,
	})
	if status != http.StatusForbidden {
		t.Fatalf("an administrator token: %d %v, want 403", status, body)
	}
}

func TestTheNameIsCapturedAtStartAndSurvivesARename(t *testing.T) {
	h := newHarness(t)
	account := uuid.New()
	h.core.verify(account, "EA7KLK")
	place := h.newPlace(t)
	token := h.token(t, account, session.AudienceParticipant)

	status, activation := h.do(t, "POST", "/v1/activations", token, map[string]any{
		"callsign": "EA7KLK", "entityId": place.ID, "programmeId": place.ProgrammeID,
	})
	if status != http.StatusCreated {
		t.Fatalf("starting: %d %v", status, activation)
	}
	if activation["entityName"] != "Sierra de Grazalema" {
		t.Fatalf("entityName = %v", activation["entityName"])
	}

	// The catalogue renames the park, and closes: neither touches what this log recorded.
	h.places.add(Place{ID: place.ID, ProgrammeID: place.ProgrammeID,
		Name: "Renamed in 2027", Published: true})

	status, read := h.do(t, "GET", "/v1/activations/"+activation["id"].(string), token, nil)
	if status != http.StatusOK {
		t.Fatalf("reading: %d %v", status, read)
	}
	if got := read["activation"].(map[string]any)["entityName"]; got != "Sierra de Grazalema" {
		t.Errorf("entityName = %v after a rename, want the captured name", got)
	}
}

// newPlace registers a published place in the fake catalogue and returns it.
func (h *Harness) newPlace(t *testing.T) Place {
	t.Helper()
	elevation := 1358.0
	place := Place{
		ID:          uuid.New(),
		ProgrammeID: uuid.New(),
		Name:        "Sierra de Grazalema",
		Elevation:   &elevation,
		Published:   true,
	}
	h.places.add(place)
	return place
}
