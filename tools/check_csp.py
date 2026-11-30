#!/usr/bin/env python3
"""Check each front end's Content-Security-Policy against the foreign origins it may reach.

    python3 tools/check_csp.py

Each app is a static tree behind a cookie, and each reaches exactly two kinds of foreign
origin, both deliberately:

  * **`connect-src`** — the object-storage host that import uploads `PUT` to. File bytes never
    pass through the API: the server mints a presigned URL and the browser sends the bytes
    straight to Silo (`docs/architecture/object-storage.md`). Only the console has one; the
    participant app talks to its own API and nothing else.
  * **`img-src`** — the raster tile server the basemap is drawn from (`libs/ui-map/tiles.json`).

The check exists because every way either directive goes wrong is silent:

1. **It widens.** `connect-src https:` or `img-src *` lets an injected element send a session
   anywhere, which is the exact failure the directive is for. Widening is the kind of edit
   that looks like a fix for a CORS complaint.
2. **It drifts.** Silo's public hostname changes, or the tile provider does, and the policy
   keeps the old host — the upload or the map fails in an environment nobody re-tested, with
   "Failed to fetch" or an empty grid as the only symptom.

So: `connect-src` is `'self'` plus at most one checked `https://` origin; `img-src` is
`'self'`, `data:`, and exactly the tile host that `libs/ui-map/tiles.json` configures.

Exit status: 0 pass, 1 defect, 2 usage error.
"""

from __future__ import annotations

import json
import re
import sys
from pathlib import Path
from urllib.parse import urlparse

import yaml

ROOT = Path(__file__).resolve().parent.parent

# The tile host every map is drawn from, in the file the front ends also read.
TILES = ROOT / "libs" / "ui-map" / "tiles.json"

# What each app may reach, per app rather than per rule: the participant app has no foreign
# connect origin at all, and encoding that as "a list of zero" is what makes the check able to
# say so.
APPS = {
    "admin": {
        "config": ROOT / "web" / "admin" / "nginx.conf",
        # A dotted path into the bundle's values, for the one connect-src origin.
        "storage": (
            ROOT / "deploy" / "fleet" / "myota-test" / "values.yaml",
            ("services", "geodata", "storage", "signingEndpoint"),
        ),
    },
    "participant": {
        "config": ROOT / "web" / "participant" / "nginx.conf",
        # No foreign connect origin: every fetch is same-origin `/v1/**`.
        "storage": None,
    },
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


def tile_host() -> str:
    """The tile server's host, from the file both front ends read."""
    document = json.loads(TILES.read_text(encoding="utf-8"))
    return urlparse(document["url"]).hostname or ""


def check_connect(name: str, policy: str) -> list[str]:
    """`connect-src`: `'self'`, plus one checked storage origin where the app has one."""
    problems: list[str] = []
    connect = directive(policy, "connect-src")
    if connect is None:
        return ["connect-src is absent; the app would inherit default-src and every API call "
                "would be refused"]

    wildcards = {"*", "https:", "http:", "data:", "'unsafe-inline'"}
    widened = sorted(set(connect) & wildcards)
    if widened:
        problems.append(
            f"connect-src names {widened}; a wildcard lets an injected script send a session "
            f"anywhere, which is what the directive exists to prevent"
        )

    foreign = [source for source in connect if source != "'self'"]
    storage = APPS[name]["storage"]

    if storage is None:
        if foreign:
            problems.append(
                f"connect-src names {foreign!r}; this app talks to its own origin only"
            )
        return problems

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

    values, path = storage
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


def check_img(name: str, policy: str, host: str) -> list[str]:
    """`img-src`: `'self'`, `data:`, and exactly the configured tile host.

    The tile host is checked against the tile file rather than merely allowed: a policy naming
    an old provider shows an empty map with no error a person could act on, which is the same
    class of silence this file exists to break.
    """
    problems: list[str] = []
    img = directive(policy, "img-src")
    if img is None:
        return ["img-src is absent; the basemap tiles would be refused and the map would be "
                "an empty grid"]

    wildcards = {"*", "https:", "http:"}
    widened = sorted(set(img) & wildcards)
    if widened:
        problems.append(
            f"img-src names {widened}; a wildcard lets an injected element load any URL, "
            f"including one that carries data out"
        )

    allowed = {"'self'", "data:"}
    foreign = [source for source in img if source not in allowed]
    if len(foreign) != 1:
        problems.append(
            f"img-src names {foreign!r}; it may name exactly one foreign origin — the tile "
            f"server the basemap is drawn from"
        )
        return problems

    source = foreign[0]
    if not source.startswith("https://"):
        problems.append(f"the tile origin {source!r} is not https")
    actual = urlparse(source).hostname or ""
    if actual != host:
        problems.append(
            f"{name} allows tiles from {actual!r} but libs/ui-map/tiles.json configures "
            f"{host!r}; the map would draw nothing and report no error"
        )
    return problems


def check(name: str) -> list[str]:
    config = APPS[name]["config"]
    if not config.is_file():
        return [f"{config.relative_to(ROOT)} does not exist"]

    policy = csp_of(config)
    if policy is None:
        return [f"{config.relative_to(ROOT)} sets no Content-Security-Policy; the app would "
                f"run with no restriction on what a script may reach"]

    # Still restrictive everywhere it matters. `default-src 'self'` is what makes a wildcard in
    # one directive a smaller disaster than it would otherwise be.
    if directive(policy, "default-src") != ["'self'"]:
        return [
            f"default-src is {directive(policy, 'default-src')!r}; it must stay 'self' so an "
            f"unlisted directive inherits the restriction"
        ]
    if directive(policy, "script-src") != ["'self'"]:
        return ["script-src must stay 'self'"]

    if not TILES.is_file():
        return [f"{TILES.relative_to(ROOT)} does not exist; cannot check the tile host"]

    return check_connect(name, policy) + check_img(name, policy, tile_host())


def main() -> int:
    failures = 0
    for name in sorted(APPS):
        problems = check(name)
        if problems:
            failures += 1
            print(f"FAIL  {name}")
            for problem in problems:
                print(f"      {problem}")
        else:
            policy = csp_of(APPS[name]["config"]) or ""
            connect = " ".join(directive(policy, "connect-src") or [])
            img = " ".join(directive(policy, "img-src") or [])
            print(f"ok    {name}: connect-src {connect}")
            print(f"          img-src {img}")
    if failures:
        return 1
    print(
        "\nOK: each app reaches itself, its storage host if it has one, and the configured "
        "tile server, and nothing else"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
