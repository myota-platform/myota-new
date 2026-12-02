// Package api is the HTTP surface.
//
// Four routes, one audience, one rule: a caller reads and writes only its own activations.
// The token is verified here, not trusted from a header the gateway set — a service that
// relies on a proxy for its own authorisation is one deployment mistake from accepting
// anything (AGENTS §2).
//
// Every outcome is a problem document: the same shape `core` and `geodata` answer with, so a
// client has one error model rather than three.
package api

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"strconv"
	"strings"
	"time"

	"github.com/google/uuid"
	"github.com/jackc/pgx/v5/pgxpool"

	"github.com/myota-platform/myota-new/apps/activity/internal/activations"
	"github.com/myota-platform/myota-new/apps/activity/internal/awards"
	"github.com/myota-platform/myota-new/apps/activity/internal/upstream"
	"github.com/myota-platform/myota-new/libs/session"
)

// Core is what this service asks `core`: whether a callsign is verified, and whether an
// account may administer an award.
type Core interface {
	Verified(ctx context.Context, accountID uuid.UUID, callsign string) error
	Allows(ctx context.Context, accountID, sessionID uuid.UUID, scope string, programmeID uuid.UUID) error
}

// Awards is the award domain.
type Awards interface {
	CreateDefinition(ctx context.Context, programmeID uuid.UUID, code, name string, rules json.RawMessage) (awards.Definition, error)
	UpdateDefinition(ctx context.Context, id uuid.UUID, name, status *string, rules json.RawMessage) (awards.Definition, error)
	Definition(ctx context.Context, id uuid.UUID) (awards.Definition, error)
	Definitions(ctx context.Context, programmeID *uuid.UUID, includeInactive bool) ([]awards.Definition, error)
	Evaluate(ctx context.Context, accountID, programmeID uuid.UUID) ([]awards.Progress, error)
	Request(ctx context.Context, awardID, accountID uuid.UUID, note string) (awards.Issuance, awards.Progress, error)
	DownloadURL(ctx context.Context, accountID, issuanceID uuid.UUID) (string, time.Time, error)
	Issuances(ctx context.Context, accountID uuid.UUID) ([]map[string]any, error)
}

// API holds what the handlers need.
type API struct {
	Activations *activations.Service
	Core        Core
	Awards      Awards
	Verifier    *session.Verifier
	Log         *slog.Logger
	// Events is the outbox read side, for `/internal/events`. Nil in a test that does not
	// exercise the feed; a nil store answers 500 rather than panicking.
	Events EventLog
	// Pool is the database, for the correction handlers (A20).
	//
	// Those six routes read and write `qso`, `qso_correction` and `ops.job` inside
	// transactions whose *shape* is the rule — the decision and the change commit together, and
	// the activation's status is part of the UPDATE's WHERE rather than a check before it. A
	// domain service over the same tables would move the transactions away from the handlers
	// that have to prove them, which is why they live here.
	Pool *pgxpool.Pool
}

// Router builds the mux.
func (a *API) Router() http.Handler {
	mux := http.NewServeMux()
	mux.HandleFunc("GET /healthz", a.health)
	mux.HandleFunc("GET /readyz", a.health)
	// The same readiness under the path the gateway and the chart probe already use for
	// every other service.
	mux.HandleFunc("GET /internal/healthz", a.internalHealth)
	mux.HandleFunc("GET /internal/openapi.json", a.contract)
	// The event feed: the read side of this service's outbox, for a peer service.
	mux.HandleFunc("GET /internal/events", a.events)
	mux.HandleFunc("POST /internal/events/ack", a.ackEvents)
	mux.Handle("GET /v1/activations", a.participant(a.list))
	mux.Handle("POST /v1/activations", a.participant(a.start))
	mux.Handle("GET /v1/activations/{id}", a.participant(a.read))
	mux.Handle("POST /v1/activations/{id}/qsos", a.participant(a.addQSO))
	mux.Handle("POST /v1/activations/{id}/close", a.participant(a.close))

	// Awards. The participant surface reads and requests; the administrator surface defines.
	// Two patterns, not four. `GET /v1/awards/{id}/progress` and
	// `GET /v1/awards/mine/{issuanceId}` are ambiguous — `/v1/awards/mine/progress` matches
	// both — and Go's router refuses to guess. So one wildcard pattern dispatches on the
	// segment: `mine` is the caller's own list and certificates, anything else is an award id.
	mux.Handle("GET /v1/awards", a.participant(a.listAwards))
	mux.Handle("GET /v1/awards/{id}", a.participant(a.awardRoot))
	mux.Handle("GET /v1/awards/{id}/{sub}", a.participant(a.awardChild))
	mux.Handle("POST /v1/awards/{id}/requests", a.participant(a.requestAward))
	mux.Handle("GET /v1/admin/awards", a.admin(a.listDefinitions))
	mux.Handle("POST /v1/admin/awards", a.admin(a.createDefinition))
	mux.Handle("PATCH /v1/admin/awards/{id}", a.admin(a.updateDefinition))

	// QSO corrections (A20). The participant's two direct acts, while the activation is open;
	// the correction request for a closed one; and the reviewer's queue, which asks
	// `activity.review` rather than `awards.manage`.
	mux.Handle("PATCH /v1/qsos/{qsoId}", a.participant(a.correctQSO))
	mux.Handle("DELETE /v1/qsos/{qsoId}", a.participant(a.deleteQSO))
	mux.Handle("POST /v1/qsos/{qsoId}/corrections", a.participant(a.requestCorrection))
	mux.Handle("GET /v1/admin/qso-corrections", a.adminFor(ScopeCorrectionReview, a.listCorrections))
	mux.Handle("POST /v1/admin/qso-corrections/{correctionId}/approve",
		a.adminFor(ScopeCorrectionReview, a.approveCorrection))
	mux.Handle("POST /v1/admin/qso-corrections/{correctionId}/reject",
		a.adminFor(ScopeCorrectionReview, a.rejectCorrection))
	return mux
}

// The scope an award definition needs. It is `core`'s vocabulary; this service only asks.
const scopeAwardsManage = "awards.manage"

// identity is the caller, as this service needs them.
type identity struct {
	accountID uuid.UUID
	sessionID uuid.UUID
}

type identityKey struct{}

// participant verifies the bearer token and refuses anything that is not a participant
// session. An administrator token is refused rather than accepted-and-ignored: an admin has
// no activations of their own, and accepting one would put an administrator's account id in
// a participant's table.
func (a *API) participant(next http.HandlerFunc) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		value := r.Header.Get("authorization")
		token, ok := strings.CutPrefix(value, "Bearer ")
		if !ok || strings.TrimSpace(token) == "" {
			problem(w, http.StatusUnauthorized, "A participant session is required for this route.")
			return
		}
		verified, err := a.Verifier.Verify(r.Context(), strings.TrimSpace(token))
		if err != nil {
			// The verifier distinguishes "no key" from "bad token"; both refuse here, and
			// only the log says which.
			a.Log.Warn("refusing a token", "error", err)
			problem(w, http.StatusUnauthorized, "The session is not valid.")
			return
		}
		if verified.Audience != session.AudienceParticipant {
			problem(w, http.StatusForbidden, "This route requires a participant session.")
			return
		}
		accountID, err := uuid.Parse(verified.AccountID)
		if err != nil {
			problem(w, http.StatusUnauthorized, "The session is not valid.")
			return
		}
		sessionID, _ := uuid.Parse(verified.SessionID)

		ctx := context.WithValue(r.Context(), identityKey{}, identity{
			accountID: accountID, sessionID: sessionID,
		})
		next(w, r.WithContext(ctx))
	})
}

// admin verifies an administrator token and asks `core` whether the caller may administer
// awards for the programme the request names.
//
// The scope check is here rather than in the handler because every administrator route needs
// it, and a handler that forgets it is a handler that grants. `programmeId` comes from the
// body or the query; a route with neither asks the question without a programme, which the
// decision endpoint answers against unscoped grants only.
func (a *API) admin(next http.HandlerFunc) http.Handler {
	return a.adminFor(scopeAwardsManage, next)
}

// adminFor is `admin` for one scope. The award routes ask `awards.manage`; the correction
// queue asks `activity.review`, because deciding what a participant's log says and defining
// the award are different acts (ADR-0035).
func (a *API) adminFor(scope string, next http.HandlerFunc) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		value := r.Header.Get("authorization")
		token, ok := strings.CutPrefix(value, "Bearer ")
		if !ok || strings.TrimSpace(token) == "" {
			problem(w, http.StatusUnauthorized, "An administrator session is required for this route.")
			return
		}
		verified, err := a.Verifier.Verify(r.Context(), strings.TrimSpace(token))
		if err != nil {
			a.Log.Warn("refusing an administrator token", "error", err)
			problem(w, http.StatusUnauthorized, "The session is not valid.")
			return
		}
		if verified.Audience != session.AudienceAdmin {
			problem(w, http.StatusForbidden, "This route requires an administrator session.")
			return
		}
		accountID, err := uuid.Parse(verified.AccountID)
		if err != nil {
			problem(w, http.StatusUnauthorized, "The session is not valid.")
			return
		}
		sessionID, _ := uuid.Parse(verified.SessionID)

		programmeID := programmeFromRequest(r)
		if err := a.Core.Allows(r.Context(), accountID, sessionID, scope, programmeID); err != nil {
			if errors.Is(err, upstream.ErrNotAuthorized) {
				problem(w, http.StatusForbidden, "This route requires the "+scope+" scope.")
				return
			}
			a.fail(w, "asking core about an administrator scope", err)
			return
		}

		ctx := context.WithValue(r.Context(), identityKey{}, identity{
			accountID: accountID, sessionID: sessionID,
		})
		next(w, r.WithContext(ctx))
	})
}

// programmeFromRequest reads the programme a request is about, from the query or the body.
//
// The body is read and put back: a handler still needs to decode it, and an authorisation
// check that consumed the request would be a check that broke the route it guards.
func programmeFromRequest(r *http.Request) uuid.UUID {
	if raw := r.URL.Query().Get("programmeId"); raw != "" {
		if parsed, err := uuid.Parse(raw); err == nil {
			return parsed
		}
	}
	if r.Body == nil {
		return uuid.Nil
	}
	body, err := io.ReadAll(io.LimitReader(r.Body, 1<<20))
	if err != nil {
		return uuid.Nil
	}
	r.Body = io.NopCloser(bytes.NewReader(body))
	var probe struct {
		ProgrammeID uuid.UUID `json:"programmeId"`
	}
	if err := json.Unmarshal(body, &probe); err != nil {
		return uuid.Nil
	}
	return probe.ProgrammeID
}

func caller(r *http.Request) identity {
	value, _ := r.Context().Value(identityKey{}).(identity)
	return value
}

// ── handlers ────────────────────────────────────────────────────────────────

func (a *API) health(w http.ResponseWriter, _ *http.Request) {
	writeJSON(w, http.StatusOK, map[string]string{"status": "ok"})
}

// list answers the caller's own activations, newest first.
func (a *API) list(w http.ResponseWriter, r *http.Request) {
	who := caller(r)
	status := r.URL.Query().Get("status")
	switch status {
	case "", "active", "closed", "cancelled":
	default:
		problem(w, http.StatusBadRequest, "status is active, closed or cancelled.")
		return
	}
	limit := 25
	if raw := r.URL.Query().Get("limit"); raw != "" {
		if parsed, err := strconv.Atoi(raw); err == nil {
			limit = parsed
		}
	}

	activations, err := a.Activations.List(r.Context(), who.accountID, status, limit)
	if err != nil {
		a.domainFailure(w, err, "listing activations")
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"items": activations, "nextCursor": nil})
}

// startRequest is the contract's `ActivationCreate`.
type startRequest struct {
	Callsign    string     `json:"callsign"`
	EntityID    uuid.UUID  `json:"entityId"`
	ProgrammeID uuid.UUID  `json:"programmeId"`
	StartedAt   *time.Time `json:"startedAt"`
}

func (a *API) start(w http.ResponseWriter, r *http.Request) {
	who := caller(r)

	var body startRequest
	if !decode(w, r, &body) {
		return
	}
	if strings.TrimSpace(body.Callsign) == "" || body.EntityID == uuid.Nil || body.ProgrammeID == uuid.Nil {
		problem(w, http.StatusBadRequest, "callsign, entityId and programmeId are required.")
		return
	}

	// The callsign must be the caller's, and verified. Asked before the row is written, so a
	// refused start leaves nothing behind.
	if err := a.Core.Verified(r.Context(), who.accountID, body.Callsign); err != nil {
		if errors.Is(err, upstream.ErrCallsignNotVerified) {
			problem(w, http.StatusForbidden,
				"That callsign is not verified on this account, so an activation cannot be attributed to it.")
			return
		}
		a.fail(w, "asking core about a callsign", err)
		return
	}

	activation, err := a.Activations.Start(r.Context(), activations.StartRequest{
		AccountID:   who.accountID,
		Callsign:    body.Callsign,
		EntityID:    body.EntityID,
		ProgrammeID: body.ProgrammeID,
		StartedAt:   body.StartedAt,
	})
	if err != nil {
		a.domainFailure(w, err, "starting an activation")
		return
	}
	writeJSON(w, http.StatusCreated, activation)
}

// qsoRequest is the contract's `QsoCreate`.
type qsoRequest struct {
	ClientQsoID    string    `json:"clientQsoId"`
	WorkedCallsign string    `json:"workedCallsign"`
	Band           string    `json:"band"`
	Mode           string    `json:"mode"`
	RSTSent        *string   `json:"rstSent"`
	RSTReceived    *string   `json:"rstReceived"`
	WorkedAt       time.Time `json:"workedAt"`
}

func (a *API) addQSO(w http.ResponseWriter, r *http.Request) {
	who := caller(r)
	activationID, ok := pathID(w, r)
	if !ok {
		return
	}

	var body qsoRequest
	if !decode(w, r, &body) {
		return
	}
	if strings.TrimSpace(body.WorkedCallsign) == "" || strings.TrimSpace(body.Band) == "" ||
		strings.TrimSpace(body.Mode) == "" {
		problem(w, http.StatusBadRequest, "workedCallsign, band and mode are required.")
		return
	}

	qso, err := a.Activations.AddQSO(r.Context(), activations.QSORequest{
		AccountID:      who.accountID,
		ActivationID:   activationID,
		ClientQsoID:    body.ClientQsoID,
		WorkedCallsign: body.WorkedCallsign,
		Band:           body.Band,
		Mode:           body.Mode,
		RSTSent:        body.RSTSent,
		RSTReceived:    body.RSTReceived,
		WorkedAt:       body.WorkedAt,
	})
	if err != nil {
		a.domainFailure(w, err, "logging a contact")
		return
	}

	// 201 for the row this call created; 200 for the retry that found it already there. A
	// caller can tell a duplicate apart without comparing bodies, which is what makes the
	// idempotency visible rather than merely true.
	status := http.StatusOK
	if qso.Created {
		status = http.StatusCreated
	}
	writeJSON(w, status, qso)
}

// closeRequest is the contract's `ActivationClose`.
type closeRequest struct {
	EndedAt *time.Time `json:"endedAt"`
}

func (a *API) close(w http.ResponseWriter, r *http.Request) {
	who := caller(r)
	activationID, ok := pathID(w, r)
	if !ok {
		return
	}

	var body closeRequest
	// An empty body is a valid close: the contract makes `endedAt` optional.
	if r.ContentLength != 0 && !decode(w, r, &body) {
		return
	}

	activation, err := a.Activations.Close(r.Context(), who.accountID, activationID, body.EndedAt)
	if err != nil {
		a.domainFailure(w, err, "closing an activation")
		return
	}
	writeJSON(w, http.StatusOK, activation)
}

func (a *API) read(w http.ResponseWriter, r *http.Request) {
	who := caller(r)
	activationID, ok := pathID(w, r)
	if !ok {
		return
	}

	activation, log, err := a.Activations.Read(r.Context(), who.accountID, activationID)
	if err != nil {
		a.domainFailure(w, err, "reading an activation")
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"activation": activation, "qsos": log})
}

// ── awards ──────────────────────────────────────────────────────────────────

func (a *API) listAwards(w http.ResponseWriter, r *http.Request) {
	programme := programmeFromRequest(r)
	var filter *uuid.UUID
	if programme != uuid.Nil {
		filter = &programme
	}
	definitions, err := a.Awards.Definitions(r.Context(), filter, false)
	if err != nil {
		a.domainFailure(w, err, "listing awards")
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"items": definitions, "nextCursor": nil})
}

// awardRoot answers `/v1/awards/{id}`: either the caller's own certificates (`mine`) or one
// award's definition.
func (a *API) awardRoot(w http.ResponseWriter, r *http.Request) {
	if r.PathValue("id") == "mine" {
		a.myAwards(w, r)
		return
	}
	a.readAward(w, r)
}

// awardChild answers `/v1/awards/{id}/{sub}`: `mine/<issuanceId>` for a certificate URL, or
// `<awardId>/progress` for the stored evaluation.
func (a *API) awardChild(w http.ResponseWriter, r *http.Request) {
	if r.PathValue("id") == "mine" {
		a.myCertificate(w, r)
		return
	}
	if r.PathValue("sub") == "progress" {
		a.awardProgress(w, r)
		return
	}
	problem(w, http.StatusNotFound, "No such award route.")
}

func (a *API) readAward(w http.ResponseWriter, r *http.Request) {
	id, ok := pathID(w, r)
	if !ok {
		return
	}
	definition, err := a.Awards.Definition(r.Context(), id)
	if err != nil {
		a.domainFailure(w, err, "reading an award")
		return
	}
	writeJSON(w, http.StatusOK, definition)
}

func (a *API) awardProgress(w http.ResponseWriter, r *http.Request) {
	who := caller(r)
	id, ok := pathID(w, r)
	if !ok {
		return
	}
	definition, err := a.Awards.Definition(r.Context(), id)
	if err != nil {
		a.domainFailure(w, err, "reading an award")
		return
	}
	progress, err := a.Awards.Evaluate(r.Context(), who.accountID, definition.ProgrammeID)
	if err != nil {
		a.domainFailure(w, err, "evaluating progress")
		return
	}
	for _, entry := range progress {
		if entry.AwardID == id {
			writeJSON(w, http.StatusOK, entry)
			return
		}
	}
	// An award that is not active has no progress row; the definition still exists.
	writeJSON(w, http.StatusOK, map[string]any{"awardId": id, "satisfied": false, "requirements": []any{}})
}

// requestAward is the acceptance criterion's route: an award whose conditions are unmet cannot
// be requested, and the refusal says what is missing.
func (a *API) requestAward(w http.ResponseWriter, r *http.Request) {
	who := caller(r)
	id, ok := pathID(w, r)
	if !ok {
		return
	}

	var body struct {
		Note string `json:"note"`
	}
	if r.ContentLength != 0 && !decode(w, r, &body) {
		return
	}

	issuance, progress, err := a.Awards.Request(r.Context(), id, who.accountID, body.Note)
	switch {
	case errors.Is(err, awards.ErrNotSatisfied):
		w.Header().Set("content-type", "application/problem+json")
		w.WriteHeader(http.StatusConflict)
		_ = json.NewEncoder(w).Encode(map[string]any{
			"type":     "about:blank#award-not-satisfied",
			"title":    "The award's conditions are not met",
			"status":   http.StatusConflict,
			"detail":   "This log does not meet the award's conditions yet.",
			"progress": progress,
		})
		return
	case errors.Is(err, awards.ErrAlreadyIssued):
		problem(w, http.StatusConflict, "This account already holds that award.")
		return
	case err != nil:
		a.domainFailure(w, err, "requesting an award")
		return
	}
	writeJSON(w, http.StatusCreated, issuance)
}

func (a *API) myAwards(w http.ResponseWriter, r *http.Request) {
	who := caller(r)
	issuances, err := a.Awards.Issuances(r.Context(), who.accountID)
	if err != nil {
		a.domainFailure(w, err, "listing certificates")
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"items": issuances, "nextCursor": nil})
}

// myCertificate mints a short-lived URL. The URL is the only way to the bytes: the bucket is
// private, and the key is random, so an award id cannot be turned into somebody's certificate.
func (a *API) myCertificate(w http.ResponseWriter, r *http.Request) {
	who := caller(r)
	// The route is `/v1/awards/{id}/{sub}` and this handler is reached when `id` is `mine`, so
	// the issuance id is the `sub` segment. Both names are read because Go's router names the
	// segment after the pattern, not after the meaning.
	raw := r.PathValue("issuanceId")
	if raw == "" {
		raw = r.PathValue("sub")
	}
	issuanceID, err := uuid.Parse(raw)
	if err != nil {
		problem(w, http.StatusNotFound, "No certificate with that id.")
		return
	}
	url, expires, err := a.Awards.DownloadURL(r.Context(), who.accountID, issuanceID)
	if err != nil {
		a.domainFailure(w, err, "minting a certificate URL")
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"url": url, "expiresAt": expires})
}

// defineRequest is the contract's `AwardDefinitionCreate`.
type defineRequest struct {
	ProgrammeID uuid.UUID       `json:"programmeId"`
	Code        string          `json:"code"`
	Name        string          `json:"name"`
	Rules       json.RawMessage `json:"rules"`
}

func (a *API) createDefinition(w http.ResponseWriter, r *http.Request) {
	var body defineRequest
	if !decode(w, r, &body) {
		return
	}
	if body.ProgrammeID == uuid.Nil || strings.TrimSpace(body.Code) == "" {
		problem(w, http.StatusBadRequest, "programmeId, code, name and rules are required.")
		return
	}
	definition, err := a.Awards.CreateDefinition(r.Context(), body.ProgrammeID, body.Code, body.Name, body.Rules)
	if err != nil {
		a.domainFailure(w, err, "creating an award")
		return
	}
	writeJSON(w, http.StatusCreated, definition)
}

func (a *API) listDefinitions(w http.ResponseWriter, r *http.Request) {
	programme := programmeFromRequest(r)
	var filter *uuid.UUID
	if programme != uuid.Nil {
		filter = &programme
	}
	definitions, err := a.Awards.Definitions(r.Context(), filter, true)
	if err != nil {
		a.domainFailure(w, err, "listing awards")
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"items": definitions, "nextCursor": nil})
}

func (a *API) updateDefinition(w http.ResponseWriter, r *http.Request) {
	id, ok := pathID(w, r)
	if !ok {
		return
	}
	var body struct {
		Name   *string         `json:"name"`
		Status *string         `json:"status"`
		Rules  json.RawMessage `json:"rules"`
	}
	if !decode(w, r, &body) {
		return
	}
	definition, err := a.Awards.UpdateDefinition(r.Context(), id, body.Name, body.Status, body.Rules)
	if err != nil {
		a.domainFailure(w, err, "updating an award")
		return
	}
	writeJSON(w, http.StatusOK, definition)
}

// ── helpers ─────────────────────────────────────────────────────────────────

func pathID(w http.ResponseWriter, r *http.Request) (uuid.UUID, bool) {
	parsed, err := uuid.Parse(r.PathValue("id"))
	if err != nil {
		problem(w, http.StatusNotFound, "No activation with that id.")
		return uuid.Nil, false
	}
	return parsed, true
}

func decode(w http.ResponseWriter, r *http.Request, into any) bool {
	decoder := json.NewDecoder(io.LimitReader(r.Body, 1<<20))
	decoder.DisallowUnknownFields()
	if err := decoder.Decode(into); err != nil {
		problem(w, http.StatusBadRequest, fmt.Sprintf("The request body could not be read: %v.", err))
		return false
	}
	return true
}

// domainFailure maps the domain's errors onto statuses.
//
// "Not yours" and "does not exist" are the same answer on purpose: telling a stranger that an
// id exists is more than they need to know.
func (a *API) domainFailure(w http.ResponseWriter, err error, what string) {
	switch {
	case errors.Is(err, activations.ErrNotFound):
		problem(w, http.StatusNotFound, "No activation with that id.")
	case errors.Is(err, activations.ErrAlreadyClosed):
		problem(w, http.StatusConflict, "That activation is already closed.")
	case errors.Is(err, activations.ErrAnotherOpen):
		problem(w, http.StatusConflict,
			"Another activation is already open for that callsign. Close it before starting another.")
	case errors.Is(err, activations.ErrInvalid):
		problem(w, http.StatusBadRequest, err.Error())
	case errors.Is(err, awards.ErrNotFound):
		problem(w, http.StatusNotFound, "No award with that id.")
	case errors.Is(err, awards.ErrNotActive):
		problem(w, http.StatusConflict, "That award is not active, so it cannot be requested.")
	case errors.Is(err, awards.ErrInvalid):
		problem(w, http.StatusBadRequest, err.Error())
	case errors.Is(err, upstream.ErrNotPublished):
		problem(w, http.StatusUnprocessableEntity,
			"That place is not in the published catalogue, so it cannot be activated.")
	default:
		a.fail(w, what, err)
	}
}

func (a *API) fail(w http.ResponseWriter, what string, err error) {
	a.Log.Error(what, "error", err)
	problem(w, http.StatusInternalServerError, "The service could not complete the request.")
}

// problemBody is the problem document, matching `core` and `geodata`.
type problemBody struct {
	Type   string `json:"type"`
	Title  string `json:"title"`
	Status int    `json:"status"`
	Detail string `json:"detail"`
}

func problem(w http.ResponseWriter, status int, detail string) {
	w.Header().Set("content-type", "application/problem+json")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(problemBody{
		Type:   "about:blank",
		Title:  http.StatusText(status),
		Status: status,
		Detail: detail,
	})
}

func writeJSON(w http.ResponseWriter, status int, body any) {
	w.Header().Set("content-type", "application/json")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(body)
}
