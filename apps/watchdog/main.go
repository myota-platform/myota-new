// Command watchdog clears Helm releases that Fleet left stuck mid-operation.
//
// It runs as a CronJob in the namespace it guards, reads the Helm release records from the
// cluster's secrets, and deletes the ones that have been `pending-*` for longer than a bundle's
// timeout. The decision logic and the reasoning behind it are in
// `internal/watchdog/plan.go`; this file is the plumbing: read the environment, list, decide,
// delete, report.
//
// ## Why it deletes rather than rolls back
//
// Rolling back re-applies the previous revision's manifests, which needs write access to every
// resource in the namespace. Deleting the pending record needs `delete` on secrets, and produces
// the state that is wanted: the release is no longer pending, so the next Fleet sync applies the
// corrected bundle. `deploy/fleet/README.md` keeps the manual rollback for a release whose
// replacement is also broken.
//
// ## The two modes
//
// `WATCHDOG_DRY_RUN=true` logs what it would delete and exits zero. It is the default when the
// variable is absent, so a chart rendered without the values file does nothing rather than
// deleting release records in a namespace somebody forgot about.
package main

import (
	"context"
	"fmt"
	"log/slog"
	"os"
	"strconv"
	"strings"
	"time"

	metav1 "k8s.io/apimachinery/pkg/apis/meta/v1"
	"k8s.io/client-go/kubernetes"
	"k8s.io/client-go/rest"

	"github.com/myota-platform/myota-new/apps/watchdog/internal/watchdog"
)

func main() {
	log := slog.New(slog.NewJSONHandler(os.Stdout, &slog.HandlerOptions{Level: slog.LevelInfo}))
	if err := run(context.Background(), log); err != nil {
		log.Error("watchdog failed", "error", err)
		os.Exit(1)
	}
}

func run(ctx context.Context, log *slog.Logger) error {
	namespaces := splitList(os.Getenv("WATCHDOG_NAMESPACES"))
	if len(namespaces) == 0 {
		return fmt.Errorf("WATCHDOG_NAMESPACES names no namespace; a watchdog with nothing to watch is a misconfiguration, not a no-op")
	}
	minAge := durationEnv("WATCHDOG_MIN_AGE_SECONDS", 20*60)
	dryRun := boolEnv("WATCHDOG_DRY_RUN", true)

	// In-cluster only. There is no kubeconfig to point at another cluster, and a watchdog that
	// could be redirected is one that could delete another environment's releases.
	config, err := rest.InClusterConfig()
	if err != nil {
		return fmt.Errorf("this program runs inside the cluster only: %w", err)
	}
	client, err := kubernetes.NewForConfig(config)
	if err != nil {
		return fmt.Errorf("building the Kubernetes client: %w", err)
	}

	now := time.Now()
	var cleared, considered int
	for _, namespace := range namespaces {
		releases, err := listReleases(ctx, client, namespace)
		if err != nil {
			// One unreadable namespace must not stop the others being cleared: the whole point
			// is a cluster that heals without a person, and stopping at the first error is the
			// behaviour this replaces.
			log.Error("listing the Helm release records failed", "namespace", namespace, "error", err)
			continue
		}
		considered += len(releases)

		actions := watchdog.Stale(releases, now, minAge)
		for _, release := range actions {
			if dryRun {
				log.Warn("would clear a stuck release", "namespace", namespace, "reason", release.Reason)
				continue
			}
			log.Warn("clearing a stuck release", "namespace", namespace, "reason", release.Reason)
			err := client.CoreV1().Secrets(namespace).Delete(ctx, release.Release.Secret, metav1.DeleteOptions{})
			if err != nil {
				log.Error(
					"deleting the pending release record failed",
					"namespace", namespace,
					"secret", release.Release.Secret,
					"error", err,
				)
				continue
			}
			cleared++
		}
	}

	if dryRun {
		log.Info(
			"dry run: nothing was deleted",
			"namespaces", strings.Join(namespaces, ","),
			"minAgeSeconds", int(minAge.Seconds()),
			"recordsRead", considered,
		)
		return nil
	}
	// One line always, including "nothing to do": a watchdog that only logs when it acts is
	// indistinguishable from one that is not running.
	log.Info(
		"watchdog finished",
		"namespaces", strings.Join(namespaces, ","),
		"minAgeSeconds", int(minAge.Seconds()),
		"recordsRead", considered,
		"cleared", cleared,
	)
	return nil
}

// listReleases reads the Helm release records in one namespace.
//
// The label selector is Helm's own (`owner=helm`), and the fields the decision needs come from
// labels it also writes: `status`, `name` and `version`. The secret's payload is never decoded —
// see the package comment in `internal/watchdog`.
func listReleases(ctx context.Context, client kubernetes.Interface, namespace string) ([]watchdog.Release, error) {
	secrets, err := client.CoreV1().Secrets(namespace).List(ctx, metav1.ListOptions{
		LabelSelector: "owner=helm",
	})
	if err != nil {
		return nil, err
	}

	releases := make([]watchdog.Release, 0, len(secrets.Items))
	for _, secret := range secrets.Items {
		// A record with no status label is not one Helm wrote, or is mid-write. Skipping is
		// right: the decision is about a state, and an unknown state is not a stuck one.
		status := secret.Labels["status"]
		if status == "" {
			continue
		}
		version, err := strconv.Atoi(secret.Labels["version"])
		if err != nil {
			continue
		}
		releases = append(releases, watchdog.Release{
			Secret:    secret.Name,
			Name:      watchdog.ReleaseName(secret.Labels, secret.Name),
			Version:   version,
			Status:    status,
			CreatedAt: secret.CreationTimestamp.Time,
		})
	}
	return releases, nil
}

func splitList(value string) []string {
	parts := strings.Split(value, ",")
	names := make([]string, 0, len(parts))
	for _, part := range parts {
		if trimmed := strings.TrimSpace(part); trimmed != "" {
			names = append(names, trimmed)
		}
	}
	return names
}

func durationEnv(name string, fallback time.Duration) time.Duration {
	raw := strings.TrimSpace(os.Getenv(name))
	if raw == "" {
		return fallback
	}
	seconds, err := strconv.Atoi(raw)
	if err != nil || seconds <= 0 {
		return fallback
	}
	return time.Duration(seconds) * time.Second
}

// boolEnv defaults to `true` for `dryRun`: an absent variable is "do not act".
func boolEnv(name string, fallback bool) bool {
	raw := strings.ToLower(strings.TrimSpace(os.Getenv(name)))
	if raw == "" {
		return fallback
	}
	return raw == "true" || raw == "1" || raw == "yes"
}
