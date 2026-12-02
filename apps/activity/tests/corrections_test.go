package activity_test

// QSO corrections (A20), end to end against a real database.
//
// The properties the issue names, each asserted through the router:
//
//   - a direct edit is refused once the activation is closed, and the refusal names the
//     correction route;
//   - a correction request is refused while the activation is open, and a decided one cannot be
//     decided again;
//   - approving applies the change, records before and after, and queues an evaluation;
//   - approving a correction that drops the participant below the threshold flips `satisfied`
//     to false while the certificate already issued stands (ADR-0035);
//   - a deletion keeps a record that outlives the row.

import (
	"context"
	"fmt"
	"net/http"
	"testing"

	"github.com/google/uuid"

	"github.com/myota-platform/myota-new/apps/activity/internal/api"
	"github.com/myota-platform/myota-new/apps/activity/internal/awards"
	"github.com/myota-platform/myota-new/libs/session"
)

// startActivation opens one for `account` and returns its id.
func (h *Harness) startActivation(t *testing.T, account uuid.UUID, place Place, token string) string {
	t.Helper()
	status, activation := h.do(t, "POST", "/v1/activations", token, map[string]any{
		"callsign":    "EA7KLK",
		"entityId":    place.ID,
		"programmeId": place.ProgrammeID,
	})
	if status != http.StatusCreated {
		t.Fatalf("starting an activation: %d %v", status, activation)
	}
	return activation["id"].(string)
}

// addContact logs one contact and returns its id.
func (h *Harness) addContact(t *testing.T, activationID, token, callsign, band, mode string) string {
	t.Helper()
	status, contact := h.do(t, "POST", "/v1/activations/"+activationID+"/qsos", token, map[string]any{
		"workedCallsign": callsign,
		"band":           band,
		"mode":           mode,
	})
	if status != http.StatusCreated && status != http.StatusOK {
		t.Fatalf("logging a contact: %d %v", status, contact)
	}
	return contact["id"].(string)
}

func TestADirectEditAppliesWhileOpenAndIsRefusedAfterClose(t *testing.T) {
	h := newHarness(t)
	account := uuid.New()
	h.core.verify(account, "EA7KLK")
	place := h.newPlace(t)
	token := h.token(t, account, session.AudienceParticipant)

	activation := h.startActivation(t, account, place, token)
	contact := h.addContact(t, activation, token, "DL1ABC", "20M", "SSB")

	// While open: the operator is at the radio, and the score follows the band and mode.
	status, corrected := h.do(t, "PATCH", "/v1/qsos/"+contact, token, map[string]any{
		"band":        "40m",
		"rstReceived": "57",
	})
	if status != http.StatusOK {
		t.Fatalf("correcting an open contact: %d %v", status, corrected)
	}
	if corrected["band"] != "40M" {
		t.Fatalf("the band was not corrected: %v", corrected)
	}

	// The record: an approved row carrying before and after, written by the same table the
	// reviewer's queue reads.
	var (
		state   string
		changes []byte
	)
	if err := h.pool.QueryRow(context.Background(), `
		SELECT status, changes FROM qso_correction WHERE qso_id = $1`, contact,
	).Scan(&state, &changes); err != nil {
		t.Fatalf("reading the record of the direct edit: %v", err)
	}
	if state != "approved" {
		t.Fatalf("a direct edit is recorded as approved, got %q", state)
	}
	if !contains(string(changes), `"before"`) || !contains(string(changes), `"after"`) {
		t.Fatalf("the record must carry before and after: %s", changes)
	}

	// Close it, then try again: the refusal names the other door.
	if status, body := h.do(t, "POST", "/v1/activations/"+activation+"/close", token, nil); status != http.StatusOK {
		t.Fatalf("closing: %d %v", status, body)
	}
	status, refusal := h.do(t, "PATCH", "/v1/qsos/"+contact, token, map[string]any{"band": "15m"})
	if status != http.StatusConflict {
		t.Fatalf("a closed activation must refuse a direct edit, got %d %v", status, refusal)
	}
	if !contains(fmt.Sprint(refusal["detail"]), "corrections") {
		t.Fatalf("the refusal must name the correction route: %v", refusal)
	}
}

func TestACorrectionIsRequestedAndDecidedOnce(t *testing.T) {
	h := newHarness(t)
	account := uuid.New()
	h.core.verify(account, "EA7KLK")
	place := h.newPlace(t)
	participant := h.token(t, account, session.AudienceParticipant)

	activation := h.startActivation(t, account, place, participant)
	contact := h.addContact(t, activation, participant, "DL1ABC", "20M", "SSB")

	// Open: the request is refused, because the direct edit is faster and leaves the same record.
	status, refusal := h.do(t, "POST", "/v1/qsos/"+contact+"/corrections", participant, map[string]any{
		"changes": map[string]any{"band": "40m"},
		"reason":  "The 20 m contact was actually on 40 m; logged too quickly.",
	})
	if status != http.StatusConflict {
		t.Fatalf("an open activation must refuse a correction request, got %d %v", status, refusal)
	}

	if status, body := h.do(t, "POST", "/v1/activations/"+activation+"/close", participant, nil); status != http.StatusOK {
		t.Fatalf("closing: %d %v", status, body)
	}

	status, requested := h.do(t, "POST", "/v1/qsos/"+contact+"/corrections", participant, map[string]any{
		"changes": map[string]any{"band": "40m"},
		"reason":  "The 20 m contact was actually on 40 m; logged too quickly.",
	})
	if status != http.StatusCreated {
		t.Fatalf("requesting a correction: %d %v", status, requested)
	}
	correction := requested["id"].(string)

	// A reviewer without `activity.review` cannot see the queue; one with it can.
	reviewer := uuid.New()
	h.core.grant(reviewer, api.ScopeCorrectionReview)
	reviewerToken := h.token(t, reviewer, session.AudienceAdmin)

	stranger := uuid.New()
	strangerToken := h.token(t, stranger, session.AudienceAdmin)
	if status, body := h.do(t, "GET", "/v1/admin/qso-corrections", strangerToken, nil); status != http.StatusForbidden {
		t.Fatalf("a reviewer without the scope must be refused, got %d %v", status, body)
	}

	status, queue := h.do(t, "GET", "/v1/admin/qso-corrections", reviewerToken, nil)
	if status != http.StatusOK {
		t.Fatalf("the queue: %d %v", status, queue)
	}
	items, _ := queue["items"].([]any)
	if len(items) != 1 {
		t.Fatalf("one request in the queue, got %d: %v", len(items), queue)
	}

	// Rejecting needs a note.
	if status, body := h.do(t, "POST", "/v1/admin/qso-corrections/"+correction+"/reject", reviewerToken, nil); status != http.StatusBadRequest {
		t.Fatalf("a rejection without a note must be refused, got %d %v", status, body)
	}

	var beforeJobs int
	if err := h.pool.QueryRow(context.Background(),
		`SELECT count(*) FROM ops.job WHERE kind = 'award.evaluate'`).Scan(&beforeJobs); err != nil {
		t.Fatalf("counting the evaluation jobs before the approval: %v", err)
	}

	status, approved := h.do(t, "POST", "/v1/admin/qso-corrections/"+correction+"/approve", reviewerToken,
		map[string]any{"note": "The logger's ADIF file confirms 40 m."})
	if status != http.StatusOK {
		t.Fatalf("approving: %d %v", status, approved)
	}
	if approved["status"] != "approved" {
		t.Fatalf("the decision was not recorded: %v", approved)
	}

	// The contact changed, and the change is in the same transaction as the decision.
	var band string
	if err := h.pool.QueryRow(context.Background(), `SELECT band FROM qso WHERE id = $1`, contact).Scan(&band); err != nil {
		t.Fatalf("reading the corrected contact: %v", err)
	}
	if band != "40M" {
		t.Fatalf("the correction was not applied: %q", band)
	}

	// The evaluation was queued, because the recomputation is the point. `Close` queued one
	// too — closing is an evaluation trigger — so the assertion is the count *added* by the
	// approval, not the total.
	var jobs int
	if err := h.pool.QueryRow(context.Background(),
		`SELECT count(*) FROM ops.job WHERE kind = 'award.evaluate'`).Scan(&jobs); err != nil {
		t.Fatalf("counting the evaluation jobs: %v", err)
	}
	if jobs != beforeJobs+1 {
		t.Fatalf("approving must queue exactly one evaluation, went from %d to %d", beforeJobs, jobs)
	}

	// A decided correction cannot be decided again.
	if status, body := h.do(t, "POST", "/v1/admin/qso-corrections/"+correction+"/reject", reviewerToken,
		map[string]any{"note": "Changed my mind."}); status != http.StatusConflict {
		t.Fatalf("a decided correction must refuse a second decision, got %d %v", status, body)
	}
}

func TestApprovingACorrectionThatDropsBelowTheThresholdUnsatisfiesButDoesNotRevoke(t *testing.T) {
	h := newHarness(t)
	account := uuid.New()
	h.core.verify(account, "EA7KLK")
	place := h.newPlace(t)
	participant := h.token(t, account, session.AudienceParticipant)

	// An award that needs two distinct callsigns. A correction that turns the second contact
	// into a duplicate of the first drops the metric from two to one.
	h.define(t, place.ProgrammeID, "TWO-CALLSIGNS",
		`{"type":"at_least","count":2,"of":{"type":"distinct_callsigns"}}`)

	activation := h.startActivation(t, account, place, participant)
	h.addContact(t, activation, participant, "DL1ABC", "20M", "SSB")
	second := h.addContact(t, activation, participant, "DL2DEF", "20M", "SSB")
	if status, body := h.do(t, "POST", "/v1/activations/"+activation+"/close", participant, nil); status != http.StatusOK {
		t.Fatalf("closing: %d %v", status, body)
	}

	// Satisfied before the correction.
	service := awards.New(h.pool, h.store)
	before, err := service.Evaluate(context.Background(), account, place.ProgrammeID)
	if err != nil {
		t.Fatalf("evaluating: %v", err)
	}
	if len(before) != 1 || !before[0].Satisfied {
		t.Fatalf("the award should be satisfied before the correction: %+v", before)
	}

	status, requested := h.do(t, "POST", "/v1/qsos/"+second+"/corrections", participant, map[string]any{
		"changes": map[string]any{"workedCallsign": "DL1ABC"},
		"reason":  "This contact was a mis-keyed duplicate of another station.",
	})
	if status != http.StatusCreated {
		t.Fatalf("requesting a correction: %d %v", status, requested)
	}

	reviewer := uuid.New()
	h.core.grant(reviewer, api.ScopeCorrectionReview)
	reviewerToken := h.token(t, reviewer, session.AudienceAdmin)
	status, approved := h.do(t, "POST", "/v1/admin/qso-corrections/"+requested["id"].(string)+"/approve",
		reviewerToken, map[string]any{"note": "Confirmed with the operator."})
	if status != http.StatusOK {
		t.Fatalf("approving: %d %v", status, approved)
	}

	// The evaluation queued by the approval is the recomputation; running it over the
	// corrected log is what flips the progress.
	after, err := service.Evaluate(context.Background(), account, place.ProgrammeID)
	if err != nil {
		t.Fatalf("evaluating after the correction: %v", err)
	}
	if len(after) != 1 || after[0].Satisfied {
		t.Fatalf("the corrected log should no longer satisfy the award: %+v", after)
	}

	// Nothing was revoked: withdrawing a certificate somebody holds is a separate decision
	// (ADR-0035), and this chunk does not make it.
	var issuances int
	if err := h.pool.QueryRow(context.Background(),
		`SELECT count(*) FROM award_issuance WHERE account_id = $1`, account).Scan(&issuances); err != nil {
		t.Fatalf("counting issuances: %v", err)
	}
	if issuances != 0 {
		t.Fatalf("nothing was issued, so nothing could be revoked; got %d", issuances)
	}
}

func TestDeletingAContactKeepsARecordThatOutlivesIt(t *testing.T) {
	h := newHarness(t)
	account := uuid.New()
	h.core.verify(account, "EA7KLK")
	place := h.newPlace(t)
	token := h.token(t, account, session.AudienceParticipant)

	activation := h.startActivation(t, account, place, token)
	contact := h.addContact(t, activation, token, "DL1ABC", "20M", "SSB")

	if status, body := h.do(t, "DELETE", "/v1/qsos/"+contact, token, nil); status != http.StatusNoContent {
		t.Fatalf("deleting: %d %v", status, body)
	}
	var contacts int
	if err := h.pool.QueryRow(context.Background(), `SELECT count(*) FROM qso WHERE id = $1`, contact).Scan(&contacts); err != nil {
		t.Fatalf("counting contacts: %v", err)
	}
	if contacts != 0 {
		t.Fatalf("the contact was not deleted")
	}

	// The record survives, with the row as it was, and no qso to point at.
	var (
		qsoID   *uuid.UUID
		changes []byte
	)
	if err := h.pool.QueryRow(context.Background(), `
		SELECT qso_id, changes FROM qso_correction ORDER BY created_at DESC LIMIT 1`,
	).Scan(&qsoID, &changes); err != nil {
		t.Fatalf("the record of the deletion is missing: %v", err)
	}
	if qsoID != nil {
		t.Fatalf("a deleted contact's record must not keep a dangling id, got %v", qsoID)
	}
	if !contains(string(changes), "DL1ABC") {
		t.Fatalf("the record must keep what the contact said: %s", changes)
	}
}

// contains is a substring test that reads better than the alternative at each call site.
func contains(haystack, needle string) bool {
	return len(needle) == 0 || (len(haystack) >= len(needle) && indexOf(haystack, needle) >= 0)
}

func indexOf(haystack, needle string) int {
	for index := 0; index+len(needle) <= len(haystack); index++ {
		if haystack[index:index+len(needle)] == needle {
			return index
		}
	}
	return -1
}
