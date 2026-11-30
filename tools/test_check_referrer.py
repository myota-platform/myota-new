#!/usr/bin/env python3
"""The table `tools/check_referrer.py` decides by, as a test.

    python3 tools/test_check_referrer.py

The checker's whole value is that `no-referrer` — the value both apps actually served until
P8/A14 — is refused, and that the policy which replaces it is accepted. That is a table, so it
is written as one. It also asserts the checker reads the real configs, so a rename of a file or
a header cannot leave the gate checking nothing and still printing OK.
"""

from __future__ import annotations

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from check_referrer import ALLOWED, CONFIGS, policy_of, verdict  # noqa: E402

# (policy, accepted?, why the answer is what it is)
TABLE = [
    ("strict-origin", True, "the policy both apps serve: origin only, still a Referer for tiles"),
    ("no-referrer", False, "the defect: strips the Referer, every tile is '403 Access blocked'"),
    ("same-origin", False, "also strips the Referer cross-origin"),
    ("unsafe-url", False, "sends the full token URL to the tile server"),
    ("no-referrer-when-downgrade", False, "sends the full URL cross-origin on https"),
    ("origin", False, "sends the origin on an https-to-http downgrade"),
    ("origin-when-cross-origin", False, "sends the full URL for same-origin requests"),
    ("nonsense-value", False, "not a policy at all"),
]


def main() -> int:
    failures = 0

    for policy, accepted, why in TABLE:
        reason = verdict(policy)
        if accepted and reason is not None:
            failures += 1
            print(f"FAIL  {policy!r} was refused but should be accepted ({why}): {reason}")
        elif not accepted and reason is None:
            failures += 1
            print(f"FAIL  {policy!r} was accepted but should be refused ({why})")

    # The gate is only real if it reads the files it names.
    for name, config in CONFIGS.items():
        if not config.is_file():
            failures += 1
            print(f"FAIL  {name}: {config} does not exist")
            continue
        served = policy_of(config)
        if served is None:
            failures += 1
            print(f"FAIL  {name}: {config.name} sets no Referrer-Policy")
        elif served not in ALLOWED:
            failures += 1
            print(f"FAIL  {name}: serves {served!r}, which the check would refuse")

    if failures:
        return 1
    print(f"OK: {len(TABLE)} polic{'y' if len(TABLE) == 1 else 'ies'} decided, and both apps serve a permitted one")
    return 0


if __name__ == "__main__":
    sys.exit(main())
