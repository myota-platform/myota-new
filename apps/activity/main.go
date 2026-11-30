// Command activity is the MyOTA activity service: activations, live QSO logging, and the
// facts a programme's awards are computed from.
//
// Two modes:
//
//	activity            serve HTTP
//	activity --version  print the build and exit
//
// It owns `myota_activity` and no other service's data. What it does not own — the place
// being activated, the account's callsigns — it asks for, once per activation start, over the
// two narrow calls in `internal/upstream`.
package main

import (
	"context"
	"errors"
	"fmt"
	"log/slog"
	"net/http"
	"os"
	"os/signal"
	"syscall"
	"time"

	"github.com/myota-platform/myota-new/apps/activity/internal/activations"
	"github.com/myota-platform/myota-new/apps/activity/internal/api"
	"github.com/myota-platform/myota-new/apps/activity/internal/awards"
	"github.com/myota-platform/myota-new/apps/activity/internal/config"
	"github.com/myota-platform/myota-new/apps/activity/internal/db"
	"github.com/myota-platform/myota-new/apps/activity/internal/s3"
	"github.com/myota-platform/myota-new/apps/activity/internal/upstream"
	"github.com/myota-platform/myota-new/apps/activity/internal/worker"
	"github.com/myota-platform/myota-new/libs/session"
)

// serviceName is used in logs and in the status line. It matches the image name and the
// Kubernetes workload prefix, so a log line names the same thing that kubectl and the
// registry do.
const serviceName = "activity"

// version is the build's version. Overridden at link time by the image build.
var version = "dev"

// errVersion is returned by run when the caller asked for the version.
var errVersion = errors.New("version requested")

func main() {
	if err := run(); err != nil {
		if errors.Is(err, errVersion) {
			fmt.Printf("%s %s\n", serviceName, version)
			return
		}
		fmt.Fprintf(os.Stderr, "%s: %v\n", serviceName, err)
		os.Exit(1)
	}
}

func run() error {
	return runWith(os.Args[1:])
}

// runWith is run over explicit arguments, so each mode can be tested without starting a
// server or reading the environment.
//
// Three modes, as the architecture asks of every service (AGENTS §2):
//
//	activity            serve HTTP
//	activity worker     claim `award.evaluate` jobs
//	activity --version  print the build and exit
func runWith(args []string) error {
	mode := "serve"
	for _, arg := range args {
		switch arg {
		case "--version", "version":
			return errVersion
		case "worker":
			mode = "worker"
		}
	}

	cfg, err := config.Load()
	if err != nil {
		return err
	}

	log := slog.New(slog.NewJSONHandler(os.Stdout, &slog.HandlerOptions{Level: levelOf(cfg.LogLevel)}))
	slog.SetDefault(log)
	log.Info("starting", "config", cfg.String())

	ctx, stop := signal.NotifyContext(context.Background(), syscall.SIGINT, syscall.SIGTERM)
	defer stop()

	pool, err := db.Open(ctx, cfg.DatabaseURL)
	if err != nil {
		return err
	}
	defer pool.Close()

	// The verifier reads `core`'s published keys. With no key it refuses every token, which is
	// the correct failure: a service that accepts unverified tokens because its key source was
	// down is worse than one that is temporarily unreachable.
	keys := session.NewJWKS(cfg.JWKSURL, &http.Client{Timeout: 5 * time.Second}, cfg.KeyRefresh)
	verifier := session.NewVerifier(keys, cfg.Issuer)

	core := upstream.NewCore(cfg.CoreURL, cfg.ServiceName, cfg.ServiceSecret)
	storage := s3.New(s3.Config{
		Endpoint:       cfg.S3Endpoint,
		PublicEndpoint: cfg.S3SigningEndpoint,
		Region:         cfg.S3Region,
		Bucket:         cfg.S3BucketRecords,
		AccessKey:      cfg.S3AccessKey,
		SecretKey:      cfg.S3SecretKey,
	})

	handler := &api.API{
		Activations: activations.New(pool, upstream.NewGeodata(cfg.GeodataURL)),
		Core:        core,
		Awards:      awards.New(pool, storage),
		Verifier:    verifier,
		Log:         log,
	}

	if mode == "worker" {
		// No HTTP listener at all: this process serves nothing, so a probe on it would be a
		// probe of the wrong thing.
		awardWorker := worker.New(pool, awards.New(pool, storage), log)
		awardWorker.Run(ctx)
		log.Info("worker stopped")
		return nil
	}

	server := &http.Server{
		Addr:              cfg.ListenAddr,
		Handler:           handler.Router(),
		ReadHeaderTimeout: 5 * time.Second,
		WriteTimeout:      30 * time.Second,
		IdleTimeout:       60 * time.Second,
	}

	go func() {
		log.Info("listening", "addr", cfg.ListenAddr)
		if err := server.ListenAndServe(); err != nil && !errors.Is(err, http.ErrServerClosed) {
			log.Error("the listener stopped", "error", err)
			stop()
		}
	}()

	<-ctx.Done()
	log.Info("draining")

	shutdown, cancel := context.WithTimeout(context.Background(), 15*time.Second)
	defer cancel()
	if err := server.Shutdown(shutdown); err != nil {
		log.Error("shutdown", "error", err)
	}
	return nil
}

// levelOf maps the configured level onto slog's.
func levelOf(name string) slog.Level {
	switch name {
	case "debug":
		return slog.LevelDebug
	case "warn":
		return slog.LevelWarn
	case "error":
		return slog.LevelError
	default:
		return slog.LevelInfo
	}
}
