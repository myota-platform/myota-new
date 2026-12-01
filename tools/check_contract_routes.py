#!/usr/bin/env python3
"""Every operation the contract declares must have a route that serves it.

    python3 tools/check_contract_routes.py            # check
    python3 tools/check_contract_routes.py --update    # rewrite the gap list

An API-first project fails in a particular way: the contract is written first, the
service catches up, and nothing notices which operations never caught up. A reader presses
"Try it" in the playground and gets a 404 from a document that swore the endpoint exists.

This compares, per service, the operations in `contracts/<service>.openapi.yaml` with the
routes the router declares, and fails on a declared operation nothing serves.

## How a declared path is matched

By the router's own rules, not by string equality:

  - `{param}` names are normalised, because the router writes `{entity_id}` and the
    contract writes `{entityId}`. Comparing the names would report 21 false positives.
  - **A routed parameter segment matches any literal.** `GET /v1/awards/{id}` really does
    serve `GET /v1/awards/mine` — `activity` dispatches `/v1/awards/mine` and
    `/v1/awards/{awardId}/progress` from two patterns because Go's mux refuses two
    overlapping ones. A diff that compared segment text would call all of those missing.

Anything left over is a genuine gap.

## The gap list is a ratchet

`tools/contract_route_gaps.txt` holds the operations that are declared and not routed, one
per line with the reason and the chunk that owns it. It is a decision, in a file, in review:

  - a declared operation that is **not** in the list fails the build, so a new contract
    operation cannot ship without a route or an explicit entry;
  - an entry that is **now routed** also fails the build, so the list can only shrink. A
    stale exception is how a ratchet becomes a permanent excuse.

`--update` rewrites the file from the current state and is deliberately not something the
build runs: the file is edited by a person who is making the decision.
"""

from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

import yaml

REPO_ROOT = Path(__file__).resolve().parent.parent
CONTRACTS = REPO_ROOT / "contracts"
GAPS = REPO_ROOT / "tools" / "contract_route_gaps.txt"

# The HTTP methods a contract path can declare, and the words the routers use for them.
METHODS = ("get", "post", "put", "patch", "delete", "head", "options")

# One entry per service: where its contract is and which source trees hold its router.
SERVICES = {
    "core": {
        "contract": CONTRACTS / "core.openapi.yaml",
        "rust": [REPO_ROOT / "apps" / "core" / "src"],
    },
    "geodata": {
        "contract": CONTRACTS / "geodata.openapi.yaml",
        "rust": [REPO_ROOT / "apps" / "geodata" / "src"],
    },
    "activity": {
        "contract": CONTRACTS / "activity.openapi.yaml",
        "go": [REPO_ROOT / "apps" / "activity"],
    },
}

PARAM = re.compile(r"\{[^}]*\}")
# `mux.Handle("GET /v1/activations", …)` and `mux.HandleFunc("GET /healthz", …)`.
GO_ROUTE = re.compile(r'mux\.Handle(?:Func)?\(\s*"([A-Z]+)\s+(/[^"]*)"')


def normalise(path: str) -> str:
    """Strip the parameter *names* and any trailing slash.

    `/v1/entities/{entityId}` and `/v1/entities/{entity_id}` are the same route to every
    router in this repository, and the contract and the code use different conventions.
    """
    trimmed = path.strip().rstrip("/")
    return PARAM.sub("{}", trimmed) or "/"


def declared(contract: Path) -> set[tuple[str, str]]:
    """The `(METHOD, path)` pairs a contract declares."""
    document = yaml.safe_load(contract.read_text(encoding="utf-8"))
    operations: set[tuple[str, str]] = set()
    for path, item in (document.get("paths") or {}).items():
        for method in item:
            if method.lower() in METHODS:
                operations.add((method.upper(), normalise(path)))
    return operations


def rust_routes(root: Path) -> set[tuple[str, str]]:
    """`(METHOD, path)` from `.route("…", get(handler).post(handler))` calls.

    Scanned with balanced parentheses rather than a line regex: rustfmt wraps a long
    `.route(...)` across lines and a line-oriented parse would silently miss those, which
    is the failure mode this tool exists to catch.
    """
    routes: set[tuple[str, str]] = set()
    for source in sorted(root.rglob("*.rs")):
        text = source.read_text(encoding="utf-8")
        for match in re.finditer(r"\.route\(", text):
            start = match.end() - 1
            depth = 0
            end = start
            for end in range(start, len(text)):
                if text[end] == "(":
                    depth += 1
                elif text[end] == ")":
                    depth -= 1
                    if depth == 0:
                        break
            call = text[start:end]
            literal = re.search(r'"([^"]*)"', call)
            if not literal:
                continue
            path = literal.group(1)
            for verb in re.findall(r"\b(" + "|".join(METHODS) + r")\s*\(", call):
                routes.add((verb.upper(), normalise(path)))
    return routes


def go_routes(root: Path) -> set[tuple[str, str]]:
    """`(METHOD, path)` from `mux.Handle("GET /v1/…", …)` calls, ignoring tests."""
    routes: set[tuple[str, str]] = set()
    for source in sorted(root.rglob("*.go")):
        if source.name.endswith("_test.go") or "/tests/" in source.as_posix():
            continue
        for method, path in GO_ROUTE.findall(source.read_text(encoding="utf-8")):
            routes.add((method.upper(), normalise(path)))
    return routes


def serves(routed: tuple[str, str], wanted: tuple[str, str]) -> bool:
    """Whether a router pattern serves a declared operation, by the router's rules.

    Segment counts must match and each routed segment must either be a parameter — which
    matches any literal — or be equal to the declared one. A routed *literal* never
    matches a declared parameter: `GET /v1/status` does not serve `GET /v1/{id}`.
    """
    method, path = routed
    wanted_method, wanted_path = wanted
    if method != wanted_method:
        return False
    if path == wanted_path:
        return True
    have = path.strip("/").split("/")
    need = wanted_path.strip("/").split("/")
    if len(have) != len(need):
        return False
    return all(h == "{}" or h == n for h, n in zip(have, need))


def gaps_for(service: str, spec: dict) -> tuple[set[tuple[str, str]], set[tuple[str, str]]]:
    """The declared operations and the ones nothing serves."""
    operations = declared(spec["contract"])
    routed: set[tuple[str, str]] = set()
    for root in spec.get("rust", []):
        routed |= rust_routes(root)
    for root in spec.get("go", []):
        routed |= go_routes(root)

    missing = {
        operation
        for operation in operations
        if not any(serves(path_and_method, operation) for path_and_method in routed)
    }
    return operations, missing


def read_gaps() -> dict[str, dict[tuple[str, str], str]]:
    """The committed gap list: service → (method, path) → reason."""
    listed: dict[str, dict[tuple[str, str], str]] = {name: {} for name in SERVICES}
    if not GAPS.exists():
        return listed
    for line in GAPS.read_text(encoding="utf-8").splitlines():
        stripped = line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        # `<service> <METHOD> <path> # reason`
        body, _, reason = stripped.partition("#")
        parts = body.split()
        if len(parts) != 3:
            raise SystemExit(f"{GAPS}: cannot parse {stripped!r}")
        service, method, path = parts
        if service not in listed:
            raise SystemExit(f"{GAPS}: unknown service {service!r}")
        listed[service][(method.upper(), normalise(path))] = reason.strip()
    return listed


def render_gaps(missing: dict[str, set[tuple[str, str]]], previous: dict) -> str:
    """The gap file, keeping the reason a person wrote for an entry that is still open."""
    lines = [
        "# Operations the contract declares and no route serves.",
        "#",
        "# One line per gap: `<service> <METHOD> <path> # reason, and who owns it`.",
        "# `tools/check_contract_routes.py` fails the build when a declared operation is",
        "# missing from this file, and when an entry here has started being routed — the",
        "# list can only shrink. Regenerate with `--update` after deciding what a line means;",
        "# never to make a build pass.",
        "#",
        f"# {sum(len(v) for v in missing.values())} gap(s).",
        "",
    ]
    for service in SERVICES:
        operations = sorted(missing.get(service, set()))
        if not operations:
            continue
        lines.append(f"## {service}")
        for method, path in operations:
            reason = previous.get(service, {}).get((method, path), "TODO: name the chunk that owns it")
            lines.append(f"{service} {method} {path} # {reason}")
        lines.append("")
    return "\n".join(lines)


def check() -> int:
    listed = read_gaps()
    problems: list[str] = []
    summary: list[str] = []

    for service, spec in SERVICES.items():
        operations, missing = gaps_for(service, spec)
        known = listed.get(service, {})
        new = sorted(missing - set(known))
        stale = sorted(set(known) - missing)
        summary.append(
            f"{service:9} declared {len(operations):3}  missing {len(missing):3}  "
            f"listed {len(known):3}"
        )
        for method, path in new:
            problems.append(
                f"{service}: {method} {path} is declared and not routed, and not in "
                f"{GAPS.relative_to(REPO_ROOT)}"
            )
        for method, path in stale:
            problems.append(
                f"{service}: {method} {path} is in {GAPS.relative_to(REPO_ROOT)} but is now "
                f"routed — remove the line"
            )

    print("\n".join(summary))
    if problems:
        print()
        for problem in problems:
            print(f"error  {problem}")
        return 1
    print("\nOK: every declared operation is routed or listed with a reason")
    return 0


def update() -> int:
    previous = read_gaps()
    missing: dict[str, set[tuple[str, str]]] = {}
    for service, spec in SERVICES.items():
        _, service_missing = gaps_for(service, spec)
        missing[service] = service_missing
    GAPS.write_text(render_gaps(missing, previous), encoding="utf-8")
    total = sum(len(value) for value in missing.values())
    print(f"wrote {GAPS.relative_to(REPO_ROOT)}: {total} gap(s)")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--update",
        action="store_true",
        help="rewrite the gap list from the current routers (a person decides the reasons)",
    )
    arguments = parser.parse_args()
    return update() if arguments.update else check()


if __name__ == "__main__":
    sys.exit(main())
