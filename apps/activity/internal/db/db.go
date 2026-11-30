// Package db opens the pool.
//
// `pgxpool` rather than `database/sql`: the domain wants transactions with a typed
// connection, and pgx is what `libs/ops` is written against — two drivers in one binary would
// be two connection pools against a pooler sized for one.
package db

import (
	"context"
	"fmt"
	"time"

	"github.com/jackc/pgx/v5/pgxpool"
)

// Open connects and verifies the connection.
//
// Failing to reach the database is fatal at startup rather than at the first request: a
// replica that starts without one passes its liveness probe and fails everything, which makes
// the deployment's first event a lie.
func Open(ctx context.Context, url string) (*pgxpool.Pool, error) {
	config, err := pgxpool.ParseConfig(url)
	if err != nil {
		return nil, fmt.Errorf("db: %w", err)
	}
	// A small pool: PgBouncer is the connection budget (AGENTS §17), and a service that opens
	// fifty connections through it has spent the budget of every replica beside it.
	config.MaxConns = 8
	config.MaxConnLifetime = 30 * time.Minute
	config.HealthCheckPeriod = 30 * time.Second

	pool, err := pgxpool.NewWithConfig(ctx, config)
	if err != nil {
		return nil, fmt.Errorf("db: %w", err)
	}

	pingCtx, cancel := context.WithTimeout(ctx, 5*time.Second)
	defer cancel()
	if err := pool.Ping(pingCtx); err != nil {
		pool.Close()
		return nil, fmt.Errorf("db: %w", err)
	}
	return pool, nil
}
