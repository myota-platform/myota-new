package upstream

import (
	"testing"
	"time"
)

// clock is a fake the tests advance by hand, so "five failures in ten seconds" and "a
// thirty-second cool-off" are asserted at the boundaries rather than approximated by sleeping.
type clock struct{ at time.Time }

func newClock() *clock                   { return &clock{at: time.Date(2026, 12, 1, 9, 0, 0, 0, time.UTC)} }
func (c *clock) now() time.Time          { return c.at }
func (c *clock) advance(d time.Duration) { c.at = c.at.Add(d) }

func newTestBreaker() (*Breaker, *clock) {
	clock := newClock()
	return &Breaker{now: clock.now}, clock
}

// failTimes records `n` failures, each taking a fresh probe slot if the circuit is open.
func failTimes(t *testing.T, breaker *Breaker, n int) {
	t.Helper()
	for range n {
		if !breaker.Allow() {
			t.Fatalf("the circuit refused a request before %d failures", n)
		}
		breaker.Record(true)
	}
}

func TestTheCircuitOpensOnTheFifthFailure(t *testing.T) {
	breaker, _ := newTestBreaker()

	for i := 1; i <= breakerFailures-1; i++ {
		if !breaker.Allow() {
			t.Fatalf("the circuit opened after %d failure(s), before the %d it is configured for",
				i, breakerFailures)
		}
		breaker.Record(true)
	}
	if breaker.State() != "closed" {
		t.Fatalf("state after %d failures is %q, want closed", breakerFailures-1, breaker.State())
	}

	if !breaker.Allow() {
		t.Fatal("the fifth failure's request was refused before it was recorded")
	}
	breaker.Record(true)

	if breaker.State() != "open" {
		t.Fatalf("state after %d failures is %q, want open", breakerFailures, breaker.State())
	}
	if breaker.Allow() {
		t.Fatal("an open circuit allowed a request")
	}
}

func TestFailuresOutsideTheWindowDoNotAccumulate(t *testing.T) {
	// Four failures, a quiet ten seconds, four more: an upstream that fails once every few
	// seconds is degraded, not down, and must not trip the breaker.
	breaker, clock := newTestBreaker()

	failTimes(t, breaker, breakerFailures-1)
	clock.advance(breakerWindow + time.Second)
	failTimes(t, breaker, breakerFailures-1)

	if breaker.State() != "closed" {
		t.Fatalf("state is %q with only %d failures inside the window, want closed",
			breaker.State(), breakerFailures-1)
	}
}

func TestTheCircuitHalfOpensAfterTheCoolOffAndClosesOnSuccess(t *testing.T) {
	breaker, clock := newTestBreaker()
	failTimes(t, breaker, breakerFailures)

	clock.advance(breakerCoolOff - time.Second)
	if breaker.Allow() {
		t.Fatal("the circuit allowed a request before the cool-off elapsed")
	}

	clock.advance(time.Second)
	if breaker.State() != "half-open" {
		t.Fatalf("state after the cool-off is %q, want half-open", breaker.State())
	}
	if !breaker.Allow() {
		t.Fatal("the half-open circuit refused the probe")
	}
	// Exactly one probe: a second request in the same instant waits.
	if breaker.Allow() {
		t.Fatal("the half-open circuit allowed a second probe before the first reported")
	}

	breaker.Record(false)
	if breaker.State() != "closed" {
		t.Fatalf("state after a successful probe is %q, want closed", breaker.State())
	}
	if !breaker.Allow() {
		t.Fatal("a closed circuit refused a request")
	}
}

func TestAFailedProbeReopensTheCircuitForAnotherCoolOff(t *testing.T) {
	breaker, clock := newTestBreaker()
	failTimes(t, breaker, breakerFailures)
	clock.advance(breakerCoolOff)

	if !breaker.Allow() {
		t.Fatal("no probe was allowed after the cool-off")
	}
	breaker.Record(true)

	if breaker.State() != "open" {
		t.Fatalf("state after a failed probe is %q, want open", breaker.State())
	}
	clock.advance(breakerCoolOff - time.Second)
	if breaker.Allow() {
		t.Fatal("a failed probe did not restart the cool-off")
	}
}

func TestASuccessInAClosedCircuitClearsNothingThatMatters(t *testing.T) {
	// A success does not reset the failure count — a service that fails four times and
	// succeeds once is still failing — but it also does not add to it.
	breaker, _ := newTestBreaker()

	failTimes(t, breaker, breakerFailures-1)
	if !breaker.Allow() {
		t.Fatal("closed circuit refused a request")
	}
	breaker.Record(false)

	if !breaker.Allow() {
		t.Fatal("closed circuit refused a request after a success")
	}
	breaker.Record(true)
	if breaker.State() != "open" {
		t.Fatalf("state is %q; %d failures should still open the circuit", breaker.State(),
			breakerFailures)
	}
}
