package api

import (
	"context"
	"embed"
	"encoding/json"
	"net/http"
	"strconv"
	"strings"

	"github.com/myota-platform/myota-new/libs/ops"
)

// contractDocument is the document this service serves at `/internal/openapi.json`.
//
// Embedded rather than read from disk: a container has the binary and nothing else, and the
// asset is generated from `contracts/activity.openapi.yaml` by `tools/gen_core_contract.py`,
// so a contract edit without a regeneration fails `make checks-contracts` rather than shipping
// a stale document.
//
//go:embed openapi.json
var contractDocument embed.FS

// EventLog is the part of `ops.Store` the feed and the acknowledgement need.
//
// An interface rather than the concrete store, so a test drives the handler with a table of
// events instead of a database. Narrow on purpose: the API never claims, publishes or trims.
type EventLog interface {
	ReadEvents(ctx context.Context, after int64, limit int, types []string) (ops.Feed, error)
	AckEvents(ctx context.Context, consumer, source string, seq int64) error
}

// maxFeedLimit is the most events one pull may return. The contract allows up to 500; a
// consumer that wants more pages.
const maxFeedLimit = 500

// defaultFeedLimit is the page size when the caller does not ask.
const defaultFeedLimit = 100

// events is `GET /internal/events`: the read side of this service's outbox.
//
// Only `published_at IS NOT NULL` rows, in seq order. `nextSeq` advances even when the batch
// is empty, so a consumer filtering by type does not re-read the same window forever.
//
// **A service token is required.** The contract said `security: []` and that was wrong: an
// event carries data its audience is not supposed to see, and an unauthenticated read inside
// the cluster is an unauthenticated read for anything that gets a pod. The same sixty-second
// token every other `/internal` call uses is required here (ADR-0013).
func (a *API) events(w http.ResponseWriter, r *http.Request) {
	if _, err := a.Verifier.VerifyService(r.Context(), bearer(r)); err != nil {
		problem(w, http.StatusUnauthorized, "A service token is required for this route.")
		return
	}

	query := r.URL.Query()
	after := int64(0)
	if raw := query.Get("after"); raw != "" {
		parsed, err := strconv.ParseInt(raw, 10, 64)
		if err != nil || parsed < 0 {
			problem(w, http.StatusBadRequest, "after must be a non-negative integer.")
			return
		}
		after = parsed
	}
	limit := defaultFeedLimit
	if raw := query.Get("limit"); raw != "" {
		parsed, err := strconv.Atoi(raw)
		if err != nil || parsed < 1 {
			problem(w, http.StatusBadRequest, "limit must be a positive integer.")
			return
		}
		if parsed > maxFeedLimit {
			parsed = maxFeedLimit
		}
		limit = parsed
	}

	if a.Events == nil {
		problem(w, http.StatusInternalServerError, "This replica has no event store configured.")
		return
	}
	// The contract's `EventTypes` is one comma-separated parameter, not a repeated key.
	var types []string
	for _, value := range strings.Split(query.Get("types"), ",") {
		if trimmed := strings.TrimSpace(value); trimmed != "" {
			types = append(types, trimmed)
		}
	}
	feed, err := a.Events.ReadEvents(r.Context(), after, limit, types)
	if err != nil {
		a.Log.ErrorContext(r.Context(), "reading the event feed", "error", err)
		problem(w, http.StatusInternalServerError, "The service could not read its event log.")
		return
	}

	// The contract's shape, built here rather than through the library's struct tags: the
	// library's `Enqueued` carries the stored CloudEvent envelope, and a consumer wants the
	// fact inside it, flattened beside the attributes.
	events := make([]map[string]any, 0, len(feed.Events))
	for _, row := range feed.Events {
		envelope := map[string]any{
			"seq":       row.Seq,
			"id":        row.ID,
			"type":      row.Type,
			"subject":   row.Subject,
			"partition": row.Partition,
			"time":      nil,
			"data":      nil,
		}
		var payload map[string]any
		if err := json.Unmarshal(row.Payload, &payload); err == nil {
			envelope["time"] = payload["time"]
			envelope["data"] = payload["data"]
		}
		events = append(events, envelope)
	}

	writeJSON(w, http.StatusOK, map[string]any{
		"events":  events,
		"nextSeq": feed.NextSeq,
		"more":    feed.More,
	})
}

// ackEvents is `POST /internal/events/ack`: a consumer reporting its position.
//
// Monotonic in the library: an ack below the recorded one is ignored, so a restarted consumer
// cannot move the trim floor backwards.
func (a *API) ackEvents(w http.ResponseWriter, r *http.Request) {
	if _, err := a.Verifier.VerifyService(r.Context(), bearer(r)); err != nil {
		problem(w, http.StatusUnauthorized, "A service token is required for this route.")
		return
	}

	var body struct {
		Consumer string `json:"consumer"`
		Source   string `json:"source"`
		Seq      int64  `json:"seq"`
	}
	if err := json.NewDecoder(r.Body).Decode(&body); err != nil {
		problem(w, http.StatusBadRequest, "The body is not a consumer position.")
		return
	}
	if body.Consumer == "" || len(body.Consumer) > 64 || body.Source == "" || len(body.Source) > 64 {
		problem(w, http.StatusBadRequest, "consumer and source must be between 1 and 64 characters.")
		return
	}

	if a.Events == nil {
		problem(w, http.StatusInternalServerError, "This replica has no event store configured.")
		return
	}
	if err := a.Events.AckEvents(r.Context(), body.Consumer, body.Source, body.Seq); err != nil {
		a.Log.ErrorContext(r.Context(), "recording a consumer position", "error", err)
		problem(w, http.StatusInternalServerError, "The service could not record the position.")
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

// contract serves the composed document for the playground and `compose_contracts.py --fetch`.
func (a *API) contract(w http.ResponseWriter, _ *http.Request) {
	document, err := contractDocument.ReadFile("openapi.json")
	if err != nil {
		a.Log.Error("reading the embedded contract", "error", err)
		problem(w, http.StatusInternalServerError, "The contract is not available.")
		return
	}
	w.Header().Set("content-type", "application/json")
	_, _ = w.Write(document)
}

// internalHealth exists so every service answers the same readiness path the gateway's
// upstream check and the chart's probe already use. It is the same handler as `/healthz`.
func (a *API) internalHealth(w http.ResponseWriter, r *http.Request) {
	a.health(w, r)
}

// bearer returns the token from the Authorization header, or "".
func bearer(r *http.Request) string {
	value := r.Header.Get("authorization")
	if token, ok := cutBearer(value); ok {
		return token
	}
	return ""
}

func cutBearer(value string) (string, bool) {
	const prefix = "Bearer "
	if len(value) > len(prefix) && (value[:len(prefix)] == prefix || value[:len(prefix)] == "bearer ") {
		token := value[len(prefix):]
		if token != "" && token != " " {
			return token, true
		}
	}
	return "", false
}
