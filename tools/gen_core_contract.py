#!/usr/bin/env python3
"""Generate the contract a service serves at `/internal/openapi.json`.

    python3 tools/gen_core_contract.py                     # core's asset
    python3 tools/gen_core_contract.py --check             # fail when it is stale
    python3 tools/gen_core_contract.py --service geodata   # another service
    python3 tools/gen_core_contract.py --check --all       # every service

The file keeps its `gen_core_contract` name because that is what the repository's
documentation refers to; it now generates every service's embedded document, so adding a
service is one entry in `SERVICES` rather than a second script that drifts.

## Why an asset rather than the YAML at runtime

`tools/compose_contracts.py --fetch core=<url>` fetches the live document and
compares it with the committed one, and it parses the response as JSON. `core` could
parse YAML at startup and re-serialise it, but that is a YAML dependency in the
service for a document that never changes between builds. Converting it once, here,
keeps the service to `serde_json` and makes the conversion visible in a diff.

## Why the document is not rewritten

The output is the YAML document converted to JSON with keys in their original order,
and the external `$ref: '../shared/components.yaml#…'` values are left alone. The
composer resolves those itself; a service that inlined them would disagree with the
document the composer reads from disk, and `--check` compares the two.

`make checks-contracts` runs `--check`, so a contract edit without regenerating fails
the gate rather than shipping a service that serves last week's document.
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

import yaml

REPOSITORY_ROOT = Path(__file__).resolve().parent.parent

# Service → (contract, embedded asset). One entry per service that serves its own document.
SERVICES = {
    "core": ("contracts/core.openapi.yaml", "apps/core/assets/openapi.json"),
    "geodata": ("contracts/geodata.openapi.yaml", "apps/geodata/assets/openapi.json"),
    # Go's `go:embed` cannot reach outside the module, so this asset lives inside it. The
    # generated file is what `//go:embed` reads; the YAML stays the source of truth.
    "activity": ("contracts/activity.openapi.yaml", "apps/activity/internal/api/openapi.json"),
}


def render(service: str) -> str:
    """The document as JSON, two-space indented, with a trailing newline."""
    source = REPOSITORY_ROOT / SERVICES[service][0]
    document = yaml.safe_load(source.read_text(encoding="utf-8"))
    return json.dumps(document, indent=2, ensure_ascii=False, sort_keys=False) + "\n"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--check", action="store_true", help="fail when the asset is stale")
    parser.add_argument("--service", default="core", choices=sorted(SERVICES), help="which service")
    parser.add_argument("--all", action="store_true", help="every service in SERVICES")
    arguments = parser.parse_args()

    services = sorted(SERVICES) if arguments.all else [arguments.service]
    for service in services:
        status = check_or_write(service, arguments.check)
        if status != 0:
            return status
    return 0


def check_or_write(service: str, check: bool) -> int:
    source = REPOSITORY_ROOT / SERVICES[service][0]
    asset = REPOSITORY_ROOT / SERVICES[service][1]

    if not source.is_file():
        print(f"error: {source} does not exist", file=sys.stderr)
        return 2

    rendered = render(service)

    if check:
        if not asset.is_file():
            print(f"STALE {asset.relative_to(REPOSITORY_ROOT)} does not exist", file=sys.stderr)
            print(f"Run: python3 tools/gen_core_contract.py --service {service}", file=sys.stderr)
            return 1
        if asset.read_text(encoding="utf-8") != rendered:
            print(f"STALE {asset.relative_to(REPOSITORY_ROOT)} does not match {source.name}", file=sys.stderr)
            print(f"Run: python3 tools/gen_core_contract.py --service {service}", file=sys.stderr)
            return 1
        print(f"ok    {asset.relative_to(REPOSITORY_ROOT)} matches {source.name}")
        return 0

    asset.parent.mkdir(parents=True, exist_ok=True)
    asset.write_text(rendered, encoding="utf-8")
    operations = sum(
        1
        for path in yaml.safe_load(rendered).get("paths", {}).values()
        for method in path
        if method in {"get", "post", "put", "patch", "delete"}
    )
    print(f"wrote {asset.relative_to(REPOSITORY_ROOT)} ({operations} operation(s))")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
