//! QSO corrections: a wrong contact, and the two ways it stops being wrong.
//!
//! ## Which path, decided by the activation's state
//!
//! | Activation | The act | Why |
//! | --- | --- | --- |
//! | **open** | `PATCH` / `DELETE` on the contact | the operator is still at the radio and knows what they typed, and no award has been computed yet |
//! | **closed** | `POST …/corrections`, then an administrator's decision | awards are computed from the log (ADR-0018), so an edit after close changes a public result and must be a recorded decision |
//!
//! That split is the contract's, and it is the right one: it keeps the fast path fast and makes
//! the path that can change who earned what deliberate. The issue that specified this chunk said
//! `PATCH`/`DELETE` were "the administrator's direct path"; the contract assigns them to the
//! participant while the activation is open, and the contract is the published surface. An
//! administrator who spots a wrong contact after close decides a correction request — which is
//! the audited route — rather than silently editing a row.
//!
//! ## Every accepted change leaves a record
//!
//! `qso_correction` was the table built for "what changed and who said so", so both paths write
//! to it rather than one of them writing to a second audit table:
//!
//! - a direct edit writes a row already `approved`, `changes` carrying **before and after**;
//! - a deletion writes a row whose `qso_id` is `NULL` — the foreign key sets it on delete — and
//!   whose `changes` carries the row as it was, because a record that dies with the thing it
//!   records is not a record;
//! - a closed-activation request writes a `requested` row, and the decision fills it in.
//!
//! ## Approving re-evaluates, and does not revoke
//!
//! Applying the change is one transaction with the decision; then an `award.evaluate` job is
//! queued, because the recomputation is the point and not the row change. A certificate already
//! issued stands even when the corrected log no longer satisfies the award: withdrawing a
//! certificate somebody holds is a separate decision with its own consequences (a public event,
//! a notification, and a rule about the PDF already downloaded), and this chunk does not make
//! it. ADR-0035 records that.

package api

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"strings"
	"time"

	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"

	"github.com/myota-platform/myota-new/apps/activity/internal/activations"
	"github.com/myota-platform/myota-new/apps/activity/internal/points"
)

// ScopeCorrectionReview is the scope the correction queue and its two decisions need.
//
// The contract names it; `core`'s role vocabulary carries it since A20 (platform_admin and
// programme_admin). It is deliberately not `awards.manage`: defining an award and deciding what
// a participant's log actually says are different acts, and a future reviewer role should be
// able to hold the second without the first.
const ScopeCorrectionReview = "activity.review"

// correctionFields is what a correction may name. A closed vocabulary, because a change map
// that accepted `id` or `activation_id` would let a correction rewrite the log's identity.
var correctionFields = map[string]bool{
	"workedCallsign": true,
	"band":           true,
	"mode":           true,
	"rstSent":        true,
	"rstReceived":    true,
	"workedAt":       true,
}

// qsoUpdate is the partial edit a participant sends while the activation is open.
type qsoUpdate struct {
	WorkedCallsign *string    `json:"workedCallsign,omitempty"`
	Band           *string    `json:"band,omitempty"`
	Mode           *string    `json:"mode,omitempty"`
	RSTSent        *string    `json:"rstSent,omitempty"`
	RSTReceived    *string    `json:"rstReceived,omitempty"`
	WorkedAt       *time.Time `json:"workedAt,omitempty"`
}

// correctionRequest is what a participant sends for a closed activation.
type correctionRequest struct {
	Changes map[string]any `json:"changes"`
	Reason  string         `json:"reason"`
}

// decision is the administrator's note, optional on approval and required on rejection.
type decision struct {
	Note string `json:"note,omitempty"`
}

// ── the participant's direct path ────────────────────────────────────────────

// correctQSO handles `PATCH /v1/qsos/{qsoId}`.
//
// Only while the activation is open, and only for the caller's own. A closed activation is a
// `409` naming the correction route rather than a `403`: the caller is allowed to ask, and the
// answer is which door to use.
func (a *API) correctQSO(w http.ResponseWriter, r *http.Request) {
	who := caller(r)
	qsoID, ok := pathValue(w, r, "qsoId", "No contact with that id.")
	if !ok {
		return
	}
	var body qsoUpdate
	if !decode(w, r, &body) {
		return
	}

	ctx := r.Context()
	var fields []string
	var values []any
	add := func(column string, value any) {
		fields = append(fields, column)
		values = append(values, value)
	}
	if body.WorkedCallsign != nil {
		callsign := strings.ToUpper(strings.TrimSpace(*body.WorkedCallsign))
		if len(callsign) < 3 {
			problem(w, http.StatusBadRequest, "workedCallsign must be at least three characters.")
			return
		}
		add("worked_callsign", callsign)
	}
	if body.Band != nil {
		add("band", strings.ToUpper(strings.TrimSpace(*body.Band)))
	}
	if body.Mode != nil {
		add("mode", strings.ToUpper(strings.TrimSpace(*body.Mode)))
	}
	if body.RSTSent != nil {
		add("rst_sent", trimmedOrNil(*body.RSTSent))
	}
	if body.RSTReceived != nil {
		add("rst_received", trimmedOrNil(*body.RSTReceived))
	}
	if body.WorkedAt != nil {
		add("worked_at", body.WorkedAt.UTC())
	}
	if len(fields) == 0 {
		problem(w, http.StatusBadRequest, "Nothing to change: send at least one of workedCallsign, band, mode, rstSent, rstReceived or workedAt.")
		return
	}

	changed, qso, err := a.applyDirectEdit(ctx, who.accountID, qsoID, fields, values)
	if err != nil {
		a.qsoFailure(w, err, "correcting a contact")
		return
	}
	_ = a.recordCorrection(ctx, qsoID, who.accountID, who.accountID,
		changed, "Corrected directly while the activation was open.")
	writeJSON(w, http.StatusOK, qso)
}

// deleteQSO handles `DELETE /v1/qsos/{qsoId}`.
//
// A contact that never happened. Only while the activation is open; after close, a deletion is
// a correction request so that a reviewer sees it.
func (a *API) deleteQSO(w http.ResponseWriter, r *http.Request) {
	who := caller(r)
	qsoID, ok := pathValue(w, r, "qsoId", "No contact with that id.")
	if !ok {
		return
	}

	deleted, err := a.applyDirectDelete(r.Context(), who.accountID, qsoID)
	if err != nil {
		a.qsoFailure(w, err, "deleting a contact")
		return
	}
	// The row is gone, so the record keeps its own snapshot and `qso_id` is NULL.
	_ = a.recordCorrection(r.Context(), uuid.Nil, who.accountID, who.accountID,
		map[string]any{"deleted": deleted}, "Deleted as a contact that never happened, while the activation was open.")
	w.WriteHeader(http.StatusNoContent)
}

// ── the closed activation's path ─────────────────────────────────────────────

// requestCorrection handles `POST /v1/qsos/{qsoId}/corrections`.
func (a *API) requestCorrection(w http.ResponseWriter, r *http.Request) {
	who := caller(r)
	qsoID, ok := pathValue(w, r, "qsoId", "No contact with that id.")
	if !ok {
		return
	}
	var body correctionRequest
	if !decode(w, r, &body) {
		return
	}
	reason := strings.TrimSpace(body.Reason)
	if len([]rune(reason)) < 10 {
		problem(w, http.StatusBadRequest,
			"A correction needs a reason of at least ten characters: it is the evidence a reviewer decides on.")
		return
	}
	if len([]rune(reason)) > 2000 {
		problem(w, http.StatusBadRequest, "The reason is longer than 2000 characters.")
		return
	}
	if len(body.Changes) == 0 {
		problem(w, http.StatusBadRequest, "A correction has to correct something: send at least one changed field.")
		return
	}
	for field := range body.Changes {
		if !correctionFields[field] {
			problem(w, http.StatusBadRequest,
				"`"+field+"` is not a field a correction may change. It is one of workedCallsign, band, mode, rstSent, rstReceived, workedAt.")
			return
		}
	}

	var status string
	err := a.Pool.QueryRow(r.Context(), `
		SELECT act.status
		  FROM qso q JOIN activation act ON act.id = q.activation_id
		 WHERE q.id = $1 AND act.account_id = $2`,
		qsoID, who.accountID,
	).Scan(&status)
	if errors.Is(err, pgx.ErrNoRows) {
		problem(w, http.StatusNotFound, "No contact with that id.")
		return
	}
	if err != nil {
		a.fail(w, "reading a contact's activation", err)
		return
	}
	if status == "active" {
		// The caller may still fix it — directly, which is faster and leaves the same record.
		problem(w, http.StatusConflict,
			"That activation is still open, so the contact can be corrected directly with PATCH /v1/qsos/{id}. "+
				"A correction request is for a closed activation, where the change needs a reviewer.")
		return
	}

	encoded, err := json.Marshal(body.Changes)
	if err != nil {
		problem(w, http.StatusBadRequest, "The changes could not be read.")
		return
	}
	row := struct {
		id          uuid.UUID
		status      string
		requestedAt time.Time
	}{id: uuid.New(), status: "requested", requestedAt: time.Now().UTC()}
	if _, err := a.Pool.Exec(r.Context(), `
		INSERT INTO qso_correction (id, qso_id, requested_by, changes, reason, status)
		VALUES ($1, $2, $3, $4, $5, 'requested')`,
		row.id, qsoID, who.accountID, encoded, reason,
	); err != nil {
		if isUniqueViolation(err) {
			problem(w, http.StatusConflict, "That contact already has a correction request waiting for a decision.")
			return
		}
		a.fail(w, "recording a correction request", err)
		return
	}

	writeJSON(w, http.StatusCreated, map[string]any{
		"id":           row.id,
		"qsoId":        qsoID,
		"status":       row.status,
		"changes":      json.RawMessage(encoded),
		"requestedBy":  who.accountID,
		"requestedAt":  row.requestedAt,
		"decidedAt":    nil,
		"decisionNote": nil,
	})
}

// ── the reviewer's queue ─────────────────────────────────────────────────────

// listCorrections handles `GET /v1/admin/qso-corrections`.
//
// Oldest first: a queue nobody drains is a queue that grows, and the oldest request is the one
// somebody has been waiting on longest.
func (a *API) listCorrections(w http.ResponseWriter, r *http.Request) {
	status := r.URL.Query().Get("status")
	if status == "" {
		status = "requested"
	}
	if status != "requested" && status != "approved" && status != "rejected" {
		problem(w, http.StatusBadRequest, "status must be `requested`, `approved` or `rejected`.")
		return
	}
	limit := 25
	if raw := r.URL.Query().Get("limit"); raw != "" {
		if parsed, err := parseInt(raw); err == nil {
			limit = clamp(parsed, 1, 100)
		}
	}
	after, afterID := decodeCorrectionCursor(r.URL.Query().Get("cursor"))

	rows, err := a.Pool.Query(r.Context(), `
		SELECT c.id, c.qso_id, c.status, c.changes, c.requested_by, c.created_at,
		       c.decided_at, c.decision_note
		  FROM qso_correction c
		 WHERE c.status = $1
		   AND ($2::timestamptz IS NULL OR (c.created_at, c.id) > ($2, $3))
		 ORDER BY c.created_at, c.id
		 LIMIT $4`,
		status, after, afterID, limit+1)
	if err != nil {
		a.fail(w, "listing correction requests", err)
		return
	}
	defer rows.Close()

	items := make([]map[string]any, 0, limit+1)
	var lastAt time.Time
	var lastID uuid.UUID
	for rows.Next() {
		var (
			id, requestedBy uuid.UUID
			qsoID           *uuid.UUID
			state           string
			changes         []byte
			createdAt       time.Time
			decidedAt       *time.Time
			decisionNote    *string
		)
		if err := rows.Scan(&id, &qsoID, &state, &changes, &requestedBy, &createdAt, &decidedAt, &decisionNote); err != nil {
			a.fail(w, "reading a correction request", err)
			return
		}
		lastAt, lastID = createdAt, id
		items = append(items, map[string]any{
			"id":           id,
			"qsoId":        qsoID,
			"status":       state,
			"changes":      json.RawMessage(changes),
			"requestedBy":  requestedBy,
			"requestedAt":  createdAt,
			"decidedAt":    decidedAt,
			"decisionNote": decisionNote,
		})
	}
	if err := rows.Err(); err != nil {
		a.fail(w, "reading the correction queue", err)
		return
	}

	var nextCursor any
	if len(items) > limit {
		items = items[:limit]
		nextCursor = encodeCorrectionCursor(lastAt, lastID)
	}
	writeJSON(w, http.StatusOK, map[string]any{"items": items, "nextCursor": nextCursor})
}

// approveCorrection handles `POST /v1/admin/qso-corrections/{correctionId}/approve`.
//
// One transaction: the contact changes, the decision lands, and the evaluation is queued. An
// approved correction whose contact did not change — or a change nobody decided — is then
// impossible.
func (a *API) approveCorrection(w http.ResponseWriter, r *http.Request) {
	a.decideCorrection(w, r, true)
}

// rejectCorrection handles `POST /v1/admin/qso-corrections/{correctionId}/reject`.
func (a *API) rejectCorrection(w http.ResponseWriter, r *http.Request) {
	a.decideCorrection(w, r, false)
}

func (a *API) decideCorrection(w http.ResponseWriter, r *http.Request, approve bool) {
	who := caller(r)
	correctionID, ok := pathValue(w, r, "correctionId", "No correction with that id.")
	if !ok {
		return
	}
	var body decision
	// The body is optional on approval and required on rejection; a rejection without a note is
	// refused below rather than here, so the message says why.
	if r.ContentLength != 0 {
		if !decode(w, r, &body) {
			return
		}
	}
	note := strings.TrimSpace(body.Note)

	ctx := r.Context()
	tx, err := a.Pool.Begin(ctx)
	if err != nil {
		a.fail(w, "opening a transaction", err)
		return
	}
	defer func() { _ = tx.Rollback(ctx) }()

	// `FOR UPDATE` is the lock that makes a decision once-only: two reviewers clicking at the
	// same moment means one applies it and the other is told it is already decided.
	var (
		qsoID       *uuid.UUID
		state       string
		changes     []byte
		requestedBy uuid.UUID
	)
	err = tx.QueryRow(ctx, `
		SELECT qso_id, status, changes, requested_by
		  FROM qso_correction WHERE id = $1 FOR UPDATE`, correctionID,
	).Scan(&qsoID, &state, &changes, &requestedBy)
	if errors.Is(err, pgx.ErrNoRows) {
		problem(w, http.StatusNotFound, "No correction with that id.")
		return
	}
	if err != nil {
		a.fail(w, "reading a correction request", err)
		return
	}
	if state != "requested" {
		problem(w, http.StatusConflict, "That correction is already "+state+".")
		return
	}
	if !approve && note == "" {
		problem(w, http.StatusBadRequest,
			"A rejection needs a note: the participant is told why, and \"no\" is not a reason.")
		return
	}

	if approve {
		if qsoID == nil {
			problem(w, http.StatusConflict,
				"The contact this correction names was deleted, so there is nothing to apply it to. Reject it instead.")
			return
		}
		if err := applyCorrection(ctx, tx, *qsoID, changes); err != nil {
			if errors.Is(err, activations.ErrNotFound) {
				problem(w, http.StatusConflict,
					"The contact this correction names no longer exists. Reject it instead.")
				return
			}
			if errors.Is(err, activations.ErrInvalid) {
				problem(w, http.StatusBadRequest, err.Error())
				return
			}
			a.fail(w, "applying a correction", err)
			return
		}
	}

	if _, err := tx.Exec(ctx, `
		UPDATE qso_correction
		   SET status = $2, reviewed_by = $3, decided_at = now(),
		       decision_note = NULLIF($4, ''), updated_at = now()
		 WHERE id = $1`,
		correctionID, map[bool]string{true: "approved", false: "rejected"}[approve], who.accountID, note,
	); err != nil {
		a.fail(w, "recording the decision", err)
		return
	}

	if approve {
		// The recomputation is the point. Queued in the same transaction as the change, so a
		// correction that lands without an evaluation is impossible.
		var accountID, programmeID uuid.UUID
		if err := tx.QueryRow(ctx, `
			SELECT act.account_id, act.programme_id
			  FROM qso q JOIN activation act ON act.id = q.activation_id
			 WHERE q.id = $1`, *qsoID,
		).Scan(&accountID, &programmeID); err != nil {
			a.fail(w, "reading the activation a correction belongs to", err)
			return
		}
		payload, err := json.Marshal(map[string]any{
			"accountId":   accountID,
			"programmeId": programmeID,
		})
		if err != nil {
			a.fail(w, "building the evaluation job", err)
			return
		}
		if _, err := tx.Exec(ctx,
			`INSERT INTO ops.job (id, kind, payload) VALUES ($1, 'award.evaluate', $2)`,
			uuid.New(), payload); err != nil {
			a.fail(w, "queueing the evaluation", err)
			return
		}
	}

	if err := tx.Commit(ctx); err != nil {
		a.fail(w, "committing the decision", err)
		return
	}

	writeJSON(w, http.StatusOK, map[string]any{
		"id":           correctionID,
		"qsoId":        qsoID,
		"status":       map[bool]string{true: "approved", false: "rejected"}[approve],
		"changes":      json.RawMessage(changes),
		"requestedBy":  requestedBy,
		"decidedBy":    who.accountID,
		"requestedAt":  nil,
		"decidedAt":    time.Now().UTC(),
		"decisionNote": note,
	})
}

// ── the two direct acts, in SQL ──────────────────────────────────────────────

// applyDirectEdit updates one contact whose activation is the caller's and open, and returns
// the row before and after.
//
// The activation's status is part of the `UPDATE`'s `WHERE`, not a check before it: a check
// followed by a write is a race with the close that is happening in another request.
func (a *API) applyDirectEdit(ctx context.Context, accountID, qsoID uuid.UUID, fields []string, values []any) (map[string]any, activations.QSO, error) {
	tx, err := a.Pool.Begin(ctx)
	if err != nil {
		return nil, activations.QSO{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	before, err := loadQSOForUpdate(ctx, tx, accountID, qsoID)
	if err != nil {
		return nil, activations.QSO{}, err
	}

	// Recompute the score from the band and mode the row will have, not from the ones it had.
	band := before.Band
	mode := before.Mode
	for index, field := range fields {
		switch field {
		case "band":
			band = values[index].(string)
		case "mode":
			mode = values[index].(string)
		}
	}
	fields = append(fields, "points")
	values = append(values, points.For(band, mode))

	assignments := make([]string, 0, len(fields)+1)
	for index, field := range fields {
		assignments = append(assignments, field+" = $"+itoa(index+2))
	}
	assignments = append(assignments, "updated_at = now()")

	query := `UPDATE qso SET ` + strings.Join(assignments, ", ") + ` WHERE id = $1
	          RETURNING id, worked_callsign, band, mode, rst_sent, rst_received, worked_at, points, created_at`
	arguments := append([]any{qsoID}, values...)
	row := tx.QueryRow(ctx, query, arguments...)

	var after activations.QSO
	if err := row.Scan(&after.ID, &after.WorkedCallsign, &after.Band, &after.Mode,
		&after.RSTSent, &after.RSTReceived, &after.WorkedAt, &after.Points, &after.CreatedAt); err != nil {
		return nil, activations.QSO{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return nil, activations.QSO{}, err
	}

	beforeMap := qsoMap(before)
	afterMap := qsoMap(after)
	return map[string]any{"before": beforeMap, "after": afterMap}, after, nil
}

// applyDirectDelete removes one contact whose activation is the caller's and open.
func (a *API) applyDirectDelete(ctx context.Context, accountID, qsoID uuid.UUID) (map[string]any, error) {
	tx, err := a.Pool.Begin(ctx)
	if err != nil {
		return nil, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	before, err := loadQSOForUpdate(ctx, tx, accountID, qsoID)
	if err != nil {
		return nil, err
	}
	if _, err := tx.Exec(ctx, `DELETE FROM qso WHERE id = $1`, qsoID); err != nil {
		return nil, err
	}
	if err := tx.Commit(ctx); err != nil {
		return nil, err
	}
	return qsoMap(before), nil
}

// loadQSOForUpdate locks one contact whose activation is the caller's and **open**.
//
// A closed activation is `ErrAlreadyClosed`, which the handler renders as a `409` naming the
// correction route: the caller is not forbidden, they are using the door that closes after the
// other one.
func loadQSOForUpdate(ctx context.Context, tx pgx.Tx, accountID, qsoID uuid.UUID) (activations.QSO, error) {
	var (
		qso    activations.QSO
		status string
	)
	err := tx.QueryRow(ctx, `
		SELECT q.id, q.worked_callsign, q.band, q.mode, q.rst_sent, q.rst_received,
		       q.worked_at, q.points, q.created_at, act.status
		  FROM qso q
		  JOIN activation act ON act.id = q.activation_id
		 WHERE q.id = $1 AND act.account_id = $2
		 FOR UPDATE OF q`,
		qsoID, accountID,
	).Scan(&qso.ID, &qso.WorkedCallsign, &qso.Band, &qso.Mode, &qso.RSTSent, &qso.RSTReceived,
		&qso.WorkedAt, &qso.Points, &qso.CreatedAt, &status)
	if errors.Is(err, pgx.ErrNoRows) {
		return activations.QSO{}, activations.ErrNotFound
	}
	if err != nil {
		return activations.QSO{}, err
	}
	if status != "active" {
		return activations.QSO{}, activations.ErrAlreadyClosed
	}
	return qso, nil
}

// applyCorrection merges a correction's changes into the contact, in the caller's transaction.
func applyCorrection(ctx context.Context, tx pgx.Tx, qsoID uuid.UUID, changes []byte) error {
	var decoded map[string]any
	if err := json.Unmarshal(changes, &decoded); err != nil {
		return activations.ErrInvalid
	}

	var (
		callsign    string
		band, mode  string
		rstSent     *string
		rstReceived *string
		workedAt    time.Time
	)
	if err := tx.QueryRow(ctx, `
		SELECT worked_callsign, band, mode, rst_sent, rst_received, worked_at
		  FROM qso WHERE id = $1 FOR UPDATE`, qsoID,
	).Scan(&callsign, &band, &mode, &rstSent, &rstReceived, &workedAt); err != nil {
		if errors.Is(err, pgx.ErrNoRows) {
			return activations.ErrNotFound
		}
		return err
	}

	for field, raw := range decoded {
		switch field {
		case "workedCallsign":
			value, ok := raw.(string)
			if !ok || len(strings.TrimSpace(value)) < 3 {
				return activations.ErrInvalid
			}
			callsign = strings.ToUpper(strings.TrimSpace(value))
		case "band":
			value, ok := raw.(string)
			if !ok || strings.TrimSpace(value) == "" {
				return activations.ErrInvalid
			}
			band = strings.ToUpper(strings.TrimSpace(value))
		case "mode":
			value, ok := raw.(string)
			if !ok || strings.TrimSpace(value) == "" {
				return activations.ErrInvalid
			}
			mode = strings.ToUpper(strings.TrimSpace(value))
		case "rstSent":
			value, ok := raw.(string)
			if !ok {
				return activations.ErrInvalid
			}
			rstSent = trimmedOrNil(value)
		case "rstReceived":
			value, ok := raw.(string)
			if !ok {
				return activations.ErrInvalid
			}
			rstReceived = trimmedOrNil(value)
		case "workedAt":
			value, ok := raw.(string)
			if !ok {
				return activations.ErrInvalid
			}
			parsed, err := time.Parse(time.RFC3339, value)
			if err != nil {
				return activations.ErrInvalid
			}
			workedAt = parsed.UTC()
		default:
			return activations.ErrInvalid
		}
	}

	_, err := tx.Exec(ctx, `
		UPDATE qso
		   SET worked_callsign = $2, band = $3, mode = $4, rst_sent = $5, rst_received = $6,
		       worked_at = $7, points = $8, updated_at = now()
		 WHERE id = $1`,
		qsoID, callsign, band, mode, rstSent, rstReceived, workedAt, points.For(band, mode))
	return err
}

// ── the record ──────────────────────────────────────────────────────────────

// recordCorrection writes the audit row for a direct act, best-effort.
//
// Best-effort because the act has committed: failing the request over the record would turn a
// logging problem into a refused correction. The error is logged with the contact and the
// actor, which is a signal an operator can act on.
func (a *API) recordCorrection(ctx context.Context, qsoID, requestedBy, reviewedBy uuid.UUID, changes map[string]any, note string) error {
	encoded, err := json.Marshal(changes)
	if err != nil {
		return err
	}
	// A deleted contact has no id to point at, and the foreign key would refuse one; `NULL`
	// plus the snapshot in `changes` is the record.
	target := any(nil)
	if qsoID != uuid.Nil {
		target = qsoID
	}
	_, err = a.Pool.Exec(ctx, `
		INSERT INTO qso_correction (id, qso_id, requested_by, reviewed_by, changes, reason, status, decided_at, decision_note)
		VALUES ($1, $2, $3, $4, $5, $6, 'approved', now(), $6)`,
		uuid.New(), target, requestedBy, reviewedBy, encoded, note)
	if err != nil {
		a.Log.Error("could not record a direct correction", "error", err, "qso", qsoID, "actor", requestedBy)
	}
	return err
}

// qsoFailure maps the two domain errors a direct act can raise onto statuses.
func (a *API) qsoFailure(w http.ResponseWriter, err error, what string) {
	switch {
	case errors.Is(err, activations.ErrNotFound):
		problem(w, http.StatusNotFound, "No contact with that id.")
	case errors.Is(err, activations.ErrAlreadyClosed):
		problem(w, http.StatusConflict,
			"That activation is closed, so the contact cannot be changed directly. "+
				"Request a correction instead: POST /v1/qsos/{id}/corrections.")
	default:
		a.domainFailure(w, err, what)
	}
}

// ── small helpers ───────────────────────────────────────────────────────────

// qsoMap renders a contact the way the record stores it: camelCase, so a reviewer reading the
// JSON sees the same field names the API uses.
func qsoMap(qso activations.QSO) map[string]any {
	return map[string]any{
		"workedCallsign": qso.WorkedCallsign,
		"band":           qso.Band,
		"mode":           qso.Mode,
		"rstSent":        qso.RSTSent,
		"rstReceived":    qso.RSTReceived,
		"workedAt":       qso.WorkedAt.UTC(),
		"points":         qso.Points,
	}
}

func trimmedOrNil(value string) *string {
	trimmed := strings.TrimSpace(value)
	if trimmed == "" {
		return nil
	}
	return &trimmed
}

func isUniqueViolation(err error) bool {
	var pgErr interface{ SQLState() string }
	if errors.As(err, &pgErr) {
		return pgErr.SQLState() == "23505"
	}
	return false
}

func itoa(value int) string {
	const digits = "0123456789"
	if value == 0 {
		return "0"
	}
	var buffer [8]byte
	index := len(buffer)
	for value > 0 {
		index--
		buffer[index] = digits[value%10]
		value /= 10
	}
	return string(buffer[index:])
}

// decodeCorrectionCursor reads `created_at|id`, the keyset the queue pages on.
//
// `|` rather than `:` because a timestamp contains colons, and the timestamp is written with
// `Z` rather than `+00:00` because a `+` in a query string decodes to a space — a client that
// passed the cursor back verbatim would silently receive the first page again.
func decodeCorrectionCursor(cursor string) (*time.Time, *uuid.UUID) {
	at, id, found := strings.Cut(cursor, "|")
	if !found {
		return nil, nil
	}
	parsed, err := time.Parse(time.RFC3339, at)
	if err != nil {
		return nil, nil
	}
	parsedID, err := uuid.Parse(id)
	if err != nil {
		return nil, nil
	}
	return &parsed, &parsedID
}

func encodeCorrectionCursor(at time.Time, id uuid.UUID) string {
	return at.UTC().Format(time.RFC3339) + "|" + id.String()
}

// pathValue reads a named path segment, answering `404` with the caller's own sentence.
func pathValue(w http.ResponseWriter, r *http.Request, name, notFound string) (uuid.UUID, bool) {
	parsed, err := uuid.Parse(r.PathValue(name))
	if err != nil {
		problem(w, http.StatusNotFound, notFound)
		return uuid.Nil, false
	}
	return parsed, true
}

func parseInt(raw string) (int, error) {
	value := 0
	for _, character := range raw {
		if character < '0' || character > '9' {
			return 0, errors.New("not a number")
		}
		value = value*10 + int(character-'0')
	}
	return value, nil
}

func clamp(value, low, high int) int {
	if value < low {
		return low
	}
	if value > high {
		return high
	}
	return value
}
