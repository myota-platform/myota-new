#!/usr/bin/env python3
"""Check each front end's Referrer-Policy against the two things it has to do at once.

    python3 tools/check_referrer.py

Every front end here serves two requirements that pull in opposite directions:

  * **A tile server that refuses anonymous clients.** `libs/ui-map/tiles.json` names
    `tile.openstreetmap.org`, whose usage policy says: "Do not set a restrictive
    Referrer-Policy that prevents the Referer header being sent on requests to
    tile.openstreetmap.org." A policy that strips the header gets a 200 response whose body is a
    placeholder reading "403 Access blocked" — the failure is a map with no map on it, and the
    browser reports no error.

  * **A URL that must not leak.** The participant app's `/verify?token=…` and `/reset?token=…`
    carry single-use credentials in the query string. Whatever policy is served must never send
    a path or a query to another origin.

`strict-origin` satisfies both: the origin goes out, the path and query never do. `no-referrer`
satisfies the second requirement and breaks the first, which is the defect this check exists to
catch — it was the value served by both apps until P8/A14.

Two ways it goes wrong, both silent:

1. **Too strict.** `no-referrer` or `same-origin`: every tile is a blocked placeholder, and the
   page looks like an empty map rather than a policy failure.
2. **Too loose.** `unsafe-url` or `no-referrer-when-downgrade`: the full URL — token and all —
   is sent to the tile server and to anything else the page reaches.

Exit status: 0 pass, 1 defect, 2 usage error.
"""

from __future__ import annotations

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

CONFIGS = {
    "admin": ROOT / "web" / "admin" / "nginx.conf",
    "participant": ROOT / "web" / "participant" / "nginx.conf",
}

# What a cross-origin https request carries, per policy. The column that matters is the second:
# whether the tile server sees a Referer at all.
#
# `origin` and `origin-when-cross-origin` send only the origin cross-origin but are not in the
# allow-list: `origin` also sends the origin on a downgrade, which is pointless exposure, and
# `origin-when-cross-origin` sends the full URL same-origin. `strict-origin` is the tightest
# policy that still gives the tile server what it needs.
ALLOWED = {"strict-origin"}

# Named so the failure says what the policy does rather than only that it is not allowed.
REJECTED = {
    "no-referrer": "sends no Referer at all, so the tile server blocks every request "
                   "(\"403 Access blocked\")",
    "same-origin": "sends no Referer cross-origin, so the tile server blocks every request",
    "unsafe-url": "sends the full URL — including a token in the query string — to every origin",
    "no-referrer-when-downgrade": "sends the full URL cross-origin on https, including any "
                                  "token in the query string",
    "origin": "correct for the tiles, but also sends the origin on an https-to-http downgrade",
    "origin-when-cross-origin": "sends the full URL for same-origin requests, which for a "
                                "token URL is a header nothing here needs",
}


def policy_of(config: Path) -> str | None:
    """The Referrer-Policy value from an nginx config, or None when it sets none."""
    for line in config.read_text(encoding="utf-8").splitlines():
        stripped = line.strip()
        if stripped.startswith("#") or "Referrer-Policy" not in stripped:
            continue
        match = re.search(r'Referrer-Policy\s+"([^"]+)"', stripped)
        if match:
            return match.group(1).strip().lower()
    return None


def verdict(policy: str) -> str | None:
    """None when the policy is acceptable, otherwise the reason it is not."""
    if policy in ALLOWED:
        return None
    if policy in REJECTED:
        return f"{policy!r} {REJECTED[policy]}"
    return f"{policy!r} is not a policy this check knows; use one of {sorted(ALLOWED)}"


def check(name: str) -> list[str]:
    config = CONFIGS[name]
    if not config.is_file():
        return [f"{config.relative_to(ROOT)} does not exist"]

    policy = policy_of(config)
    if policy is None:
        return [
            f"{config.relative_to(ROOT)} sets no Referrer-Policy; the browser default sends "
            f"the full URL cross-origin, which is a token leak rather than a blocked map"
        ]

    reason = verdict(policy)
    if reason is None:
        return []
    return [
        f"{config.relative_to(ROOT)} serves Referrer-Policy: {reason}. The tile server needs "
        f"the origin; the email tokens need the path and query to stay home. "
        f"'strict-origin' is both."
    ]


def main(argv: list[str]) -> int:
    if argv[1:] and argv[1] not in {"--check", "-v"}:
        print(__doc__)
        return 2

    failures = 0
    for name in sorted(CONFIGS):
        problems = check(name)
        if problems:
            failures += 1
            print(f"FAIL  {name}")
            for problem in problems:
                print(f"      {problem}")
        else:
            print(f"ok    {name}: Referrer-Policy: {policy_of(CONFIGS[name])}")

    if failures:
        return 1
    print(
        "\nOK: each app sends the origin to the tile server and nothing more to anyone else"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
