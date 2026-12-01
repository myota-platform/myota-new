#!/usr/bin/env python3
"""Copy the shared `ops` DDL into both language modules.

SQL is not language-specific, so the DDL is written once in `libs/ops/sql/` and
copied into each module, where `go:embed` and `include_str!` can reach it. A copy is
needed rather than a shared read because both embedding mechanisms are confined to
their own module directory.

    libs/ops/sql/NNN_*.sql  →  libs/ops/go/sql/NNN_*.sql
                            →  libs/ops/rust/sql/NNN_*.sql

and, for the migrations the chart's list names, into `deploy/myota/db/shared/`.

`--check` fails when a copy is stale, so the two implementations cannot be applying
different schemas. That is the one duplication in this library that would be silent:
a column added on one side would make the other side's queries fail at run time, in
production, on one service only.

The chart is the third place, for a different reason: the migration Job applies the SQL
from ConfigMaps rendered out of `deploy/myota/db/shared/`, not from the images. An ops
migration that reached the binaries but not the chart would be one the deployed databases
never received.

Usage:
    python3 tools/gen_ops_sql.py --write
    python3 tools/gen_ops_sql.py --check
"""

from __future__ import annotations

import argparse
import filecmp
import shutil
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
SOURCE = REPO_ROOT / "libs" / "ops" / "sql"
TARGETS = [
    REPO_ROOT / "libs" / "ops" / "go" / "sql",
    REPO_ROOT / "libs" / "ops" / "rust" / "sql",
]

# The chart is the third place, for a different reason: its migration Job applies SQL from
# ConfigMaps rendered out of `deploy/myota/db/shared/`, not from the images. An ops migration
# that reached the binaries but not the chart would be one the deployed databases never got.
#
# An **explicit map** rather than a whole-directory mirror, because that directory also holds
# files this generator does not own (`020_updated_at.sql` is a chart-level trigger). Mirroring
# the directory would delete them — which the first version of this did. Adding a migration to
# the chart is therefore a line here, visible in review.
CHART_MIRROR = {
    "001_ops_schema.sql": REPO_ROOT / "deploy" / "myota" / "db" / "shared" / "000_ops_schema.sql",
    "002_settled_events.sql": REPO_ROOT / "deploy" / "myota" / "db" / "shared" / "002_settled_events.sql",
}


def migrations() -> list[Path]:
    return sorted(SOURCE.glob("*.sql"))


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    action = parser.add_mutually_exclusive_group(required=True)
    action.add_argument("--write", action="store_true", help="refresh both copies")
    action.add_argument("--check", action="store_true", help="fail if a copy is missing or stale")
    args = parser.parse_args()

    files = migrations()
    if not files:
        print(f"  error  {SOURCE.relative_to(REPO_ROOT)} holds no migrations", file=sys.stderr)
        return 1

    if args.write:
        for target in TARGETS:
            target.mkdir(parents=True, exist_ok=True)
            for source in files:
                shutil.copyfile(source, target / source.name)
            # A file left behind after its source was renamed would be applied by one
            # language and not the other — worse than a missing file, because it looks
            # like a migration that exists.
            for present in sorted(target.glob("*.sql")):
                if present.name not in {source.name for source in files}:
                    present.unlink()
                    print(f"  removed stale {present.relative_to(REPO_ROOT)}")
        for name, destination in CHART_MIRROR.items():
            source = SOURCE / name
            if not source.is_file():
                print(f"  error  {source.relative_to(REPO_ROOT)} is named in CHART_MIRROR but "
                      f"does not exist", file=sys.stderr)
                return 1
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(source, destination)
        print(f"copied {len(files)} migration(s) into {len(TARGETS)} module(s) "
              f"and {len(CHART_MIRROR)} into the chart")
        return 0

    problems: list[str] = []
    for target in TARGETS:
        for source in files:
            copy = target / source.name
            shown = copy.relative_to(REPO_ROOT)
            if not copy.exists():
                problems.append(f"{shown} is missing")
            elif not filecmp.cmp(source, copy, shallow=False):
                problems.append(f"{shown} differs from {source.relative_to(REPO_ROOT)}")
        if target.exists():
            for present in sorted(target.glob("*.sql")):
                if present.name not in {source.name for source in files}:
                    problems.append(f"{present.relative_to(REPO_ROOT)} has no source in libs/ops/sql/")

    for name, destination in CHART_MIRROR.items():
        source = SOURCE / name
        if not source.is_file():
            problems.append(f"CHART_MIRROR names {name}, which libs/ops/sql/ does not hold")
        elif not destination.exists():
            problems.append(f"{destination.relative_to(REPO_ROOT)} is missing")
        elif not filecmp.cmp(source, destination, shallow=False):
            problems.append(f"{destination.relative_to(REPO_ROOT)} differs from "
                            f"{source.relative_to(REPO_ROOT)}")

    if problems:
        for problem in problems:
            print(f"  error  {problem}", file=sys.stderr)
        print("  hint   run 'python3 tools/gen_ops_sql.py --write'", file=sys.stderr)
        return 1

    print(f"OK: {len(files)} migration(s) identical in {len(TARGETS)} module(s), "
          f"{len(CHART_MIRROR)} mirrored into the chart")
    return 0


if __name__ == "__main__":
    sys.exit(main())
