# ADR-0017 — An activation is attributed through a callsign **fact**, not a scope decision

**Status:** accepted · 2026-11-27
**Provenance:** proposed — chosen while implementing chunk P5 (issue #20). The contract says
`ActivationCreate.callsign` is "a verified callsign belonging to the caller"; nothing in the
brief says who checks that, and the two obvious answers are both wrong for the reasons below.

## Context

An activation is an attribution: a log entry that says *this operator* worked *that place*.
`activity` owns the log. It does not own the answers to either half of the attribution:

- the account, and which callsigns it holds **verified**, are `core`'s;
- the place, and whether it is published, are `geodata`'s.

`activity` therefore has to ask two questions at activation start. The second has an obvious
home — `GET /v1/entities/{id}` is public and `geodata` answers `404` for anything unpublished.
The first does not, and the candidates were:

1. **Trust the request.** The client sends a callsign; take it. Every activation becomes
   attributable in name only, and nothing stops an operator logging a competitor's callsign.
2. **Ask `/internal/authorize`.** The one decision endpoint (ADR-0013). But that endpoint
   answers "may this account do X", and a participant holds **no roles** — the platform's
   participants are plain accounts with `aud: participant`, and `role_definition` has nothing
   for them. Asking it would refuse every activation, or force a fake scope onto every
   participant.
3. **A fact endpoint in `core`.** `POST /internal/callsigns/verify {accountId, callsign}` →
   `{verified: bool}`, service-token authenticated.

## Decision

**`core` answers one question about a callsign, and `activity` asks it before it writes an
activation.**

- `activity` verifies the caller's token itself — the gateway is not in the path of an
  internal call, and a service that trusts a proxy header is one deployment mistake from
  accepting anything.
- `POST /internal/callsigns/verify` answers `200` in every answered case. `verified: false`
  covers "no such callsign", "somebody else's", "retired" and "never verified" alike, because
  a caller that could tell them apart could use the endpoint to discover which callsigns exist.
- The comparison is case-insensitive: a callsign is written in capitals by convention and
  typed in whatever case the keyboard produced.
- The endpoint is a **fact**, not a decision, and lives beside `/internal/auth/jwks` and
  `/internal/token` rather than beside `/internal/authorize`. ADR-0013's rule — one endpoint
  decides authorisation — stands; this endpoint decides nothing.
- **A `false`, an unreachable `core`, or a missing service credential all refuse the start.**
  An activation whose attribution could not be checked is not written, and the caller is told
  to try again. Fail-closed, because the failure mode of fail-open is a log full of
  attributions nobody can stand behind.
- The place's name and elevation are captured from `geodata` **at start**, so renaming a park
  in 2027 does not rewrite a 2026 activation.

## Alternatives

- **Trust the request** — rejected: it makes the callsign field decorative.
- **A fake scope for participants** — rejected: it would put a role-shaped value on accounts
  that hold no roles, and the first implementation detail that consulted
  `effectiveScopes` would then have to special-case participants.
- **Ask `/v1/me/callsigns` with the caller's own token** — rejected: it makes `activity` a
  token-forwarding proxy, and the endpoint it would call is the participant surface of
  another service, which is exactly the composition the architecture forbids.
- **Cache the answer per account** — considered and not done. A callsign is checked once per
  activation start; caching would save a request per hill climb and add a staleness window in
  which a revoked callsign still attributes activations.

## Consequences

Gains:

- An activation cannot name a callsign the caller does not hold, verified — the property the
  contract claims and the one an award depends on.
- The check is one round trip, in the write path where a person is waiting anyway, and it is
  the same kind of call as the catalogue read beside it.

**Cost**

- **A second thing that can be down.** If `core` is unreachable, nobody can start an
  activation. That is a real availability cost and it is accepted deliberately: a logging
  screen that starts activations it cannot attribute is worse than one that says "try again
  in a moment".
- **Two cross-service calls at activation start**, where the architecture's list of permitted
  narrow calls had one at close. `docs/architecture/README.md` now lists them.
- **No cache**, so a participant who starts ten activations in a day makes ten calls.

## Verification

- `apps/core/tests/authority_flow.rs`: `the_callsign_question_answers_about_verified_callsigns_only`
  — verified, retired, unverified, another account's, an unknown account, and a participant
  token refused.
- `apps/activity/tests/flow_test.go`: `TestAnUnverifiedCallsignCannotAttributeAnActivation`
  (403, no row written) and `TestAnUnpublishedPlaceCannotBeActivated` (422).
- `python3 tools/check_diagrams.py` compiles the Structurizr model, which carries
  `activity -> core "Asks whether the caller holds a verified callsign"`.
