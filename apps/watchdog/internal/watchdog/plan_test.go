package watchdog

import (
	"fmt"
	"testing"
	"time"
)

// now is a fixed clock, so every test says what it means without arithmetic on `time.Now()`.
var now = time.Date(2026, 12, 2, 12, 0, 0, 0, time.UTC)

// MIN_AGE mirrors the default the deployment uses: twenty minutes, longer than the 900-second
// `timeoutSeconds` every bundle sets.
const minAge = 20 * time.Minute

func release(status string, version int, age time.Duration) Release {
	return Release{
		Secret:    releaseSecret("myota", version),
		Name:      "myota",
		Version:   version,
		Status:    status,
		CreatedAt: now.Add(-age),
	}
}

// releaseSecret is the name Helm gives a revision's secret.
func releaseSecret(name string, version int) string {
	return fmt.Sprintf("sh.helm.release.v1.%s.v%d", name, version)
}

// The case the watchdog exists for: an upgrade Fleet gave up on.
func TestAStaleUpgradeIsCleared(t *testing.T) {
	actions := Stale([]Release{release("pending-upgrade", 7, 25*time.Minute)}, now, minAge)
	if len(actions) != 1 {
		t.Fatalf("actions = %d, want 1", len(actions))
	}
	if actions[0].Release.Version != 7 {
		t.Fatalf("version = %d, want 7", actions[0].Release.Version)
	}
	if actions[0].Age != 25*time.Minute {
		t.Fatalf("age = %s", actions[0].Age)
	}
	if actions[0].Reason == "" {
		t.Fatal("an action with no reason is an action nobody can review in a log")
	}
}

// The other two blocking states are the same failure with a different word.
func TestEveryPendingStateCounts(t *testing.T) {
	for _, status := range []string{"pending-install", "pending-upgrade", "pending-rollback"} {
		if !release(status, 1, time.Hour).Pending() {
			t.Fatalf("%s should be pending", status)
		}
		actions := Stale([]Release{release(status, 1, time.Hour)}, now, minAge)
		if len(actions) != 1 {
			t.Fatalf("%s: actions = %d, want 1", status, len(actions))
		}
	}
}

// A release that is working is not stuck, and must not be touched: this is the rule that stops
// the watchdog fighting a migration that is legitimately slow.
func TestAYoungPendingReleaseIsLeftAlone(t *testing.T) {
	actions := Stale([]Release{release("pending-upgrade", 7, 19*time.Minute)}, now, minAge)
	if len(actions) != 0 {
		t.Fatalf("actions = %d, want 0: a nineteen-minute-old upgrade is a working one", len(actions))
	}
}

// Exactly at the threshold it acts: the boundary is "at least", not "more than", because a
// threshold that never quite fires is a threshold nobody can reason about.
func TestTheThresholdIsInclusive(t *testing.T) {
	actions := Stale([]Release{release("pending-upgrade", 7, minAge)}, now, minAge)
	if len(actions) != 1 {
		t.Fatalf("actions = %d, want 1 at exactly the threshold", len(actions))
	}
}

// History is what a rollback needs. None of these may be deleted, however old.
func TestHistoryIsNeverDeleted(t *testing.T) {
	for _, status := range []string{"deployed", "superseded", "failed", "uninstalled"} {
		actions := Stale([]Release{release(status, 3, 30*24*time.Hour)}, now, minAge)
		if len(actions) != 0 {
			t.Fatalf("%s: actions = %d, want 0", status, len(actions))
		}
	}
}

// Helm's in-progress check looks at the latest revision. An older one that is somehow also
// pending would unlock nothing if deleted, and deleting it destroys history.
func TestOnlyTheNewestRevisionOfAReleaseIsConsidered(t *testing.T) {
	actions := Stale([]Release{
		release("pending-upgrade", 9, time.Hour),
		release("pending-upgrade", 10, 30*time.Minute),
	}, now, minAge)
	if len(actions) != 1 {
		t.Fatalf("actions = %d, want 1", len(actions))
	}
	if actions[0].Release.Version != 10 {
		t.Fatalf("version = %d, want the newest (10)", actions[0].Release.Version)
	}
}

// Version comparison is numeric: `v10` is later than `v9`, and the cluster is on v255.
func TestVersionsAreComparedNumerically(t *testing.T) {
	actions := Stale([]Release{
		release("pending-upgrade", 9, time.Hour),
		release("deployed", 10, 30*time.Minute),
	}, now, minAge)
	if len(actions) != 0 {
		t.Fatalf("actions = %d, want 0: revision 9 is not the newest, so it is not the lock", len(actions))
	}
}

// Two releases in one namespace are independent — the cluster has several neighbouring ones.
func TestEachReleaseIsJudgedOnItsOwn(t *testing.T) {
	healthy := release("deployed", 4, 48*time.Hour)
	healthy.Name = "neighbour"
	healthy.Secret = "sh.helm.release.v1.neighbour.v4"

	actions := Stale([]Release{
		release("pending-upgrade", 255, time.Hour),
		healthy,
	}, now, minAge)
	if len(actions) != 1 || actions[0].Release.Name != "myota" {
		t.Fatalf("actions = %+v, want only myota's", actions)
	}
}

// Several stuck releases are all cleared, the oldest first, so a log reads in the order the
// problems were created.
func TestActionsComeOldestFirst(t *testing.T) {
	second := release("pending-upgrade", 2, 25*time.Minute)
	second.Name = "second"
	second.Secret = "sh.helm.release.v1.second.v2"
	first := release("pending-upgrade", 1, 3*time.Hour)
	first.Name = "first"
	first.Secret = "sh.helm.release.v1.first.v1"

	actions := Stale([]Release{second, first}, now, minAge)
	if len(actions) != 2 {
		t.Fatalf("actions = %d, want 2", len(actions))
	}
	if actions[0].Release.Name != "first" {
		t.Fatalf("first action = %q, want the oldest", actions[0].Release.Name)
	}
}

func TestReleaseNameFallsBackToTheSecretName(t *testing.T) {
	if name := ReleaseName(map[string]string{"name": "myota"}, "sh.helm.release.v1.myota.v255"); name != "myota" {
		t.Fatalf("name = %q", name)
	}
	// A secret with no labels still yields something usable rather than an empty string, which
	// is what a log line would otherwise say.
	fromName := ReleaseName(nil, "sh.helm.release.v1.myota.v255")
	if fromName != "myota" {
		t.Fatalf("from name = %q, want myota", fromName)
	}
	if fallback := ReleaseName(nil, "hand-made"); fallback != "hand-made" {
		t.Fatalf("fallback = %q", fallback)
	}
}
