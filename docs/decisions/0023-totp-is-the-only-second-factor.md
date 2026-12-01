# ADR-0023 — TOTP is the only second factor; the contract does not name passkeys

**Status:** accepted · 2026-12-01
**Provenance:** directed — the user chose option **D** while working X11 (#33): remove `webauthn`
from the contract, record why, and open a successor issue whose entry criteria are the four
blockers below. The security argument in the issue was accepted as real; what was rejected was
implementing a passkey ceremony inside an issue whose job was to make the contract honest.

## Context

The contract declared three second-factor methods — `totp`, `webauthn`, `recovery_code` — in
`MfaChallenge.methods`, `MfaChallengeResponse.method` and `MfaEnrolRequest.method`. Only TOTP and
recovery codes were implemented, and a `webauthn` request was refused with a 400 saying it "was
not available yet". A client generated from the contract therefore rendered a button that could
never work, and an administrator reading the document would believe their console supported
passkeys.

Four facts decided the shape of the answer. All four were verified against the repository and
crates.io before the decision, not asserted from memory:

1. **The challenge response cannot carry an assertion.** `MfaChallengeResponse.code` is
   `minLength: 6, maxLength: 64` while its own description claimed it could hold "a WebAuthn
   assertion". An assertion is one to two kilobytes of base64url. The field contradicted its
   description, so *any* WebAuthn implementation required a contract change — this was not a
   matter of finishing an existing shape.
2. **`webauthn-rs` is blocked by the MSRV.** The latest stable, `0.6.2`, requires Rust 1.89;
   `0.5.5` requires 1.88; only `0.5.4` builds on this repository's `rust-version = "1.85"` and
   its `rust:1.85-bookworm` image. Implementing today means an exact pin (`=0.5.4`) that cannot
   take a patch release without an MSRV bump.
3. **It pulls OpenSSL into a service that has none.** `webauthn-rs-core` depends on `openssl`
   non-optionally, for attestation-certificate parsing, along with `x509-parser`, `der-parser`
   and `nom`. `apps/core/Dockerfile` says "CA certificates only: the service talks to PostgreSQL
   and to nothing else." That sentence would become false, and the runtime image grows `libssl3`.
4. **The schema holds one passkey per administrator.** `account_mfa` is keyed
   `(account_id, method)` and `secret_ref` is one sealed blob. One credential fits. "Laptop plus
   phone" — how passkeys are actually used — needs a table keyed by credential id, with
   `account_mfa` demoted to a flag. That is a migration, not a column edit.

The passkey is still the factor worth having: it is bound to an origin by the authenticator, and
administrators are the accounts worth phishing. The conclusion is about *sequencing*, not about
whether the factor matters.

A related dishonesty sat in the same response: `/v1/admin/auth/login` documented a `oneOf` whose
`authenticated` branch was unreachable, illustrated by an example titled "A passkey satisfied the
challenge during sign-in". `LoginOutcome::Authenticated` is reached from `complete_challenge` only,
so the login endpoint could never return it.

## Decision

**The contract offers `totp` and `recovery_code`, and it offers nothing at sign-in but a
challenge. Passkeys are recorded as a successor issue with named preconditions.**

- The enums in `MfaChallenge.methods`, `MfaChallengeResponse.method` and `MfaEnrolment.method`
  are `[totp, recovery_code]`; `MfaEnrolRequest.method` is `[totp]`, because a recovery code is
  issued *with* a factor rather than enrolled on its own.
- `/v1/admin/auth/login` answers `MfaChallenge` only — no `oneOf`, no unreachable branch. The
  session comes from `/v1/admin/auth/mfa/challenge`, so there is one path to a session and no
  branch in which a password alone produces a token. `AdminLoginResult` is removed as dead.
- `apps/core/src/auth/mfa_method.rs` holds **one list** that the code and the contract both use.
  `ChallengeMethod::parse` is the only way a request's method name becomes something the verifier
  matches on, and it can only return a variant of the enum — a name outside the list cannot reach
  a verifier. A unit test parses the embedded `assets/openapi.json` and asserts the served enums
  equal `ChallengeMethod::ALL` in both directions, so removing a method without editing the
  contract fails the build rather than a browser.
- The offered `methods` array in a challenge is now the accepted list *filtered by what the
  account has*, rather than a verbatim copy of database rows. A row the service cannot verify
  cannot become a button.
- `AuthError::UnsupportedMethod` is removed. With one list, "the contract names a method this
  chunk does not implement" is no longer a state the code can be in.

## Alternatives

- **Implement WebAuthn properly** (X11's option A). Rejected for *this* issue, not in principle:
  it needs a `webauthn-rs` version pinned behind the MSRV, OpenSSL in an image that has none, an
  `account_passkey` table, and an assertion shape in the contract. That is a chunk the size of
  A1, and A1's own issue named the risk: half a ceremony is a factor nobody can use.
- **Keep `webauthn` in the enum and mark it planned** (option C). Rejected: a client generated
  from the contract still renders the button, so it is the current dishonesty with a comment
  attached.
- **Leave the enum and change only the refusal message** (the state X11 found). Rejected: this is
  what the issue was filed about. A contract that names a method the service refuses is a
  document nobody can trust for the methods it *does* support.
- **Drop MFA to password-only for administrators until passkeys exist.** Rejected: a shared
  secret that can be phished is still far better than a password alone, and TOTP is what the
  recovery-code path already assumes.
- **Narrow only the challenge enum, leaving enrolment open.** Rejected: enrolment is the half
  that writes a row, so a `webauthn` enrolment would create a factor that sign-in then refuses —
  the worst of both.

## Consequences

Gains:

- The contract is true: every method it names is a method the service accepts, and a test fails
  the build if that stops being so.
- The login endpoint has no unreachable branch. There is one path to a session, and it runs
  through the second factor.
- An unknown method is a 400 returned **before** the attempt counter is touched, so a stale
  client costs nobody one of five attempts.

**Cost**

- **Administrators have a phishable factor.** TOTP is a shared secret typed into a page whose
  origin the person must judge, and administrators are the accounts worth phishing. This is
  accepted for as long as the four preconditions hold, in exchange for a contract that is true.
- **The console is less attractive to the operator** than a passkey would be, and there is no
  "sign in with Touch ID" story to tell. A deliberate trade, not an oversight.
- **Re-adding the factor is now someone's project**, with four named entry criteria, rather than
  a line in an enum. That friction is the point: the last attempt produced a promise without a
  ceremony.
- **`account_mfa` still admits a `webauthn` row** that nothing writes, because narrowing a
  `CHECK` only affects new databases and would have drifted from the running ones. The API is
  the gate; the baseline comment and `data-model.md` carry the reason.

## Verification

- `apps/core/src/auth/mfa_method.rs` unit tests parse the **embedded** `assets/openapi.json` and
  assert the served enums equal `ChallengeMethod::ALL` in both directions
  (`the_served_contract_names_exactly_the_methods_a_challenge_accepts`) and that enrolment offers
  only `totp` (`the_served_contract_offers_only_totp_for_enrolment`). Removing a method without
  editing the contract fails here.
- `method_names_are_read_leniently_but_never_invented` pins `parse("webauthn") == None` — the
  method stays unparseable, not merely unhandled.
- `apps/core/tests/auth_flow.rs`: `a_method_the_contract_does_not_offer_is_a_bad_request_and_costs_no_attempt`
  (the challenge does not offer it, the request is 400 `validation-failed` naming it, and a real
  code still answers afterwards) and `webauthn_cannot_be_enrolled`.
- `make checks-contracts` — the composed `public.openapi.yaml` and the service's embedded document
  are regenerated from the YAML, so the gate fails if either is stale.
- `make verify` → `verify: ok`.

## References

- X11 (#33) — the issue this closes.
- X24 (#54) — the successor issue, whose entry criteria are the four facts above.
- `docs/architecture/auth-model.md` — corrected: it previously claimed `totp-rs` and
  `webauthn-rs`, and the repository used neither.
