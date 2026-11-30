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

	"github.com/myota-platform/myota-new/apps/activity/internal/activations"
	"github.com/myota-platform/myota-new/apps/activity/internal/upstream"
	"github.com/myota-platform/myota-new/libs/session"
)

// Callsigns is the question the API asks before it starts an activation.
type Callsigns interface {
	Verified(ctx context.Context, accountID uuid.UUID, callsign string) error
}

// API holds what the handlers need.
type API struct {
	Activations *activations.Service
	Callsigns   Callsigns
	Verifier    *session.Verifier
	Log         *slog.Logger
}

// Router builds the mux.
func (a *API) Router() http.Handler {
	mux := http.NewServeMux()
	mux.HandleFunc("GET /healthz", a.health)
	mux.HandleFunc("GET /readyz", a.health)
	mux.Handle("GET /v1/activations", a.participant(a.list))
	mux.Handle("POST /v1/activations", a.participant(a.start))
	mux.Handle("GET /v1/activations/{id}", a.participant(a.read))
	mux.Handle("POST /v1/activations/{id}/qsos", a.participant(a.addQSO))
	mux.Handle("POST /v1/activations/{id}/close", a.participant(a.close))
	return mux
}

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
	if err := a.Callsigns.Verified(r.Context(), who.accountID, body.Callsign); err != nil {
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
