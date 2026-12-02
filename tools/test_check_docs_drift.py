#!/usr/bin/env python3
"""The rules `tools/check_docs_drift.py` decides by, as a test.

    python3 tools/test_check_docs_drift.py

The checker is a set of heuristics, and every one of them was wrong in its first
version: a path pattern that could not see `` `POST /v1/...` ``, a denial window wide
enough to hide a real finding behind an unrelated "not", and a job-kind pattern that
read `entity.published` (an event) and `entity.programme_id` (a column) as kinds.

So the heuristics are asserted here, one row each, rather than trusted. A rule that
stops working turns this red, and the usual cause is somebody widening a pattern to
silence one finding.
"""

from __future__ import annotations

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from check_docs_drift import (  # noqa: E402
    DENIAL,
    JOB_CONTEXT,
    JOB_KIND,
    PATH_IN_BACKTICKS,
    normalise,
)

# (line, expected paths) — the pattern must see a path written either way, and must not
# see one that is not a path.
PATH_TABLE = [
    ("Awards are served at `/v1/awards/mine`.", ["/v1/awards/mine"]),
    ("`POST /v1/auth/register` creates the account.", ["/v1/auth/register"]),
    ("`GET /v1/entities/{entityId}` reads one.", ["/v1/entities/{entityId}"]),
    ("The playground lives at `/docs`.", []),
    ("A dotted name like `entity.published` is not a path.", []),
    ("Two paths: `/v1/a` and `/v1/b`.", ["/v1/a", "/v1/b"]),
]

# (line, is a denial?) — a sentence about what is absent must be recognised, and a
# sentence asserting a thing must not be.
DENIAL_TABLE = [
    ("There is no `entity.delete` job.", True),
    ("`GET /v1/admin/award-requests` was removed.", True),
    ("The legacy system called it a session.", True),
    ("`POST /v1/auth/register` creates the account.", False),
    ("Nothing here is routed.", True),
]

# (line, kinds read) — a kind is only a kind when the line says so.
KIND_TABLE = [
    ("The job kind `import.preprocess` runs first.", ["import.preprocess"]),
    ("A `kind = entity.delete` row is never written.", ["entity.delete"]),
    ("`entity.published` is the event that tells activity.", []),
    ("Persisted in `entity.programme_id`.", []),
    ("`prune.rs` holds the SQL.", []),
]

# (input, normalised) — `…` and `**` mean "this prefix and below"; placeholders fold.
NORMALISE_TABLE = [
    ("/v1/entities/{entityId}", "/v1/entities/{}"),
    ("/v1/entities/{entityId}/", "/v1/entities/{}"),
    ("/v1/admin/...", "/v1/admin"),
    ("/v1/admin/**", "/v1/admin"),
    ("/v1/awards/mine?limit=2", "/v1/awards/mine"),
]


def main() -> int:
    failures = 0

    for line, expected in PATH_TABLE:
        found = [match.group(1) for match in PATH_IN_BACKTICKS.finditer(line)]
        if found != expected:
            failures += 1
            print(f"FAIL path   {line!r}: {found}, expected {expected}")

    for line, expected in DENIAL_TABLE:
        if bool(DENIAL.search(line)) != expected:
            failures += 1
            print(f"FAIL denial {line!r}: expected {expected}")

    for line, expected in KIND_TABLE:
        found = (
            [match.group(1) for match in JOB_KIND.finditer(line)]
            if JOB_CONTEXT.search(line)
            else []
        )
        if found != expected:
            failures += 1
            print(f"FAIL kind   {line!r}: {found}, expected {expected}")

    for raw, expected in NORMALISE_TABLE:
        if normalise(raw) != expected:
            failures += 1
            print(f"FAIL norm   {raw!r}: {normalise(raw)!r}, expected {expected!r}")

    if failures:
        print(f"\n{failures} heuristic(s) disagree with the table above")
        return 1

    total = len(PATH_TABLE) + len(DENIAL_TABLE) + len(KIND_TABLE) + len(NORMALISE_TABLE)
    print(f"OK: {total} heuristic case(s) decided as documented")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
