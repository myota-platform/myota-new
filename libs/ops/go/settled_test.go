//go:build integration

package ops_test

// X5: a long-running transaction cannot be overtaken by a later seq that commits first.
//
// The race: `seq` is a bigserial, advanced at INSERT time rather than COMMIT time, so
// transaction A can take seq 1, stay open while B takes seq 2 and commits, and only then
// commit. A relay reading in that window would publish seq 2 and advance the partition's
// high-water mark past 1 — and A's event, when it finally committed, would be below the mark
// and never published.
//
// Provoking it needs two sessions and a held transaction, so this file holds a pgx.Tx open
// rather than mocking one. A test that only asserted "the newer row is published" would pass
// against the unfixed relay.

import (
	"context"
	"encoding/json"
	"sync"
	"testing"

	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"

	"github.com/myota-platform/myota-new/libs/ops"
)

// Transaction ids are cluster-wide, not per-database: a transaction held open in one database
// is in every other database's snapshot on the same server. So while the race test holds its
// transaction, the "publishes at once" test would legitimately see its event blocked — correct
// behaviour, useless as a test. These two run one at a time.
var serverMu sync.Mutex

const settledSubject = "subject:settled"

func settledEvent(label string) ops.Event {
	payload, _ := json.Marshal(map[string]any{"label": label})
	return ops.Event{
		ID:      uuid.New(),
		Type:    "test.settled.v1",
		Subject: settledSubject,
		Payload: payload,
	}
}

// writeInOwnTransaction writes one event and commits it, the way a normal request does.
func writeInOwnTransaction(t *testing.T, store *ops.Store, event ops.Event) ops.Enqueued {
	t.Helper()
	var stored ops.Enqueued
	if err := store.InTx(context.Background(), func(tx pgx.Tx) error {
		var err error
		stored, err = store.Enqueue(context.Background(), tx, event)
		return err
	}); err != nil {
		t.Fatalf("enqueueing %q: %v", event.Type, err)
	}
	return stored
}

func TestAnOpenTransactionBlocksPublicationUntilItCommits(t *testing.T) {
	serverMu.Lock()
	defer serverMu.Unlock()

	pool, store := freshDatabase(t)
	ctx := context.Background()

	// A writes the earlier event and holds the transaction open — a slow import batch.
	tx, err := pool.Begin(ctx)
	if err != nil {
		t.Fatalf("beginning the slow transaction: %v", err)
	}
	first, err := store.Enqueue(ctx, tx, settledEvent("first"))
	if err != nil {
		t.Fatalf("enqueueing in the open transaction: %v", err)
	}

	// B writes the later event and commits immediately.
	second := writeInOwnTransaction(t, store, settledEvent("second"))
	if second.Seq <= first.Seq {
		t.Fatalf("the sequence is allocated in insert order: %d then %d", first.Seq, second.Seq)
	}

	partition, err := ops.Partition(settledSubject, ops.Partitions)
	if err != nil {
		t.Fatalf("partitioning: %v", err)
	}

	// The relay runs while A is still open. It must publish nothing: publishing B would move
	// the high-water mark past A's seq, and A's event would then never be published.
	blocked, err := store.PublishPartition(ctx, partition, 100)
	if err != nil {
		t.Fatalf("a relay pass while the transaction is open: %v", err)
	}
	if len(blocked.Published) != 0 {
		seqs := make([]int64, 0, len(blocked.Published))
		for _, event := range blocked.Published {
			seqs = append(seqs, event.Seq)
		}
		t.Fatalf("a later seq was published while an older transaction was still open: %v", seqs)
	}

	// A commits, and only now does anything become publishable — oldest first.
	if err := tx.Commit(ctx); err != nil {
		t.Fatalf("committing the slow transaction: %v", err)
	}

	batch, err := store.PublishPartition(ctx, partition, 100)
	if err != nil {
		t.Fatalf("a relay pass after the commit: %v", err)
	}
	if len(batch.Published) != 2 {
		t.Fatalf("%d events published after the commit, want 2", len(batch.Published))
	}
	if batch.Published[0].Seq != first.Seq || batch.Published[1].Seq != second.Seq {
		t.Fatalf("published seqs %d,%d, want %d,%d in order",
			batch.Published[0].Seq, batch.Published[1].Seq, first.Seq, second.Seq)
	}
}

func TestANormallyCommittedEventPublishesAtOnce(t *testing.T) {
	// The predicate must not turn every write into a delay: with no long transaction open, a
	// committed event is settled on the next pass, which is what the feed depends on.
	serverMu.Lock()
	defer serverMu.Unlock()

	_, store := freshDatabase(t)
	ctx := context.Background()

	enqueued := writeInOwnTransaction(t, store, settledEvent("prompt"))

	partition, err := ops.Partition(settledSubject, ops.Partitions)
	if err != nil {
		t.Fatalf("partitioning: %v", err)
	}
	batch, err := store.PublishPartition(ctx, partition, 100)
	if err != nil {
		t.Fatalf("a relay pass: %v", err)
	}
	if len(batch.Published) != 1 || batch.Published[0].Seq != enqueued.Seq {
		t.Fatalf("a normally committed event was not published on the first pass: %+v", batch.Published)
	}
}
