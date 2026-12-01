// The circuit breaker: one per upstream, per replica.
//
// ## Why it is here and not in Traefik
//
// `gateway-and-contracts.md` promised a breaker in the failure table and then explained that
// Traefik's open-source middleware set has none. A rate limit that is per-replica breaks a
// security control, because the budget multiplies with the replica count; a breaker that is
// per-replica does not, because each replica protects itself from an upstream that is failing
// for that replica. The counters must not be shared, and that is exactly what an in-process
// breaker gives.
//
// ## What it protects against, and what it does not
//
// The readiness probe already removes an upstream whose *connection* is refused. What it
// cannot see is an upstream that accepts connections and then hangs: every request waits out
// the 10 s deadline, and a client refresh makes that a pile of waiting goroutines and held
// connections on a service that is not going to answer any of them.
//
// So the breaker counts **failures that took time** — timeouts and connection errors, which is
// what the proxy's error handler sees — and opens for a cool-off. A 5xx from a working upstream
// is not counted: the upstream answered, and failing fast on a slow query would take a
// degraded service and turn it into an unavailable one.
//
// ## The states
//
//	closed    requests flow; failures are counted in a sliding window
//	open      requests are refused at once with 503; nothing reaches the upstream
//	half-open after the cool-off, exactly one request is allowed through as a probe
//
// One probe, not a trickle: a breaker that lets a share of traffic through while half-open is
// a breaker that keeps a dead upstream in the request path at reduced rate.
package upstream

import (
	"sync"
	"time"
)

// Breaker settings. Named rather than inlined so the failure table in
// `docs/architecture/gateway-and-contracts.md` and the code cannot drift silently.
const (
	// breakerFailures is how many failures within the window open the circuit.
	breakerFailures = 5
	// breakerWindow is the sliding window the failures are counted in. A failure older
	// than this is forgotten, so an upstream that fails once an hour never trips it.
	breakerWindow = 10 * time.Second
	// breakerCoolOff is how long the circuit stays open before a probe is allowed.
	breakerCoolOff = 30 * time.Second
)

// Breaker is one upstream's failure state. Safe for concurrent use; a gateway replica serves
// concurrent requests and a breaker that needed a lock held across a request would serialise
// them.
type Breaker struct {
	mutex sync.Mutex
	// failures holds the timestamps of recent failures, oldest first. A slice rather than a
	// counter because the window slides: a counter can only be reset on a timer, which turns
	// "5 in 10 s" into "5 since whenever the last tick happened".
	failures []time.Time
	// openUntil is when the circuit closes again, or the zero time while closed.
	openUntil time.Time
	// probing is true when the half-open probe has been handed out and its result is pending.
	// One request, so a dead upstream gets one attempt per cool-off rather than one per client.
	probing bool

	now func() time.Time
}

// NewBreaker builds a closed breaker.
func NewBreaker() *Breaker {
	return &Breaker{now: time.Now}
}

// allow reports whether a request may proceed, and takes the half-open slot when it does.
//
// Returns `false` when the circuit is open, and `true` exactly once after the cool-off so a
// single request can probe. A caller that gets `true` on a probe **must** call `Record`, or
// the breaker stays half-open forever — which is why the proxy calls it from one place.
func (b *Breaker) Allow() bool {
	b.mutex.Lock()
	defer b.mutex.Unlock()

	if b.openUntil.IsZero() {
		return true
	}
	if b.now().Before(b.openUntil) {
		return false
	}
	// The cool-off has passed. One probe goes through; anyone else still waits.
	if b.probing {
		return false
	}
	b.probing = true
	return true
}

// Record reports the outcome of a request that was allowed through.
//
// `failed` is whether the request failed in a way the breaker cares about — a timeout or a
// connection error, not a 5xx from a working upstream.
func (b *Breaker) Record(failed bool) {
	b.mutex.Lock()
	defer b.mutex.Unlock()

	now := b.now()

	// A probe's result decides the circuit either way.
	if b.probing {
		b.probing = false
		if failed {
			b.openUntil = now.Add(breakerCoolOff)
			b.failures = nil
			return
		}
		b.openUntil = time.Time{}
		b.failures = nil
		return
	}

	if !failed {
		return
	}

	// Drop what has aged out, then count this failure.
	cutoff := now.Add(-breakerWindow)
	kept := b.failures[:0]
	for _, at := range b.failures {
		if at.After(cutoff) {
			kept = append(kept, at)
		}
	}
	b.failures = append(kept, now)

	if len(b.failures) >= breakerFailures {
		b.openUntil = now.Add(breakerCoolOff)
		b.failures = nil
		b.probing = false
	}
}

// FailFast reports whether a request should be answered 503 without being attempted, without
// taking the probe slot. The proxy uses `Allow` because it needs the slot; this exists for the
// readiness handler and for tests that need to observe state without changing it.
func (b *Breaker) FailFast() bool {
	b.mutex.Lock()
	defer b.mutex.Unlock()
	return !b.openUntil.IsZero() && b.now().Before(b.openUntil)
}

// State is the breaker's state as a name, for a metric or a log line.
func (b *Breaker) State() string {
	b.mutex.Lock()
	defer b.mutex.Unlock()
	switch {
	case b.openUntil.IsZero():
		return "closed"
	case b.now().Before(b.openUntil):
		return "open"
	default:
		return "half-open"
	}
}
