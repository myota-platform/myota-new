#!/usr/bin/env python3
"""Check the console's Content-Security-Policy against the one foreign origin it may reach.

    python3 tools/check_csp.py

The console talks to two origins and no others: itself, and the object-storage host that
import uploads `PUT` to. The second one exists because file bytes never pass through the
API — the server mints a presigned URL and the browser sends the bytes straight to Silo
(`docs/architecture/object-storage.md`). A `connect-src 'self'` alone makes that request
impossible, and a browser reports it as "Failed to fetch" with no hint that a policy caused
it, which is how it was first found.

The check exists because the two ways this directive goes wrong are both silent:

1. **It widens.** `connect-src https:` or `*` lets an injected script send a session
   anywhere, which is the exact failure the directive is for. Widening is the kind of edit
   that looks like a fix for a CORS complaint.
2. **It drifts.** Silo's public hostname changes, the CSP keeps the old one, and the upload
   fails again — this time in an environment nobody re-tested.

So: exactly `'self'` plus one `https://` origin, and that origin's host must equal the
`signingEndpoint` the chart configures for geodata. A second Silo would have to be a
deliberate change to both, in one commit.

Exit status: 0 pass, 1 defect, 2 usage error.
"""

from __future__ import annotations

import re
import sys
from pathlib import Path
from urllib.parse import urlparse

import yaml

ROOT = Path(__file__).resolve().parent.parent
CONFIGS = {
    "admin": ROOT / "web" / "admin" / "nginx.conf",
}
# Where each console's storage endpoint is configured, as a dotted path into the bundle's
# values. The test environment is the one that is deployed; production shares the host.
ENDPOINTS = {
    "admin": (ROOT / "deploy" / "fleet" / "myota-test" / "values.yaml",
              ("services", "geodata", "storage", "signingEndpoint")),
}


def csp_of(config: Path) -> str | None:
    """The Content-Security-Policy value from an nginx config, or None."""
    for line in config.read_text(encoding="utf-8").splitlines():
        if "Content-Security-Policy" not in line or line.strip().startswith("#"):
            continue
        match = re.search(r'Content-Security-Policy\s+"([^"]+)"', line)
        if match:
            return match.group(1)
    return None


def directive(policy: str, name: str) -> list[str] | None:
    """The sources of one directive, or None when it is absent."""
    for part in policy.split(";"):
        fields = part.split()
        if fields and fields[0] == name:
            return fields[1:]
    return None


def endpoint_host(values: Path, path: tuple[str, ...]) -> str:
    """The host in a nested values file, e.g. services.geodata.storage.signingEndpoint."""
    document = yaml.safe_load(values.read_text(encoding="utf-8")) or {}
    node = document
    for key in path:
        if not isinstance(node, dict) or key not in node:
            raise KeyError(".".join(path))
        node = node[key]
    return urlparse(str(node)).hostname or ""


def check(name: str) -> list[str]:
    problems: list[str] = []
    config = CONFIGS[name]
    if not config.is_file():
        return [f"{config.relative_to(ROOT)} does not exist"]

    policy = csp_of(config)
    if policy is None:
        return [f"{config.relative_to(ROOT)} sets no Content-Security-Policy; the console "
                f"would run with no restriction on what a script may reach"]

    # Still restrictive everywhere it matters. `default-src 'self'` is what makes a
    # wildcard in one directive a smaller disaster than it would otherwise be.
    default = directive(policy, "default-src")
    if default != ["'self'"]:
        problems.append(
            f"default-src is {default!r}; it must stay 'self' so an unlisted directive "
            f"inherits the restriction"
        )
    if directive(policy, "script-src") != ["'self'"]:
        problems.append("script-src must stay 'self'")

    connect = directive(policy, "connect-src")
    if connect is None:
        problems.append("connect-src is absent; the console would inherit default-src and "
                        "the upload to storage would be refused")
        return problems

    wildcards = {"*", "https:", "http:", "data:", "'unsafe-inline'"}
    widened = sorted(set(connect) & wildcards)
    if widened:
        problems.append(
            f"connect-src names {widened}; a wildcard lets an injected script send a "
            f"session anywhere, which is what the directive exists to prevent"
        )

    foreign = [source for source in connect if source != "'self'"]
    if len(foreign) != 1:
        problems.append(
            f"connect-src names {foreign!r}; the console may reach exactly one foreign "
            f"origin — the object-storage host uploads go to"
        )
        return problems

    source = foreign[0]
    if not source.startswith("https://"):
        problems.append(f"the storage origin {source!r} is not https")
    if "*" in source:
        problems.append(f"the storage origin {source!r} is a pattern, not a host")

    values, path = ENDPOINTS[name]
    if not values.is_file():
        problems.append(f"{values.relative_to(ROOT)} does not exist; cannot check the host")
        return problems
    try:
        expected = endpoint_host(values, path)
    except KeyError:
        problems.append(f"{values.relative_to(ROOT)} has no {'.'.join(path)}")
        return problems

    actual = urlparse(source).hostname or ""
    if actual != expected:
        problems.append(
            f"the console allows {actual!r} but the chart configures {expected!r} as the "
            f"storage endpoint; an upload would be refused by the browser and the console "
            f"would report only 'Failed to fetch'"
        )
    return problems


def main() -> int:
    failures = 0
    for name in sorted(CONFIGS):
        problems = check(name)
        if problems:
            failures += 1
            print(f"FAIL  {name}")
            for problem in problems:
                print(f"      {problem}")
        else:
            policy = csp_of(CONFIGS[name]) or ""
            connect = " ".join(directive(policy, "connect-src") or [])
            print(f"ok    {name}: connect-src {connect}")
    if failures:
        return 1
    print("\nOK: each console reaches itself and the storage host, and nothing else")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
