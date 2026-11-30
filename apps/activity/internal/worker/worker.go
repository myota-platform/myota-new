// Package worker claims `award.evaluate` jobs and keeps progress current.
//
// ## Why a job rather than evaluating inside the close
//
// Closing an activation is a participant waiting for a response. Evaluating every active award
// of a programme is a handful of aggregate queries plus an upsert each, and doing that in the
// request would make the close as slow as the busiest award in the programme. The job is
// written in the same transaction as the close, so the fact and its consequence commit
// together, and the work happens after the response.
//
// ## Idempotent by construction
//
// A job may be claimed twice — a lease expires, a replica is killed — and evaluation is an
// upsert on `(award_id, account_id)`, so a second run updates a row rather than adding one. The
// job's own `ops.job` uniqueness is not relied on: what makes this safe is the domain write.
package worker

import (
	"context"
	"encoding/json"
	"log/slog"
	"time"

	"github.com/google/uuid"
	"github.com/jackc/pgx/v5/pgxpool"

	"github.com/myota-platform/myota-new/apps/activity/internal/awards"
	"github.com/myota-platform/myota-new/libs/ops"
)

// KindEvaluate is the job kind this worker serves. A job of any other kind is completed
// without being run: another process owns it, and failing it would dead-letter work somebody
// else is going to do.
const KindEvaluate = "award.evaluate"

// IdleWait is how long an empty queue sleeps before asking again.
const IdleWait = 2 * time.Second

// Worker is the loop.
type Worker struct {
	pool   *pgxpool.Pool
	store  *ops.Store
	awards *awards.Service
	log    *slog.Logger
}

// New builds a worker over a pool.
func New(pool *pgxpool.Pool, service *awards.Service, log *slog.Logger) *Worker {
	return &Worker{pool: pool, store: ops.New(pool), awards: service, log: log}
}

// RunOnce claims and runs at most one job. Returns whether there was one.
func (w *Worker) RunOnce(ctx context.Context) bool {
	jobs, err := w.store.Claim(ctx, 4)
	if err != nil {
		w.log.Error("claiming jobs", "error", err)
		return false
	}
	if len(jobs) == 0 {
		return false
	}
	for _, job := range jobs {
		w.execute(ctx, job)
	}
	return true
}

// Run loops until the context is cancelled.
func (w *Worker) Run(ctx context.Context) {
	w.log.Info("worker: claiming award jobs")
	for {
		select {
		case <-ctx.Done():
			return
		default:
		}
		if w.RunOnce(ctx) {
			continue
		}
		select {
		case <-ctx.Done():
			return
		case <-time.After(IdleWait):
		}
	}
}

func (w *Worker) execute(ctx context.Context, job ops.Job) {
	var payload struct {
		AccountID   uuid.UUID `json:"accountId"`
		ProgrammeID uuid.UUID `json:"programmeId"`
	}
	if job.Kind != KindEvaluate {
		w.log.Warn("worker: no handler for this job kind", "kind", job.Kind)
		_ = w.store.Complete(ctx, job.ID)
		return
	}
	if err := json.Unmarshal(job.Payload, &payload); err != nil {
		// A job that cannot be read cannot be run, and retrying will not change that.
		w.log.Error("worker: unreadable job payload", "job", job.ID, "error", err)
		_ = w.store.Complete(ctx, job.ID)
		return
	}

	progress, err := w.awards.Evaluate(ctx, payload.AccountID, payload.ProgrammeID)
	if err != nil {
		w.log.Error("worker: evaluating a programme", "job", job.ID, "error", err)
		if _, failure := w.store.Fail(ctx, job.ID, err); failure != nil {
			w.log.Error("worker: recording the failure", "job", job.ID, "error", failure)
		}
		return
	}
	w.log.Info("worker: evaluated",
		"account", payload.AccountID, "programme", payload.ProgrammeID, "awards", len(progress))
	if err := w.store.Complete(ctx, job.ID); err != nil {
		w.log.Error("worker: completing", "job", job.ID, "error", err)
	}
}
