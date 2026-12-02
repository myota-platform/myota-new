// Package activations is the domain: starting an activation, logging contacts against it, and
// closing it.
//
// ## Ownership is the authorisation
//
// Every query filters on `account_id = $caller`. An activation that belongs to somebody else
// is not "forbidden" — it is `ErrNotFound`, because telling a stranger that an id exists is
// already more than they need to know, and the acceptance criterion asks for 404.
//
// ## What is captured, and why
//
// `entity_name` and `entity_elevation_m` are written at start from what `geodata` says *now*.
// A log records what was true when it was written: renaming a park in the catalogue in 2027
// must not silently rewrite a 2026 activation, and a retired entity must not take its
// activations' names with it.
//
// ## Idempotency
//
// A QSO carries a `clientQsoId` the logging screen generated. The insert is
// `ON CONFLICT (activation_id, client_qso_id) DO NOTHING`, so the retry that matters — the one
// where the first request succeeded and the response was lost — creates one row, not two.
// The counts on the activation are recomputed from the contacts rather than incremented, so
// they cannot drift from the rows they describe.
package activations

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"strings"
	"time"

	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"

	"github.com/myota-platform/myota-new/apps/activity/internal/points"
	"github.com/myota-platform/myota-new/libs/ops"
)

// Errors the HTTP layer turns into problem responses.
var (
	// ErrNotFound means the activation does not exist or is not the caller's.
	ErrNotFound = errors.New("activations: not found")
	// ErrAlreadyClosed means the activation is closed or cancelled.
	ErrAlreadyClosed = errors.New("activations: already closed")
	// ErrAnotherOpen means the callsign already has an open activation.
	ErrAnotherOpen = errors.New("activations: another activation is open for this callsign")
	// ErrInvalid means the request cannot be carried out as sent.
	ErrInvalid = errors.New("activations: invalid")
)

// Place is what `geodata` says about the entity being activated, captured at start.
type Place struct {
	ID              uuid.UUID
	ProgrammeID     uuid.UUID
	Name            string
	ElevationMetres *float64
}

// Activation is one row, as the API renders it.
type Activation struct {
	ID              uuid.UUID  `json:"id"`
	Callsign        string     `json:"callsign"`
	EntityID        uuid.UUID  `json:"entityId"`
	EntityName      string     `json:"entityName"`
	EntityElevation *float64   `json:"entityElevationM,omitempty"`
	ProgrammeID     uuid.UUID  `json:"programmeId"`
	StartedAt       time.Time  `json:"startedAt"`
	EndedAt         *time.Time `json:"endedAt,omitempty"`
	Status          string     `json:"status"`
	QsoCount        int        `json:"qsoCount"`
	Points          int        `json:"points"`
}

// QSO is one contact.
type QSO struct {
	ID             uuid.UUID `json:"id"`
	ClientQsoID    string    `json:"clientQsoId,omitempty"`
	WorkedCallsign string    `json:"workedCallsign"`
	Band           string    `json:"band"`
	Mode           string    `json:"mode"`
	RSTSent        *string   `json:"rstSent,omitempty"`
	RSTReceived    *string   `json:"rstReceived,omitempty"`
	WorkedAt       time.Time `json:"workedAt"`
	Points         int       `json:"points"`
	Created        bool      `json:"-"`
	CreatedAt      time.Time `json:"createdAt"`
}

// StartRequest is what the caller sends to begin an activation.
type StartRequest struct {
	AccountID   uuid.UUID
	Callsign    string
	EntityID    uuid.UUID
	ProgrammeID uuid.UUID
	StartedAt   *time.Time
}

// QSORequest is one contact as the logging screen sends it.
type QSORequest struct {
	AccountID      uuid.UUID
	ActivationID   uuid.UUID
	ClientQsoID    string
	WorkedCallsign string
	Band           string
	Mode           string
	RSTSent        *string
	RSTReceived    *string
	WorkedAt       time.Time
}

// Service is the domain over one pool.
type Service struct {
	pool   *pgxpool.Pool
	store  *ops.Store
	places PlaceSource
	now    func() time.Time
}

// PlaceSource answers "what does the catalogue say about this entity?".
//
// An interface rather than a concrete client so a test can answer without a second service,
// and so the one place that talks to `geodata` is named.
type PlaceSource interface {
	Published(ctx context.Context, entityID uuid.UUID) (Place, error)
}

// New builds the service.
func New(pool *pgxpool.Pool, places PlaceSource) *Service {
	return &Service{
		pool:   pool,
		store:  ops.New(pool),
		places: places,
		now:    time.Now,
	}
}

// Start begins an activation, capturing the place as it is now.
func (s *Service) Start(ctx context.Context, request StartRequest) (Activation, error) {
	startedAt := s.now().UTC()
	if request.StartedAt != nil {
		startedAt = request.StartedAt.UTC()
		// A start in the future is a clock problem on the client, and accepting it would put
		// a QSO "before" the activation for as long as the clock stayed wrong.
		if startedAt.After(s.now().Add(time.Minute)) {
			return Activation{}, fmt.Errorf("%w: startedAt is in the future", ErrInvalid)
		}
	}

	place, err := s.places.Published(ctx, request.EntityID)
	if err != nil {
		return Activation{}, err
	}
	if place.ProgrammeID != request.ProgrammeID {
		return Activation{}, fmt.Errorf("%w: the entity belongs to another programme", ErrInvalid)
	}

	callsign := strings.ToUpper(strings.TrimSpace(request.Callsign))
	if callsign == "" {
		return Activation{}, fmt.Errorf("%w: a callsign is required", ErrInvalid)
	}

	var activation Activation
	err = s.store.InTx(ctx, func(tx pgx.Tx) error {
		row := tx.QueryRow(ctx, `
			INSERT INTO activation
				(id, account_id, callsign, entity_id, entity_name, entity_elevation_m,
				 programme_id, started_at, status)
			VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'active')
			RETURNING id, callsign, entity_id, entity_name, entity_elevation_m::float8,
			          programme_id, started_at, ended_at, status, qso_count, points`,
			uuid.New(), request.AccountID, callsign, place.ID, place.Name,
			place.ElevationMetres, place.ProgrammeID, startedAt,
		)
		return scanActivation(row, &activation)
	})
	if err != nil {
		// The partial unique index is the rule "one open activation per callsign"; a
		// concurrent start for the same callsign lands here rather than creating a second.
		if strings.Contains(err.Error(), "activation_one_open_per_callsign") {
			return Activation{}, ErrAnotherOpen
		}
		return Activation{}, err
	}
	return activation, nil
}

// AddQSO logs one contact. The second identical call is a no-op that answers the row it
// already wrote.
func (s *Service) AddQSO(ctx context.Context, request QSORequest) (QSO, error) {
	workedAt := request.WorkedAt.UTC()
	if workedAt.IsZero() {
		workedAt = s.now().UTC()
	}

	var qso QSO
	var created bool
	err := s.store.InTx(ctx, func(tx pgx.Tx) error {
		// The activation must be the caller's and open. Both conditions are in the select,
		// so a closed or foreign activation cannot be logged against even by a caller who
		// knows the id.
		var status string
		err := tx.QueryRow(ctx,
			`SELECT status FROM activation WHERE id = $1 AND account_id = $2 FOR UPDATE`,
			request.ActivationID, request.AccountID,
		).Scan(&status)
		if errors.Is(err, pgx.ErrNoRows) {
			return ErrNotFound
		}
		if err != nil {
			return err
		}
		if status != "active" {
			return ErrAlreadyClosed
		}

		scored := points.For(request.Band, request.Mode)
		var clientID *string
		if trimmed := strings.TrimSpace(request.ClientQsoID); trimmed != "" {
			clientID = &trimmed
		}

		row := tx.QueryRow(ctx, `
			INSERT INTO qso
				(id, activation_id, client_qso_id, worked_callsign, band, mode,
				 rst_sent, rst_received, worked_at, points, source)
			VALUES ($1, $2, $3, upper($4), upper($5), upper($6), $7, $8, $9, $10, 'live')
			-- The index is partial, on client_qso_id IS NOT NULL, so the inference has to
			-- name the same predicate: without it Postgres cannot find a unique index to
			-- arbitrate on and refuses the statement outright.
			ON CONFLICT (activation_id, client_qso_id) WHERE client_qso_id IS NOT NULL
			DO NOTHING
			RETURNING id, client_qso_id, worked_callsign, band, mode, rst_sent, rst_received,
			          worked_at, points, created_at`,
			uuid.New(), request.ActivationID, clientID,
			strings.TrimSpace(request.WorkedCallsign), request.Band, request.Mode,
			request.RSTSent, request.RSTReceived, workedAt, scored,
		)
		err = scanQSO(row, &qso)
		if errors.Is(err, pgx.ErrNoRows) {
			// The client id was already used: the first request succeeded and this is the
			// retry. Answer with the row that exists rather than a second one.
			row = tx.QueryRow(ctx, `
				SELECT id, client_qso_id, worked_callsign, band, mode, rst_sent, rst_received,
				       worked_at, points, created_at
				  FROM qso WHERE activation_id = $1 AND client_qso_id = $2`,
				request.ActivationID, clientID,
			)
			if err := scanQSO(row, &qso); err != nil {
				return err
			}
			created = false
			return nil
		}
		if err != nil {
			return err
		}
		created = true

		// Recomputed, never incremented: a count that can drift from the rows it describes
		// is a count somebody will eventually reconcile by hand.
		_, err = tx.Exec(ctx, `
			UPDATE activation SET
				qso_count = (SELECT count(*) FROM qso WHERE activation_id = $1),
				points    = (SELECT COALESCE(sum(points), 0) FROM qso WHERE activation_id = $1),
				updated_at = now()
			  WHERE id = $1`, request.ActivationID)
		return err
	})
	if err != nil {
		return QSO{}, err
	}
	qso.Created = created
	return qso, nil
}

// Close ends an activation and publishes the fact.
func (s *Service) Close(ctx context.Context, accountID, activationID uuid.UUID, endedAt *time.Time) (Activation, error) {
	var activation Activation
	err := s.store.InTx(ctx, func(tx pgx.Tx) error {
		var startedAt time.Time
		var status string
		err := tx.QueryRow(ctx,
			`SELECT status, started_at FROM activation
			  WHERE id = $1 AND account_id = $2 FOR UPDATE`,
			activationID, accountID,
		).Scan(&status, &startedAt)
		if errors.Is(err, pgx.ErrNoRows) {
			return ErrNotFound
		}
		if err != nil {
			return err
		}
		if status != "active" {
			// Not idempotent on purpose: a second close is a caller that does not know the
			// activation is over, and a 200 here would tell it that it just closed something.
			return ErrAlreadyClosed
		}

		end := s.now().UTC()
		if endedAt != nil {
			end = endedAt.UTC()
		}
		if end.Before(startedAt) {
			return fmt.Errorf("%w: endedAt is before the start", ErrInvalid)
		}

		row := tx.QueryRow(ctx, `
			UPDATE activation SET status = 'closed', ended_at = $2, updated_at = now()
			  WHERE id = $1
			RETURNING id, callsign, entity_id, entity_name, entity_elevation_m::float8,
			          programme_id, started_at, ended_at, status, qso_count, points`,
			activationID, end,
		)
		if err := scanActivation(row, &activation); err != nil {
			return err
		}

		event, err := ops.NewEvent("activity.activation.closed.v1",
			"activation:"+activationID.String(), map[string]any{
				"activationId": activationID,
				"accountId":    accountID,
				"callsign":     activation.Callsign,
				"entityId":     activation.EntityID,
				"entityName":   activation.EntityName,
				"programmeId":  activation.ProgrammeID,
				"startedAt":    activation.StartedAt,
				"endedAt":      activation.EndedAt,
				"qsoCount":     activation.QsoCount,
				"points":       activation.Points,
			})
		if err != nil {
			return err
		}
		if _, err := s.store.Enqueue(ctx, tx, event); err != nil {
			return err
		}

		// The consequence of closing: this account's award progress for this programme is
		// now out of date. The job is written on the same transaction as the closure, so a
		// commit that records the close and a rollback that does not both leave the queue
		// truthful. One job for the programme rather than one per award: evaluation reads the
		// log once and updates every active award.
		payload, err := json.Marshal(map[string]any{
			"accountId":   accountID,
			"programmeId": activation.ProgrammeID,
		})
		if err != nil {
			return err
		}
		_, err = tx.Exec(ctx,
			`INSERT INTO ops.job (id, kind, payload) VALUES ($1, 'award.evaluate', $2)`,
			uuid.New(), payload)
		return err
	})
	if err != nil {
		return Activation{}, err
	}
	return activation, nil
}

// List returns the caller's own activations, newest first.
//
// Own only: the filter on `account_id` is the whole authorisation, and there is no parameter
// that widens it. An administrator reading somebody else's log goes through an
// account-scoped route of their own, so a participant request cannot become an
// administrator-shaped query by adding a query string.
func (s *Service) List(ctx context.Context, accountID uuid.UUID, status string, limit int) ([]Activation, error) {
	if limit <= 0 || limit > 100 {
		limit = 25
	}
	rows, err := s.pool.Query(ctx, `
		SELECT id, callsign, entity_id, entity_name, entity_elevation_m::float8,
		       programme_id, started_at, ended_at, status, qso_count, points
		  FROM activation
		 WHERE account_id = $1 AND ($2 = '' OR status = $2)
		 ORDER BY started_at DESC
		 LIMIT $3`, accountID, status, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	out := make([]Activation, 0, limit)
	for rows.Next() {
		var activation Activation
		if err := scanActivation(rows, &activation); err != nil {
			return nil, err
		}
		out = append(out, activation)
	}
	return out, rows.Err()
}

// Read returns one activation with its log, or `ErrNotFound` when it is not the caller's.
func (s *Service) Read(ctx context.Context, accountID, activationID uuid.UUID) (Activation, []QSO, error) {
	row := s.pool.QueryRow(ctx, `
		SELECT id, callsign, entity_id, entity_name, entity_elevation_m::float8,
		       programme_id, started_at, ended_at, status, qso_count, points
		  FROM activation WHERE id = $1 AND account_id = $2`,
		activationID, accountID,
	)
	var activation Activation
	if err := scanActivation(row, &activation); err != nil {
		if errors.Is(err, pgx.ErrNoRows) {
			return Activation{}, nil, ErrNotFound
		}
		return Activation{}, nil, err
	}

	rows, err := s.pool.Query(ctx, `
		SELECT id, client_qso_id, worked_callsign, band, mode, rst_sent, rst_received,
		       worked_at, points, created_at
		  FROM qso WHERE activation_id = $1
		 ORDER BY worked_at DESC, created_at DESC
		 LIMIT 500`, activationID)
	if err != nil {
		return Activation{}, nil, err
	}
	defer rows.Close()

	log := make([]QSO, 0, activation.QsoCount)
	for rows.Next() {
		var qso QSO
		if err := rows.Scan(&qso.ID, &qso.ClientQsoID, &qso.WorkedCallsign, &qso.Band,
			&qso.Mode, &qso.RSTSent, &qso.RSTReceived, &qso.WorkedAt, &qso.Points,
			&qso.CreatedAt); err != nil {
			return Activation{}, nil, err
		}
		log = append(log, qso)
	}
	return activation, log, rows.Err()
}

// The one row shape both Start and Close return, so the two cannot describe different things.
type scanner interface {
	Scan(dest ...any) error
}

func scanActivation(row scanner, activation *Activation) error {
	return row.Scan(
		&activation.ID, &activation.Callsign, &activation.EntityID, &activation.EntityName,
		&activation.EntityElevation, &activation.ProgrammeID, &activation.StartedAt,
		&activation.EndedAt, &activation.Status, &activation.QsoCount, &activation.Points,
	)
}

func scanQSO(row scanner, qso *QSO) error {
	// `client_qso_id` is nullable — a contact logged without a client-generated id is a
	// normal contact — so it cannot scan into a `string`. It did, until a test logged one
	// without an id and the endpoint answered 500: every contact the console sent with a
	// client id worked, and every contact from anything else did not.
	var clientQsoID *string
	if err := row.Scan(&qso.ID, &clientQsoID, &qso.WorkedCallsign, &qso.Band, &qso.Mode,
		&qso.RSTSent, &qso.RSTReceived, &qso.WorkedAt, &qso.Points, &qso.CreatedAt); err != nil {
		return err
	}
	if clientQsoID != nil {
		qso.ClientQsoID = *clientQsoID
	}
	return nil
}
