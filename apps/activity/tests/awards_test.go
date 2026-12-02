package activity_test

import (
	"context"
	"encoding/json"
	"net/http"
	"testing"
	"time"

	"github.com/google/uuid"

	"github.com/myota-platform/myota-new/libs/session"
)

const explorerRules = `{"type":"at_least","count":1,"of":{"type":"closed_activations"}}`

// define creates an award as an administrator and activates it.
func (h *Harness) define(t *testing.T, programme uuid.UUID, code string, rules string) map[string]any {
	t.Helper()
	admin := uuid.New()
	h.core.grant(admin, "awards.manage")
	token := h.token(t, admin, session.AudienceAdmin)

	status, definition := h.do(t, "POST", "/v1/admin/awards", token, map[string]any{
		"programmeId": programme,
		"code":        code,
		"name":        "Explorer",
		"rules":       json.RawMessage(rules),
	})
	if status != http.StatusCreated {
		t.Fatalf("creating an award: %d %v", status, definition)
	}

	status, activated := h.do(t, "PATCH", "/v1/admin/awards/"+definition["id"].(string), token,
		map[string]any{"status": "active"})
	if status != http.StatusOK {
		t.Fatalf("activating the award: %d %v", status, activated)
	}
	return activated
}

// logAnActivation starts and closes one activation with `contacts` contacts, through the API.
func (h *Harness) logAnActivation(t *testing.T, account uuid.UUID, place Place, contacts int) string {
	t.Helper()
	token := h.token(t, account, session.AudienceParticipant)

	status, activation := h.do(t, "POST", "/v1/activations", token, map[string]any{
		"callsign": "EA7KLK", "entityId": place.ID, "programmeId": place.ProgrammeID,
	})
	if status != http.StatusCreated {
		t.Fatalf("starting: %d %v", status, activation)
	}
	id := activation["id"].(string)

	for index := 0; index < contacts; index++ {
		status, body := h.do(t, "POST", "/v1/activations/"+id+"/qsos", token, map[string]any{
			"clientQsoId":    uuid.NewString(),
			"workedCallsign": "DL1ABC",
			"band":           "20M",
			"mode":           "CW",
			"workedAt":       time.Now().UTC().Format(time.RFC3339),
		})
		if status != http.StatusCreated {
			t.Fatalf("contact %d: %d %v", index, status, body)
		}
	}

	status, closed := h.do(t, "POST", "/v1/activations/"+id+"/close", token, map[string]any{})
	if status != http.StatusOK {
		t.Fatalf("closing: %d %v", status, closed)
	}
	return id
}

// ── the criteria ────────────────────────────────────────────────────────────

func TestReRunningEvaluationDoesNotDuplicateProgressRows(t *testing.T) {
	h := newHarness(t)
	account := uuid.New()
	h.core.verify(account, "EA7KLK")
	place := h.newPlace(t)
	definition := h.define(t, place.ProgrammeID, "explorer-1", explorerRules)

	// Three evaluations, the way a worker retry and two reads would do it.
	for attempt := 0; attempt < 3; attempt++ {
		status, progress := h.do(t, "GET",
			"/v1/awards/"+definition["id"].(string)+"/progress",
			h.token(t, account, session.AudienceParticipant), nil)
		if status != http.StatusOK {
			t.Fatalf("progress: %d %v", status, progress)
		}
	}

	var rows int
	if err := h.pool.QueryRow(context.Background(),
		"SELECT count(*) FROM award_progress WHERE award_id = $1 AND account_id = $2",
		definition["id"], account).Scan(&rows); err != nil {
		t.Fatalf("counting: %v", err)
	}
	if rows != 1 {
		t.Errorf("%d progress rows after three evaluations, want 1", rows)
	}
}

func TestAnAwardWithAnUnmetConditionCannotBeRequested(t *testing.T) {
	h := newHarness(t)
	account := uuid.New()
	h.core.verify(account, "EA7KLK")
	place := h.newPlace(t)
	definition := h.define(t, place.ProgrammeID, "explorer-2",
		`{"type":"at_least","count":10,"of":{"type":"closed_activations"}}`)

	// One activation, ten required.
	h.logAnActivation(t, account, place, 1)
	token := h.token(t, account, session.AudienceParticipant)

	status, body := h.do(t, "POST", "/v1/awards/"+definition["id"].(string)+"/requests", token,
		map[string]any{})
	if status != http.StatusConflict {
		t.Fatalf("requesting an unmet award: %d %v, want 409", status, body)
	}
	if body["type"] != "about:blank#award-not-satisfied" {
		t.Errorf("type = %v", body["type"])
	}
	progress, ok := body["progress"].(map[string]any)
	if !ok {
		t.Fatalf("the refusal carries no progress: %v", body)
	}
	requirements, ok := progress["result"].(map[string]any)["requirements"].([]any)
	if !ok || len(requirements) == 0 {
		t.Fatalf("the refusal does not say what is missing: %v", progress)
	}
	first := requirements[0].(map[string]any)
	if first["have"].(float64) != 1 || first["need"].(float64) != 10 {
		t.Errorf("the requirement reads %v, want 1 of 10", first)
	}

	// Nothing was issued, and no request row was written for a refusal.
	var issuances int
	if err := h.pool.QueryRow(context.Background(),
		"SELECT count(*) FROM award_issuance WHERE award_id = $1", definition["id"]).Scan(&issuances); err != nil {
		t.Fatalf("counting issuances: %v", err)
	}
	if issuances != 0 {
		t.Errorf("%d issuances after a refusal, want 0", issuances)
	}
}

func TestAnAwardIsIssuedWithNoHumanInThePath(t *testing.T) {
	// The decision ADR-0036 records: an award is issued on evidence, and there is no
	// administration surface to approve, reject or issue one by hand. What that means in
	// practice is two facts this test holds at once:
	//
	//   - the participant's claim *is* the issuance (no `requested` state, no queue); and
	//   - the four `/v1/admin/award-requests*` routes answer as routes that do not exist.
	//
	// If somebody ever adds a gate, the first assertion fails; if somebody re-adds the
	// surface without changing the policy, the second does.
	h := newHarness(t)
	account := uuid.New()
	h.core.verify(account, "EA7KLK")
	place := h.newPlace(t)
	definition := h.define(t, place.ProgrammeID, "explorer-direct", explorerRules)
	h.logAnActivation(t, account, place, 1)
	participant := h.token(t, account, session.AudienceParticipant)
	awardID := definition["id"].(string)

	status, issuance := h.do(t, "POST", "/v1/awards/"+awardID+"/requests", participant, map[string]any{})
	if status != http.StatusCreated {
		t.Fatalf("a satisfied award must be issued on the claim: %d %v", status, issuance)
	}
	// The body is the issuance — not a request awaiting somebody.
	if issuance["issuedAt"] == nil {
		t.Fatalf("the response must be the issuance: %v", issuance)
	}
	if _, waiting := issuance["status"]; waiting {
		t.Fatalf("nothing about an issuance has a waiting status: %v", issuance)
	}

	// The row that recorded it is already `issued`, and no `requested` row exists.
	var (
		issued    int
		requested int
	)
	if err := h.pool.QueryRow(context.Background(),
		`SELECT count(*) FILTER (WHERE status = 'issued'),
		        count(*) FILTER (WHERE status = 'requested')
		   FROM award_request WHERE account_id = $1`, account,
	).Scan(&issued, &requested); err != nil {
		t.Fatalf("reading the award request rows: %v", err)
	}
	if issued != 1 || requested != 0 {
		t.Fatalf("one issued row and no waiting one; got issued=%d requested=%d", issued, requested)
	}

	// The administration surface does not exist. A reviewer's token, holding every scope the
	// platform has, still gets "no route".
	admin := uuid.New()
	for _, scope := range []string{"awards.manage", "activity.review", "audit.read"} {
		h.core.grant(admin, scope)
	}
	adminToken := h.token(t, admin, session.AudienceAdmin)
	for _, route := range []struct{ method, path string }{
		{"GET", "/v1/admin/award-requests"},
		{"POST", "/v1/admin/award-requests/" + uuid.NewString() + "/approve"},
		{"POST", "/v1/admin/award-requests/" + uuid.NewString() + "/issue"},
		{"POST", "/v1/admin/award-requests/" + uuid.NewString() + "/reject"},
	} {
		status, _ := h.do(t, route.method, route.path, adminToken, nil)
		if status != http.StatusNotFound && status != http.StatusMethodNotAllowed {
			t.Fatalf("%s %s is served (%d); awards are issued without a gate (ADR-0036)",
				route.method, route.path, status)
		}
	}
}

func TestASatisfiedAwardIsIssuedWithACertificateThatExpires(t *testing.T) {
	h := newHarness(t)
	account := uuid.New()
	h.core.verify(account, "EA7KLK")
	place := h.newPlace(t)
	definition := h.define(t, place.ProgrammeID, "explorer-3", explorerRules)
	h.logAnActivation(t, account, place, 2)
	token := h.token(t, account, session.AudienceParticipant)
	awardID := definition["id"].(string)

	status, issuance := h.do(t, "POST", "/v1/awards/"+awardID+"/requests", token, map[string]any{})
	if status != http.StatusCreated {
		t.Fatalf("requesting a met award: %d %v", status, issuance)
	}

	// The certificate was written to the object store, not to a row.
	h.store.mu.Lock()
	objects := len(h.store.objects)
	h.store.mu.Unlock()
	if objects != 1 {
		t.Errorf("%d objects written, want the certificate", objects)
	}

	// The event a consumer would notify on.
	var events int
	if err := h.pool.QueryRow(context.Background(),
		"SELECT count(*) FROM ops.outbox_event WHERE type = 'activity.award.issued.v1'").Scan(&events); err != nil {
		t.Fatalf("counting events: %v", err)
	}
	if events != 1 {
		t.Errorf("%d issued events, want 1", events)
	}

	// Second request: already held.
	status, body := h.do(t, "POST", "/v1/awards/"+awardID+"/requests", token, map[string]any{})
	if status != http.StatusConflict {
		t.Fatalf("requesting twice: %d %v, want 409", status, body)
	}

	// The download URL exists for the owner, carries an expiry, and is not a bare key.
	status, artifact := h.do(t, "GET", "/v1/awards/mine/"+issuance["id"].(string), token, nil)
	if status != http.StatusOK {
		t.Fatalf("reading the certificate: %d %v", status, artifact)
	}
	url, _ := artifact["url"].(string)
	if url == "" {
		t.Fatalf("no URL in %v", artifact)
	}
	if expires, ok := artifact["expiresAt"].(string); !ok || expires == "" {
		t.Errorf("the URL carries no expiry: %v", artifact)
	}

	// Somebody else's issuance is not found — the account filter, not a hidden URL.
	stranger := h.token(t, uuid.New(), session.AudienceParticipant)
	status, body = h.do(t, "GET", "/v1/awards/mine/"+issuance["id"].(string), stranger, nil)
	if status != http.StatusNotFound {
		t.Errorf("a stranger read the certificate: %d %v, want 404", status, body)
	}
}

func TestAnAdministratorWithoutTheScopeCannotDefineAnAward(t *testing.T) {
	h := newHarness(t)
	place := h.newPlace(t)
	admin := uuid.New() // an administrator token, no grant
	token := h.token(t, admin, session.AudienceAdmin)

	status, body := h.do(t, "POST", "/v1/admin/awards", token, map[string]any{
		"programmeId": place.ProgrammeID,
		"code":        "smuggled",
		"name":        "Smuggled",
		"rules":       json.RawMessage(explorerRules),
	})
	if status != http.StatusForbidden {
		t.Fatalf("an unprivileged administrator: %d %v, want 403", status, body)
	}
}

func TestADefinitionWithAnUnknownRuleIsRefusedAtWriteTime(t *testing.T) {
	h := newHarness(t)
	place := h.newPlace(t)
	admin := uuid.New()
	h.core.grant(admin, "awards.manage")
	token := h.token(t, admin, session.AudienceAdmin)

	status, body := h.do(t, "POST", "/v1/admin/awards", token, map[string]any{
		"programmeId": place.ProgrammeID,
		"code":        "typo",
		"name":        "Typo",
		"rules":       json.RawMessage(`{"type":"at_least","count":5,"of":{"type":"distinct_entenities"}}`),
	})
	if status != http.StatusBadRequest {
		t.Fatalf("a misspelled metric: %d %v, want 400", status, body)
	}
}
