# Decision records

Architecture Decision Records for MyOTA. One file per decision, numbered
sequentially, never renumbered and never deleted — a superseded ADR stays and
points at its replacement.

## What an ADR is for

A decision that is expensive to reverse, or that a future contributor would
otherwise have to re-litigate from first principles. Concretely:

- a service, database, or module boundary
- a technology or framework choice
- a protocol or delivery guarantee
- a security or authentication model
- a deployment or secrets mechanism
- a stated visual or interaction language
- anything that contradicts an existing rule in [`AGENTS.md`](../../AGENTS.md)

A decision that only affects one function does not need an ADR. A decision that
someone will ask "why is it like this?" about in six months does.

## Status vocabulary

| Status | Means |
| --- | --- |
| **proposed** | Written down and open for objection. Not binding. Nothing should be built against it. |
| **accepted** | In force. `AGENTS.md` should encode it as a rule. |
| **superseded** | Replaced by a later ADR; the file states which. Kept for history. |
| **rejected** | Considered and declined; the reasoning is the value. |

Every ADR carries a **Provenance** line stating who decided and on what basis —
"directed" with the request quoted, or "proposed" with no approval recorded. That
line exists because "Status: accepted" is a claim, and a claim needs a source.
An ADR marked accepted with provenance "proposed" is a working assumption, and
saying so is more useful than rounding it up.

## Structure

```
# ADR-NNNN — Title

**Status:**     proposed | accepted | superseded | rejected · YYYY-MM-DD
**Provenance:** who decided, and on what basis
**Supersedes:** ADR-MMMM (only when applicable)

## Context        what situation forced a choice
## Decision       what was decided, in one paragraph a reader can act on
## Alternatives   what else was considered, and why it lost
## Consequences   what it gains, and what it costs — costs are mandatory
## Verification   how to check the decision is still true
```

The alternatives and consequences sections are the point. A decision record with
no alternatives is a press release; one with no costs is advocacy.

## The records

| ADR | Decision | Status |
| --- | --- | --- |
| [0001](0001-service-boundaries-follow-databases.md) | Service boundaries follow the databases; Identity and Programmes merge into `core` | accepted |
| [0002](0002-language-per-service.md) | Polyglot per service; Go everywhere as the escape hatch | accepted |
| [0003](0003-no-sealed-secrets.md) | No Sealed Secrets; SOPS with age instead | accepted |
| [0004](0004-drop-message-broker.md) | Remove the message broker; the outbox is the event log | accepted |
| [0005](0005-horizontal-scaling.md) | Every workload is horizontally scalable | accepted |
| [0006](0006-diagrams-as-code.md) | Mermaid projections over a Structurizr model | accepted |
| [0007](0007-ui-direction-organic.md) | The UI direction is 04‑Organic | accepted |
| [0008](0008-gateway-token-verification-keys.md) | The gateway verifies tokens with keys published by `core` | accepted |
| [0009](0009-three-buckets-per-environment.md) | Three buckets per environment, one credential per environment | accepted |
| [0010](0010-workspace-and-production-share-a-name.md) | The Fleet workspace and the production namespace are both `myota` | accepted |
| [0011](0011-chart-published-to-ghcr.md) | The chart is a published OCI artifact, pinned by version | accepted |
| [0012](0012-core-holds-the-keys.md) | `core` holds the token signing key and encrypts TOTP seeds | accepted |
| [0013](0013-service-to-service-authorisation.md) | Service-to-service authorisation is one decision endpoint | accepted |
| [0014](0014-programme-rules-are-a-catalogue.md) | Programme rules are composed from a catalogue, not free-form JSON | accepted |
| [0015](0015-mail-is-queued-and-has-two-transports.md) | Mail is queued, delivered by a worker, with an `smtp` and a test-only `maildrop` transport | accepted |
| [0016](0016-geodata-reads-the-public-catalogue.md) | `geodata` reads `core`'s public catalogue over HTTP, cached five minutes | accepted |
| [0017](0017-attribution-is-a-callsign-fact.md) | An activation is attributed through a callsign fact, not a scope decision | accepted |
| [0018](0018-awards-are-computed-from-the-log.md) | An award is computed from the log; a certificate is a record in object storage | accepted |
| [0019](0019-the-basemap-is-leaflet-over-tiles.md) | The basemap is Leaflet over a configured tile server | accepted |
| [0020](0020-backups-are-deferred-until-production.md) | The records-bucket backup is deferred until production is deployed, gated by a build check | accepted |
| [0021](0021-evidence-is-unencrypted-because-we-operate-the-store.md) | Evidence is stored unencrypted at rest, because we operate the object store | accepted |
| [0022](0022-refresh-reuse-grace-and-admin-lifetimes.md) | A replayed refresh token is theft after 15 s; admin sessions are 2 h idle / 7 d absolute | accepted |
| [0023](0023-totp-is-the-only-second-factor.md) | TOTP is the only second factor; the contract does not name passkeys until four preconditions hold | accepted |
| [0024](0024-a-grant-narrows-its-role.md) | A grant narrows its role's scopes and cannot widen them; the three dead narrowing columns are removed | accepted |
| [0025](0025-a-programme-change-is-one-event-with-a-revision.md) | A change to a programme's cached inputs is one event carrying a revision, not two events or none | accepted |
| [0026](0026-conflation-weights-are-per-category.md) | Conflation weights are per category with a per-programme override, owned by geodata | accepted |
| [0027](0027-a-remote-source-is-fetched-once.md) | A remote source is fetched once from an allowlisted host into the imports bucket, and the snapshot is what was fetched | accepted |
| [0028](0028-a-draft-programme-can-be-deleted-and-nothing-else-can.md) | A programme that never left draft can be deleted; every published programme is permanent and is archived instead | accepted |
| [0029](0029-a-stuck-release-is-cleared-by-a-watchdog.md) | A stuck Helm release is cleared by an in-cluster watchdog that deletes the pending record rather than rolling back | accepted |
| [0030](0030-the-age-recipient-is-rotated-before-production.md) | The age recipient is rotated before production is deployed; the gap is accepted until then and a build check expires the deferral | accepted |
| [0031](0031-the-administration-reads-split-their-scopes.md) | Reading the notification ledger is `audit.read`; changing mail delivery is `identity.admins.manage`; a redrive cannot reset the attempt ceiling | accepted |
| [0032](0032-a-participant-proposes-and-the-place-arrives-in-draft.md) | A participant proposes; approving is the transaction that applies it; and a place accepted from a proposal arrives `draft` | accepted |
| [0033](0033-a-place-can-be-written-corrected-and-published-by-hand.md) | A place can be written, corrected and published by hand; the write needs `geodata.import`, publication needs `geodata.review`, and an attachment lives in the content bucket | accepted |
| [0034](0034-a-schedule-is-a-row-and-a-tick.md) | A schedule is a row and a tick in the worker, claiming a slot through `ops.job`; only a remote source can be scheduled | accepted |
| [0035](0035-a-contact-is-corrected-directly-while-open.md) | A contact is corrected directly while its activation is open, by a recorded decision once closed; an approval re-evaluates and never revokes | accepted |
| [0036](0036-an-award-is-issued-on-evidence-and-there-is-no-queue.md) | An award is issued on evidence; there is no award-request administration surface and no waiting state a person can act on | accepted |
| [0037](0037-the-c4-model-is-published-as-a-built-site.md) | The C4 model is published as an image built from the DSL, browser-verified and digest-pinned, not as committed HTML | accepted |
| [0038](0038-the-relays-settings-are-configuration-and-its-password-is-a-secret.md) | The relay's settings are a ConfigMap and its password is the Secret's one key; an anonymous relay is a supported shape | accepted |

## Open items

None. Every record is accepted, and each is reflected in `AGENTS.md`.

## How they connect to `AGENTS.md`

An accepted ADR should be encoded as a rule in [`AGENTS.md`](../../AGENTS.md), and
the rule should link back. The mapping:

| ADR | AGENTS.md rule |
| --- | --- |
| 0001 | §2 Microservices |
| 0002 | §6 Technology |
| 0003 | §8 Deployment → configuration and secrets |
| 0004 | §3 Communication between services via pubsub |
| 0005 | §12 Horizontal scaling is a correctness property |
| 0006 | §13 Diagrams are part of the change |
| 0007 | §7 The UI style is 04‑Organic |
| 0008 | §1 API First · §9 Separate admin and participant surfaces |
| 0009 | §12 Horizontal scaling · object storage |
| 0010 | §8 Deployment · the workspace and production share a name |
| 0011 | §8 Deployment · the chart is published, not vendored |
| 0012 | §8 Deployment · token signing and MFA seeds |
| 0013 | §2 Microservices · authorisation is asked of `core` |
| 0014 | §20 Programme rules are composed from a catalogue |
| 0015 | §11 Email flows are security-critical |
| 0016 | §2 Microservices · the public catalogue is read, not projected |
| 0017 | §2 Microservices · attribution is checked, not assumed |
| 0018 | §2 Microservices · an award is computed, not approved |
| 0019 | §7 The UI style is 04‑Organic · the basemap is a dependency, configured once |
| 0020 | §8 Deployment · the records bucket is backed up before production can issue a certificate |
| 0021 | §8 Deployment · evidence is unencrypted at rest, and why that reverses |
| 0022 | §11 Email flows and sessions · a replayed refresh token is theft after the grace window |
| 0023 | §11 Email flows and sessions · TOTP is the only second factor the contract offers |
| 0024 | §2 Microservices · a grant narrows its role's scopes and can never widen them |
| 0025 | §2 Microservices · a programme change is one event carrying a revision |
| 0026 | §2 Microservices · conflation weights are per category, in geodata |
| 0027 | §2 Microservices · a remote import is fetched once, from an allowlisted host |
| 0028 | §2 Microservices · a draft programme can be deleted; a published one is archive-only |
| 0029 | §8 Deployment · a stuck release is cleared by a watchdog |
| 0030 | §8 Deployment · the age recipient is rotated before production |
| 0031 | §11 Email flows · the ledger is readable and a redrive cannot reset the ceiling |
| 0032 | §19 An import is staged · a participant proposes and the place arrives in draft |
| 0033 | §19 An import is staged · a place can be written and published by hand |
| 0034 | §19 An import is staged · a schedule is a row and a tick |
| 0035 | §21 The log is evidence · a contact is corrected directly while open |
| 0036 | §2 Microservices · an award is computed, not approved |
| 0037 | §8 Deployment · the model is published as a built site |
| 0038 | §11 Email flows · the relay's settings are configuration and its password is a secret |

`tools/check_adrs.py` verifies every ADR has the required sections, a valid
status, and a matching reference in `AGENTS.md`.
