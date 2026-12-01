# ADR-0022 — A replayed refresh token is theft after fifteen seconds; admin sessions run longer

**Status:** accepted · 2026-12-01
**Provenance:** directed — the user chose option **B with a 15-second grace window** while working
X10 (#32), and in the same instruction: "make the admin session expiration longer, inactive 2
hours, absolute 7 days." Both are recorded here because the second is the security cost the
first partly pays for.

## Context

`auth_session` holds one `refresh_token_hash`. Rotation replaces it in place, so a replayed old
token matched nothing and was refused with a 401 — correct, and incomplete. The only signal that
a refresh token was **stolen** is the loser of a race presenting it. Without a record of what a
session has moved past, that signal produced a 401 and nothing else while the thief's session
kept working until it idled out.

The reason A1 did not close it: a browser with two tabs, or a request retried on a flaky mobile
connection, refreshes twice with one token. The second attempt is a replay through nobody's
fault, and revoking on every reuse would sign people out occasionally — which is a worse defect
than the gap it closes.

Separately, administrators work in shifts with a console open, and a thirty-minute idle timeout
meant signing in with a second factor several times an afternoon. The user asked for 2 h idle /
7 days absolute **for administrators**. Participant sessions keep 30 min / 8 h.

One fact made the second change smaller than it looks: `refresh_idle` and `refresh_absolute`
were **shared** by both audiences. Changing the defaults would have given every participant a
seven-day session too, so the change is per-audience by construction rather than by care.

## Decision

**A replay is a race inside fifteen seconds and theft after it; administrator sessions get their
own, longer lifetimes.**

- **`auth_session_rotation`** holds one row per hash a session has rotated away from —
  `(session_id, token_hash, rotated_at)`, append-only, `ON DELETE CASCADE` so deleting a session
  takes its history. Written in the same transaction as the rotation: a rotation that recorded
  the outgoing hash but not the new one would lock the session out, and the reverse would leave a
  replay indistinguishable from an unknown token.
- **After a failed lookup** — no open session holds the presented hash — the service asks whether
  a session has *moved past* it.
  - **Inside `CORE_REFRESH_REUSE_GRACE_SECONDS` (default 15)**: refuse with 401, do **not**
    revoke, record `auth.refresh_reuse_grace`. The client already holds the new cookie from
    whichever request won, so its next attempt succeeds and the person never notices.
  - **Outside it**: revoke the session, revoke the access tokens minted for it, record
    `auth.refresh_reuse`, answer 401. The victim is signed out too — that is the point: the two
    parties cannot be told apart, and only one of them is legitimate.
- **The grace window is measured in the database's clock** (`now() - rotated_at`), not the
  service's, so a skewed replica cannot widen it.
- **The grace window is not a retry.** A replay inside it gets 401 and no token (X10's option C,
  which would have handed an attacker a working token in the exact window the mechanism exists
  to catch, was rejected).
- **Lifetimes are per audience**, through one `Config::session_lifetimes(audience)`:

  | Audience | Idle | Absolute |
  | --- | --- | --- |
  | `admin` | 2 h | 7 days |
  | `participant` | 30 min | 8 h |
  | anything else | 30 min | 8 h |

  An unknown audience gets the **shorter** pair: a typo must not grant the long window.
- **The rotation's idle expiry is computed per the session's own audience**, in SQL
  (`CASE audience WHEN 'admin' THEN $4 ELSE $5 END`) rather than by a second read.

## Alternatives

- **Strict revocation on any reuse** (X10's option A). Rejected by the user, and on the merits:
  it signs people out for a browser race, which teaches them to ignore the one logout that
  matters.
- **Idempotent replay inside the window** (option C). Rejected: an attacker replaying within
  fifteen seconds gets a working token.
- **A longer window** (a minute, five minutes). Rejected: a stolen token stays useful for that
  long, and the race it covers lasts a request, not a minute.
- **Change the shared defaults** instead of adding per-audience values. Rejected: it would give
  participants a seven-day session, which nobody asked for and which the threat model does not
  want.
- **Keep the admin session at 30 min and say no.** Rejected by the decision: the 2 h/7 d window
  is the user's call, and the freshness rule below is what keeps it defensible.

## Consequences

Gains:

- A stolen refresh token is caught on first use outside the window, and the attacker's session
  dies with the victim's.
- Administrators stop re-authenticating several times an afternoon.
- A browser race costs one failed request that recovers on its own.

**Cost**

- **A seven-day administrator session is a seven-day window for a stolen cookie.** The
  mitigating control is unchanged and load-bearing: destructive operations require
  `fresh_until` — a password and a code within five minutes — so a stolen cookie grants reading
  and the non-destructive surface, not a role change or a deletion. The `__Host-` prefix, the
  short access-token lifetime (10 min) and the reuse revocation above are the rest.
- **One more table to prune.** `auth_session_rotation` is bounded by its sessions, but a
  seven-day absolute lifetime means history lives longer; X22 (#48) extends its retention rule to
  this table.
- **Fifteen seconds is a heuristic.** A browser that retries a refresh after more than fifteen
  seconds — a sleeping laptop, a tunnel — will be treated as theft and signed out. That is the
  failure direction chosen deliberately: an occasional forced re-login, not an occasional
  undetected theft.
- **A session whose refresh token is replayed while its owner is idle** is revoked at the
  database, but the user learns about it only at the next sign-in. No notification is sent — the
  notification pipeline exists (P1) but nothing wires security events to it.

## Verification

- `apps/core/tests/auth_flow.rs`: `replaying_a_rotated_token_after_the_grace_window_ends_the_session`
  (the replay is 401 **and** the newly issued token is 401 — the session is dead),
  `replaying_a_rotated_token_inside_the_grace_window_keeps_the_session` (401, then the rotated
  token still works), and `a_participant_reuse_outside_the_window_also_ends_the_session` (401 on
  the replay, the rotated token, and the access token).
- `apps/core/src/config.rs` unit tests: the four lifetimes and the grace window, and
  `session_lifetimes_are_chosen_by_audience` including the unknown-audience fallback.
- Live: a 15-second ageing is simulated by moving `rotated_at` back in the tests, because a test
  that sleeps fifteen seconds is a test people stop running.
