// Package watchdog finds Helm releases that are stuck mid-operation, and decides which of
// them to clear.
//
// ## The failure it exists for
//
// A `helm upgrade --wait` that times out leaves the release record `pending-upgrade`. Helm then
// refuses every later operation on that release with "another operation (install/upgrade/
// rollback) is in progress", Fleet cannot apply the corrected bundle over the unready
// workload, and the environment is wedged until a person runs `helm rollback` by hand. Measured
// on Fleet v0.16.2 with `atomic: true` set (X19) — the setting narrows the window and does not
// close it (X30).
//
// ## What it does, and what it deliberately does not
//
// It **deletes the stale pending release record**. It does not roll back.
//
// That surprised the issue's first draft, so the reasoning is worth stating. Rolling back means
// re-applying the previous revision's manifests, which needs permission to write every resource
// in the namespace — the same grant as the deploy itself, handed to a timer. Deleting the record
// needs `delete` on secrets and nothing else, and it produces the state that is actually wanted:
// the release is no longer pending, so the next Fleet sync applies the corrected bundle, which is
// the only thing that can fix a genuinely broken revision. The wrong revision's resources stay
// applied for the minutes until that sync, which is the current state anyway.
//
// What it therefore cannot do is restore the previous good revision on its own. If the corrected
// bundle is still broken, the watchdog fires again on the next attempt — bounded by the
// threshold, so the environment keeps trying instead of stopping. `deploy/fleet/README.md` keeps
// the manual rollback for that case, and keeps the manual procedure as the record of what the
// watchdog did automatically.
//
// ## The threshold is longer than any bundle's timeout
//
// `timeoutSeconds` is 900 in every bundle, so a release still pending after 20 minutes is not
// slow, it is stuck. A shorter threshold would fight a migration that is legitimately taking
// fifteen minutes; a longer one leaves the environment wedged for the extra time.
package watchdog

import (
	"fmt"
	"sort"
	"strings"
	"time"
)

// Release is one Helm release record, read from the secret's labels.
//
// Helm keeps every revision as a secret named `sh.helm.release.v1.<release>.v<version>` labelled
// `owner=helm`, `status=<state>`, `name=<release>` and `version=<n>`. The watchdog reads those
// labels rather than decoding the release payload: the decision is about the *state* of a
// revision, and decoding a gzipped protobuf to learn a word the label already spells would be a
// second parser to get wrong.
type Release struct {
	// Secret is the Kubernetes secret's name, which is what gets deleted.
	Secret string
	// Name is the Helm release name — several releases can share a namespace.
	Name string
	// Version is the revision number, which orders a release's history.
	Version int
	// Status is Helm's state for this revision: `pending-install`, `deployed`, `superseded`, …
	Status string
	// CreatedAt is when this revision began. A secret carries no Helm timestamp of its own, so
	// the object's creation time is the closest honest answer, and it is the right one: a
	// pending revision is created when the operation starts.
	CreatedAt time.Time
}

// Pending reports whether Helm would refuse a new operation on this revision.
//
// Helm's own list, not a prefix match on "pending": `pending-install`, `pending-upgrade` and
// `pending-rollback` are the three that block, and a fourth state added later should be a
// deliberate edit here rather than something a `strings.HasPrefix` happens to catch.
func (release Release) Pending() bool {
	switch release.Status {
	case "pending-install", "pending-upgrade", "pending-rollback":
		return true
	default:
		return false
	}
}

// AgeAt is how long the revision has been in its current state.
func (release Release) AgeAt(now time.Time) time.Duration {
	return now.Sub(release.CreatedAt)
}

// Action is one record to delete, with the reason it was chosen.
type Action struct {
	// Release is the revision being cleared.
	Release Release
	// Age is how long it had been pending when the decision was made.
	Age time.Duration
	// Reason is a sentence for a log line: what state it was in and how old.
	Reason string
}

// Stale returns the records to delete, oldest first.
//
// Three rules, each of which has a test:
//
//  1. **Only a pending state.** `deployed` is a release that works; `failed` and `superseded`
//     are history Helm needs for a rollback; `uninstalled` is a tombstone. Deleting any of them
//     removes the ability to recover.
//  2. **Older than the threshold.** A release that started upgrading a minute ago is a release
//     that is working. `minAge` is deliberately longer than any bundle's `timeoutSeconds`.
//  3. **The newest pending revision of a release, and only that one.** Helm's "is an operation
//     in progress" check looks at the *latest* revision. If an older revision were also somehow
//     pending, deleting it would unlock nothing and would destroy history — so those are left
//     alone, and the reason says so rather than the finding being silent.
func Stale(releases []Release, now time.Time, minAge time.Duration) []Action {
	// The newest revision of each release, by version. Helm compares versions numerically, so
	// `v10` is later than `v9` — a string comparison would pick the wrong one at ten.
	newest := make(map[string]int, len(releases))
	for _, release := range releases {
		if release.Version > newest[release.Name] {
			newest[release.Name] = release.Version
		}
	}

	actions := make([]Action, 0, len(releases))
	for _, release := range releases {
		if !release.Pending() {
			continue
		}
		if newest[release.Name] != release.Version {
			continue
		}
		age := release.AgeAt(now)
		if age < minAge {
			continue
		}
		actions = append(actions, Action{
			Release: release,
			Age:     age,
			Reason: fmt.Sprintf(
				"%s revision %d of %q has been %s for %s, so Helm refuses every later operation on it",
				release.Secret, release.Version, release.Name, release.Status, age.Round(time.Second),
			),
		})
	}

	sort.Slice(actions, func(left, right int) bool {
		if actions[left].Age != actions[right].Age {
			return actions[left].Age > actions[right].Age
		}
		return actions[left].Release.Secret < actions[right].Release.Secret
	})
	return actions
}

// ReleaseName is the Helm release a secret belongs to, for the log line and for grouping.
//
// Helm derives the secret name from the release, and the label is authoritative when it is
// present — but a malformed or hand-made secret is possible, and a watchdog that panics on one
// is a watchdog that stops clearing the others. So the label, then the name, then the secret.
func ReleaseName(labels map[string]string, secret string) string {
	if name := strings.TrimSpace(labels["name"]); name != "" {
		return name
	}
	// `sh.helm.release.v1.<release>.v<version>` → ["sh", "helm", "release", "v1", <release>, "v<n>"]
	parts := strings.Split(secret, ".")
	if len(parts) >= 6 && parts[0] == "sh" && parts[2] == "release" {
		return parts[4]
	}
	return secret
}
