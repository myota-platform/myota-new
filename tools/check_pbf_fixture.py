#!/usr/bin/env python3
"""Check that a committed `.pbf` fixture still describes the `.osm` it was built from.

    python3 tools/check_pbf_fixture.py            # check (default)
    python3 tools/check_pbf_fixture.py --write    # regenerate the .pbf from the .osm
    python3 tools/check_pbf_fixture.py --fix      # same as --write

## Why this exists

A `.pbf` is binary, so a fixture committed as only a `.pbf` is a fixture nobody can read or
deliberately change — and one committed as only an `.osm` needs `osmium` on every machine that runs
the test, which turns a test into a test that skips. So both are committed:

  `apps/geodata/tests/fixtures/named_nodes.osm`      the source: reviewable, diffable
  `apps/geodata/tests/fixtures/named_nodes.osm.pbf`  the bytes the adapter is given

and this check is what keeps them saying the same thing. Without it the pair drifts silently: the
XML gets an extra node, the test still passes against the old binary, and the fixture stops being
the thing the file claims.

## Why it compares content and not bytes

PBF output embeds the writer's name and version in the file header, so two osmium releases (or the
same release on two machines) produce different bytes from identical data. A byte comparison would
fail on an osmium upgrade that changed nothing anyone cares about, which teaches people to
regenerate without reading — the opposite of the point. The comparison is therefore over OPL, the
line-oriented text form osmium writes for exactly this: stable, sorted, and identical across
versions for identical data.

## It needs osmium (`osmium-tool`)

Absent, the check prints a note and exits **0** rather than failing: the fixture is verified by the
Rust test on every machine (`cargo test --all`, no tooling), and this check is the extra guarantee
that runs where the tool exists — CI installs it for the geodata workflow. A missing tool must not
make an unrelated `make verify` red.

Exit status is non-zero when the pair disagrees, and on `--write` when osmium is missing (a
regeneration that cannot run must not report success).
"""

from __future__ import annotations

import argparse
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

REPOSITORY_ROOT = Path(__file__).resolve().parent.parent
FIXTURES = REPOSITORY_ROOT / "apps" / "geodata" / "tests" / "fixtures"

#: Every `*.osm.pbf` under the fixtures directory is checked against the `*.osm` beside it.
#: Discovered rather than listed, so a second fixture is covered by existing rather than by an
#: edit to this file — the failure mode of a hard-coded list is a new fixture nobody checks.
def pairs() -> list[tuple[Path, Path]]:
    return sorted(
        (pbf.with_suffix(""), pbf)  # named_nodes.osm.pbf → named_nodes.osm
        for pbf in FIXTURES.glob("*.osm.pbf")
    )


def osmium() -> str | None:
    return shutil.which("osmium")


def to_pbf(source: Path, destination: Path) -> None:
    """Convert one `.osm` XML to PBF, replacing `destination`."""
    command = ["osmium", "cat", str(source), "-o", str(destination), "--overwrite"]
    result = subprocess.run(command, capture_output=True, text=True)
    if result.returncode != 0:
        raise RuntimeError(f"osmium cat {source.name} failed: {result.stderr.strip()}")


def to_opl(pbf: Path, destination: Path) -> str:
    """Render a PBF as OPL text — the comparable form (see the module docstring)."""
    command = ["osmium", "cat", str(pbf), "-f", "opl", "-o", str(destination), "--overwrite"]
    result = subprocess.run(command, capture_output=True, text=True)
    if result.returncode != 0:
        raise RuntimeError(f"osmium cat -f opl {pbf.name} failed: {result.stderr.strip()}")
    return destination.read_text(encoding="utf-8")


def record_count(pbf: Path) -> int:
    """How many OSM objects the fixture holds, for the log line."""
    with tempfile.TemporaryDirectory() as scratch:
        return len(to_opl(pbf, Path(scratch) / "count.opl").splitlines())


def check_one(source: Path, pbf: Path) -> str | None:
    """Return a message when the pair disagrees, `None` when it agrees."""
    if not source.is_file():
        return (
            f"{pbf.name} has no {source.name} beside it. A PBF without its source is a binary "
            f"nobody can review; commit the .osm it was built from"
        )
    with tempfile.TemporaryDirectory() as scratch:
        scratch_path = Path(scratch)
        rebuilt = scratch_path / "rebuilt.pbf"
        to_pbf(source, rebuilt)
        # The header (writer, version) is compared away by rendering both to OPL; what is
        # compared is the data: node and way ids, coordinates, tags, order.
        rebuilt_opl = to_opl(rebuilt, scratch_path / "rebuilt.opl")
        committed_opl = to_opl(pbf, scratch_path / "committed.opl")
    if rebuilt_opl == committed_opl:
        return None

    rebuilt_lines = rebuilt_opl.splitlines()
    committed_lines = committed_opl.splitlines()
    detail = []
    for line in rebuilt_lines:
        if line not in committed_lines:
            detail.append(f"    only in {source.name}: {line}")
    for line in committed_lines:
        if line not in rebuilt_lines:
            detail.append(f"    only in {pbf.name}: {line}")
    if not detail:
        detail.append("    the same records, in a different order")
    return (
        f"{pbf.name} and {source.name} describe different data:\n"
        + "\n".join(detail[:20])
        + "\n  regenerate with: python3 tools/check_pbf_fixture.py --write"
    )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--check", action="store_true", help="compare the pairs (default)")
    parser.add_argument("--write", "--fix", dest="write", action="store_true",
                        help="regenerate every .pbf from its .osm")
    args = parser.parse_args()

    found = pairs()
    if not found:
        # No fixture is not a failure: this is a check about a pair, and the absence of both
        # halves is the state before the fixture exists, which the Rust test reports.
        print("OK: no .osm.pbf fixture to check")
        return 0

    tool = osmium()
    if tool is None:
        if args.write:
            print(
                "error: osmium is not installed, so the fixture cannot be regenerated "
                "(apt-get install osmium-tool)",
                file=sys.stderr,
            )
            return 1
        print(
            f"  note  osmium not installed — {len(found)} fixture pair(s) NOT compared.\n"
            f"        The adapter's test still runs these bytes; this check is the extra guarantee\n"
            f"        that the .pbf still matches its .osm. CI installs osmium-tool."
        )
        return 0

    problems = []
    for source, pbf in found:
        if args.write:
            to_pbf(source, pbf)
            print(f"wrote {pbf.relative_to(REPOSITORY_ROOT)} from {source.name}")
            continue
        message = check_one(source, pbf)
        if message:
            problems.append(message)
        else:
            print(f"OK: {pbf.name} matches {source.name} ({record_count(pbf)} record(s))")

    if problems:
        for message in problems:
            print(f"FAIL {message}", file=sys.stderr)
        return 1
    if args.write:
        print("ok  regeneration complete — commit the .pbf as well as the .osm")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
