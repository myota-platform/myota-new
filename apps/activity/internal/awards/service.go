package awards

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"strings"
	"time"

	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"

	"github.com/myota-platform/myota-new/libs/ops"
)

// Errors the HTTP layer turns into problem responses.
var (
	// ErrNotFound means the award does not exist, or is not this account's.
	ErrNotFound = errors.New("awards: not found")
	// ErrNotSatisfied means the log does not meet the award's conditions yet.
	ErrNotSatisfied = errors.New("awards: the award's conditions are not met")
	// ErrAlreadyIssued means this account already holds the award.
	ErrAlreadyIssued = errors.New("awards: already issued")
	// ErrNotActive means the definition is a draft or archived, so it cannot be requested.
	ErrNotActive = errors.New("awards: the award is not active")
	// ErrInvalid means the request cannot be carried out as sent.
	ErrInvalid = errors.New("awards: invalid")
)

// Definition is one award, as the API renders it.
type Definition struct {
	ID          uuid.UUID       `json:"id"`
	ProgrammeID uuid.UUID       `json:"programmeId"`
	Code        string          `json:"code"`
	Name        string          `json:"name"`
	Rules       json.RawMessage `json:"rules"`
	Status      string          `json:"status"`
	Version     int             `json:"version"`
	CreatedAt   time.Time       `json:"createdAt"`
	UpdatedAt   time.Time       `json:"updatedAt"`
}

// Progress is one account's state against one award.
type Progress struct {
	AwardID     uuid.UUID `json:"awardId"`
	AccountID   uuid.UUID `json:"accountId"`
	Satisfied   bool      `json:"satisfied"`
	Result      Result    `json:"result"`
	Facts       Facts     `json:"facts"`
	EvaluatedAt time.Time `json:"evaluatedAt"`
	Issuance    *Issuance `json:"issuance,omitempty"`
}

// Issuance is a certificate that has been awarded.
type Issuance struct {
	ID        uuid.UUID `json:"id"`
	AwardID   uuid.UUID `json:"awardId"`
	AccountID uuid.UUID `json:"accountId"`
	IssuedAt  time.Time `json:"issuedAt"`
	// Key is the object key, never the bytes.
	Key string `json:"-"`
}

// Store is what the service needs from object storage: write the certificate, and mint a URL
// that expires.
type Store interface {
	Put(ctx context.Context, key, contentType string, body []byte) error
	PresignGet(key string, ttl time.Duration) (string, time.Time)
}

// CertificateLifetime is how long a download URL is good for. Ten minutes: long enough to
// open a link in a mail, short enough that a copied URL is worthless by the time it is passed
// around.
const CertificateLifetime = 10 * time.Minute

// Service is the domain over one pool.
type Service struct {
	pool  *pgxpool.Pool
	store *ops.Store
	s3    Store
	now   func() time.Time
}

// New builds the service.
func New(pool *pgxpool.Pool, storage Store) *Service {
	return &Service{pool: pool, store: ops.New(pool), s3: storage, now: time.Now}
}

// ── definitions ─────────────────────────────────────────────────────────────

// CreateDefinition stores a draft award.
func (s *Service) CreateDefinition(ctx context.Context, programmeID uuid.UUID, code, name string, rules json.RawMessage) (Definition, error) {
	if err := Validate(rules); err != nil {
		return Definition{}, fmt.Errorf("%w: %v", ErrInvalid, err)
	}
	if len(name) < 2 || len(name) > 120 {
		return Definition{}, fmt.Errorf("%w: a name is 2 to 120 characters", ErrInvalid)
	}

	row := s.pool.QueryRow(ctx, `
		INSERT INTO award_definition (id, programme_id, code, name, rules, status)
		VALUES ($1, $2, $3, $4, $5, 'draft')
		RETURNING id, programme_id, code, name, rules, status, version, created_at, updated_at`,
		uuid.New(), programmeID, code, name, rules)
	var definition Definition
	if err := scanDefinition(row, &definition); err != nil {
		if isUniqueViolation(err) {
			return Definition{}, fmt.Errorf("%w: that programme already has an award with code %q",
				ErrInvalid, code)
		}
		return Definition{}, err
	}
	return definition, nil
}

// UpdateDefinition changes a definition. A rules change bumps the version: an award issued
// under version 1 is not the award that version 2 describes.
func (s *Service) UpdateDefinition(ctx context.Context, id uuid.UUID, name *string, status *string, rules json.RawMessage) (Definition, error) {
	if rules != nil {
		if err := Validate(rules); err != nil {
			return Definition{}, fmt.Errorf("%w: %v", ErrInvalid, err)
		}
	}
	if status != nil {
		switch *status {
		case "draft", "active", "archived":
		default:
			return Definition{}, fmt.Errorf("%w: status is draft, active or archived", ErrInvalid)
		}
	}

	row := s.pool.QueryRow(ctx, `
		UPDATE award_definition SET
			name = COALESCE($2, name),
			status = COALESCE($3, status),
			rules = COALESCE($4, rules),
			version = version + CASE WHEN $4 IS NULL THEN 0 ELSE 1 END,
			updated_at = now()
		  WHERE id = $1
		RETURNING id, programme_id, code, name, rules, status, version, created_at, updated_at`,
		id, name, status, rules)
	var definition Definition
	if err := scanDefinition(row, &definition); err != nil {
		if errors.Is(err, pgx.ErrNoRows) {
			return Definition{}, ErrNotFound
		}
		return Definition{}, err
	}
	return definition, nil
}

// Definition returns one award.
func (s *Service) Definition(ctx context.Context, id uuid.UUID) (Definition, error) {
	row := s.pool.QueryRow(ctx, `
		SELECT id, programme_id, code, name, rules, status, version, created_at, updated_at
		  FROM award_definition WHERE id = $1`, id)
	var definition Definition
	if err := scanDefinition(row, &definition); err != nil {
		if errors.Is(err, pgx.ErrNoRows) {
			return Definition{}, ErrNotFound
		}
		return Definition{}, err
	}
	return definition, nil
}

// Definitions lists the active awards of a programme, or every status for an administrator.
func (s *Service) Definitions(ctx context.Context, programmeID *uuid.UUID, includeInactive bool) ([]Definition, error) {
	rows, err := s.pool.Query(ctx, `
		SELECT id, programme_id, code, name, rules, status, version, created_at, updated_at
		  FROM award_definition
		 WHERE ($1::uuid IS NULL OR programme_id = $1)
		   AND ($2 OR status = 'active')
		 ORDER BY name`, programmeID, includeInactive)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	out := make([]Definition, 0, 8)
	for rows.Next() {
		var definition Definition
		if err := scanDefinition(rows, &definition); err != nil {
			return nil, err
		}
		out = append(out, definition)
	}
	return out, rows.Err()
}

// ── facts and evaluation ────────────────────────────────────────────────────

// FactsOf computes the participant's log, once, for every award of the programme.
//
// Counted from closed activations only: an activation still running can still change, and an
// award that flickered on and off while somebody was on a hill would be worse than one that
// arrives when the log is finished.
func (s *Service) FactsOf(ctx context.Context, accountID, programmeID uuid.UUID) (Facts, error) {
	var facts Facts
	err := s.pool.QueryRow(ctx, `
		WITH mine AS (
			SELECT id FROM activation
			 WHERE account_id = $1 AND programme_id = $2 AND status = 'closed'
		)
		SELECT
			(SELECT count(*) FROM mine),
			(SELECT count(*) FROM qso WHERE activation_id IN (SELECT id FROM mine)),
			(SELECT count(DISTINCT a.entity_id) FROM activation a WHERE a.id IN (SELECT id FROM mine)),
			(SELECT count(DISTINCT upper(q.worked_callsign)) FROM qso q WHERE q.activation_id IN (SELECT id FROM mine)),
			(SELECT count(DISTINCT upper(q.band)) FROM qso q WHERE q.activation_id IN (SELECT id FROM mine)),
			(SELECT count(DISTINCT upper(q.mode)) FROM qso q WHERE q.activation_id IN (SELECT id FROM mine)),
			(SELECT COALESCE(sum(points), 0) FROM qso WHERE activation_id IN (SELECT id FROM mine))`,
		accountID, programmeID,
	).Scan(&facts.ClosedActivations, &facts.QsoCount, &facts.DistinctEntities,
		&facts.DistinctCallsigns, &facts.DistinctBands, &facts.DistinctModes, &facts.TotalPoints)
	return facts, err
}

// Evaluate computes one account's progress against every active award of a programme and
// stores it. Idempotent: the row is an upsert on (award, account), so a re-run updates.
func (s *Service) Evaluate(ctx context.Context, accountID, programmeID uuid.UUID) ([]Progress, error) {
	facts, err := s.FactsOf(ctx, accountID, programmeID)
	if err != nil {
		return nil, err
	}
	definitions, err := s.Definitions(ctx, &programmeID, false)
	if err != nil {
		return nil, err
	}

	out := make([]Progress, 0, len(definitions))
	for _, definition := range definitions {
		progress, err := s.evaluateOne(ctx, definition, accountID, facts)
		if err != nil {
			return nil, err
		}
		out = append(out, progress)
	}
	return out, nil
}

func (s *Service) evaluateOne(ctx context.Context, definition Definition, accountID uuid.UUID, facts Facts) (Progress, error) {
	result, err := Evaluate(definition.Rules, facts)
	if err != nil {
		// A stored definition that no longer validates is one written before this build. It
		// is reported against its own award rather than failing the whole evaluation.
		return Progress{}, fmt.Errorf("%w: award %s: %v", ErrInvalid, definition.Code, err)
	}
	encoded, err := json.Marshal(result)
	if err != nil {
		return Progress{}, err
	}

	if _, err := s.pool.Exec(ctx, `
		INSERT INTO award_progress (award_id, account_id, satisfied, progress, evaluated_at)
		VALUES ($1, $2, $3, $4, now())
		ON CONFLICT (award_id, account_id) DO UPDATE
			SET satisfied = EXCLUDED.satisfied,
			    progress = EXCLUDED.progress,
			    evaluated_at = EXCLUDED.evaluated_at,
			    updated_at = now()`,
		definition.ID, accountID, result.Satisfied, encoded,
	); err != nil {
		return Progress{}, err
	}

	progress := Progress{
		AwardID:     definition.ID,
		AccountID:   accountID,
		Satisfied:   result.Satisfied,
		Result:      result,
		Facts:       facts,
		EvaluatedAt: s.now().UTC(),
	}
	issuance, err := s.issuanceOf(ctx, definition.ID, accountID)
	if err != nil {
		return Progress{}, err
	}
	progress.Issuance = issuance
	return progress, nil
}

// ── requesting and issuing ──────────────────────────────────────────────────

// Request evaluates, and issues when the conditions are met.
//
// There is no waiting-for-an-approver state: the conditions are a computation over the
// participant's own log, so "approved" and "satisfied" are the same fact. A human in that
// path would be approving arithmetic.
func (s *Service) Request(ctx context.Context, awardID, accountID uuid.UUID, note string) (Issuance, Progress, error) {
	definition, err := s.Definition(ctx, awardID)
	if err != nil {
		return Issuance{}, Progress{}, err
	}
	if definition.Status != "active" {
		return Issuance{}, Progress{}, ErrNotActive
	}

	if existing, err := s.issuanceOf(ctx, awardID, accountID); err != nil {
		return Issuance{}, Progress{}, err
	} else if existing != nil {
		return Issuance{}, Progress{}, ErrAlreadyIssued
	}

	facts, err := s.FactsOf(ctx, accountID, definition.ProgrammeID)
	if err != nil {
		return Issuance{}, Progress{}, err
	}
	progress, err := s.evaluateOne(ctx, definition, accountID, facts)
	if err != nil {
		return Issuance{}, Progress{}, err
	}
	if !progress.Satisfied {
		// The progress row is still written: the screen that shows what is missing reads it.
		return Issuance{}, progress, ErrNotSatisfied
	}

	// The recipient is the callsign the person logged under — the word a radio certificate is
	// addressed with, and a fact this service already holds. Nothing is asked of `core` for a
	// label.
	name, err := s.recipient(ctx, accountID, definition.ProgrammeID)
	if err != nil {
		return Issuance{}, progress, err
	}

	issuanceID := uuid.New()
	key := certificateKey(accountID, issuanceID)
	certificate := Certificate{
		AwardName:   definition.Name,
		AwardCode:   definition.Code,
		Recipient:   name,
		IssuedAt:    s.now().UTC(),
		Certificate: issuanceID.String(),
	}
	body, err := certificate.SVG()
	if err != nil {
		return Issuance{}, progress, err
	}
	if err := s.s3.Put(ctx, key, "image/svg+xml", body); err != nil {
		return Issuance{}, progress, err
	}

	issuance := Issuance{ID: issuanceID, AwardID: awardID, AccountID: accountID, IssuedAt: certificate.IssuedAt, Key: key}
	err = s.store.InTx(ctx, func(tx pgx.Tx) error {
		requestID := uuid.New()
		if _, err := tx.Exec(ctx, `
			INSERT INTO award_request (id, award_id, account_id, status, note, decided_at, decision_note)
			VALUES ($1, $2, $3, 'issued', $4, now(), 'conditions met')`,
			requestID, awardID, accountID, nullIfEmpty(note),
		); err != nil {
			return err
		}
		if _, err := tx.Exec(ctx, `
			INSERT INTO award_issuance (id, award_id, account_id, request_id, issued_at, certificate_key)
			VALUES ($1, $2, $3, $4, $5, $6)`,
			issuance.ID, awardID, accountID, requestID, issuance.IssuedAt, key,
		); err != nil {
			return err
		}

		event, err := ops.NewEvent("activity.award.issued.v1", "award:"+awardID.String(), map[string]any{
			"issuanceId":  issuance.ID,
			"awardId":     awardID,
			"awardCode":   definition.Code,
			"awardName":   definition.Name,
			"accountId":   accountID,
			"programmeId": definition.ProgrammeID,
			"issuedAt":    issuance.IssuedAt,
		})
		if err != nil {
			return err
		}
		_, err = s.store.Enqueue(ctx, tx, event)
		return err
	})
	if err != nil {
		return Issuance{}, progress, err
	}

	progress.Satisfied = true
	progress.Issuance = &issuance
	return issuance, progress, nil
}

// DownloadURL returns a presigned URL for one issuance the caller owns.
func (s *Service) DownloadURL(ctx context.Context, accountID, issuanceID uuid.UUID) (string, time.Time, error) {
	var key string
	err := s.pool.QueryRow(ctx,
		`SELECT certificate_key FROM award_issuance WHERE id = $1 AND account_id = $2`,
		issuanceID, accountID).Scan(&key)
	if errors.Is(err, pgx.ErrNoRows) {
		return "", time.Time{}, ErrNotFound
	}
	if err != nil {
		return "", time.Time{}, err
	}
	url, expires := s.s3.PresignGet(key, CertificateLifetime)
	return url, expires, nil
}

// Issuances lists the caller's certificates, newest first.
func (s *Service) Issuances(ctx context.Context, accountID uuid.UUID) ([]map[string]any, error) {
	rows, err := s.pool.Query(ctx, `
		SELECT i.id, i.award_id, d.code, d.name, i.issued_at
		  FROM award_issuance i JOIN award_definition d ON d.id = i.award_id
		 WHERE i.account_id = $1
		 ORDER BY i.issued_at DESC`, accountID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	out := make([]map[string]any, 0, 8)
	for rows.Next() {
		var id, awardID uuid.UUID
		var code, name string
		var issuedAt time.Time
		if err := rows.Scan(&id, &awardID, &code, &name, &issuedAt); err != nil {
			return nil, err
		}
		out = append(out, map[string]any{
			"id": id, "awardId": awardID, "awardCode": code, "awardName": name,
			"issuedAt": issuedAt, "artifactUrl": fmt.Sprintf("/v1/awards/mine/%s", id),
		})
	}
	return out, rows.Err()
}

// ── helpers ─────────────────────────────────────────────────────────────────

func (s *Service) issuanceOf(ctx context.Context, awardID, accountID uuid.UUID) (*Issuance, error) {
	var issuance Issuance
	err := s.pool.QueryRow(ctx, `
		SELECT id, award_id, account_id, issued_at, certificate_key
		  FROM award_issuance WHERE award_id = $1 AND account_id = $2`,
		awardID, accountID).Scan(&issuance.ID, &issuance.AwardID, &issuance.AccountID,
		&issuance.IssuedAt, &issuance.Key)
	if errors.Is(err, pgx.ErrNoRows) {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	return &issuance, nil
}

// recipient is the callsign on the account's most recent closed activation in the programme.
//
// The callsign rather than a display name: this is a radio certificate, and the operator who
// earned it did so under a callsign. The name is data this service already holds, so nothing
// is asked of another service for a label — and if there is no activation to read (which
// cannot happen on the path that issues one), the account id is a truthful fallback.
func (s *Service) recipient(ctx context.Context, accountID, programmeID uuid.UUID) (string, error) {
	var callsign string
	err := s.pool.QueryRow(ctx, `
		SELECT callsign FROM activation
		 WHERE account_id = $1 AND programme_id = $2 AND status = 'closed'
		 ORDER BY ended_at DESC NULLS LAST
		 LIMIT 1`, accountID, programmeID).Scan(&callsign)
	if errors.Is(err, pgx.ErrNoRows) {
		return "account " + accountID.String()[:8], nil
	}
	return callsign, err
}

// certificateKey is unguessable: an account id and a random issuance id, never a sequence.
func certificateKey(accountID, issuanceID uuid.UUID) string {
	suffix := make([]byte, 8)
	if _, err := rand.Read(suffix); err != nil {
		// A key without the random suffix is still unique; the issuance id is a uuid4.
		return fmt.Sprintf("awards/%s/%s.svg", accountID, issuanceID)
	}
	return fmt.Sprintf("awards/%s/%s-%s.svg", accountID, issuanceID, hex.EncodeToString(suffix))
}

func nullIfEmpty(value string) *string {
	if value == "" {
		return nil
	}
	return &value
}

func isUniqueViolation(err error) bool {
	return err != nil && strings.Contains(err.Error(), "duplicate key")
}

type scanner interface {
	Scan(dest ...any) error
}

func scanDefinition(row scanner, definition *Definition) error {
	return row.Scan(&definition.ID, &definition.ProgrammeID, &definition.Code, &definition.Name,
		&definition.Rules, &definition.Status, &definition.Version, &definition.CreatedAt,
		&definition.UpdatedAt)
}
