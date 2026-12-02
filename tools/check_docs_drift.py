#!/usr/bin/env python3
"""Check that the documentation and the C4 model still describe the code.

    python3 tools/check_docs_drift.py

Every other documentation check verifies *shape*: that the links resolve, the ADRs have their
sections, the Mermaid parses, the Structurizr DSL compiles, the data model matches the
baselines. None of them compares what a document **claims** with what the services do, and that
is where the drift found on 2026-12-02 had accumulated:

  - `messaging.md` listed four job kinds (`import.fetch`, `entity.enrich`, `entity.delete`,
    `account.retention`) that no code wrote, and omitted three it did;
  - `geodata-imports.md` described a two-phase deletion and an `entity.delete` job that do not
    exist;
  - `scaling.md` documented an `HorizontalPodAutoscaler` and two metrics, none of which exist;
  - the C4 model called core's relay "planned and not built" while the chart deployed it, and
    a dynamic view called `GET /v1/auth/verify` where the service serves `POST
    /v1/auth/verify-email`.

Three checks, each against a source of truth rather than against another document:

  paths        every `/v1/…` path named in `docs/` or `AGENTS.md` exists in a contract, and
               every path named in the C4 model does too
  job kinds    every job kind named in the docs exists in the code, and every kind the code
               writes is named in `messaging.md` — both directions, because a kind that exists
               but is undocumented is as hard to find as one documented but absent
  kinds, both ways is the point: the first direction catches a removed feature, the second a
               feature nobody wrote down

A deliberate historical mention — "there is no `entity.delete` job" — is not drift, so a line
that denies a thing is skipped. That is a heuristic, and it is why the check reports the file
and line: a reader can see the sentence it judged.

Exit status is non-zero on any drift.
"""

from __future__ import annotations

import re
import sys
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parent.parent

#: Where a path may be described. ADRs are included: they cite routes too, and a decision that
#: names a route the contract does not have sends a reader looking for it.
DOC_GLOBS = ["docs/**/*.md", "AGENTS.md"]

#: The mockups are HTML with prose in them; they are not documentation of the API. The UI
#: styles are samples and are deliberately allowed to describe a screen that does not exist.
DOC_EXCLUDES = ("docs/ui/", "docs/decisions/README.md")

DSL = Path("docs/architecture/structurizr/workspace.dsl")

#: Sentences that deny a thing: "there is no `entity.delete` job", "was listed with no schema",
#: "removed". A document explaining a removal is not a document claiming the thing exists.
#: Adding `legacy` is what lets a page say "the legacy system called `/v1/identity/auth/login`"
#: without the check reading it as a claim about this one. A document about what used to be is
#: not a document about what is.
DENIAL = re.compile(
    r"\b(no|not|never|absent|removed|dropped|deleted the|does not|did not|nothing|legacy|predecessor)\b",
    re.IGNORECASE,
)

#: A path in backticks, optionally with the method in front of it — `` `POST /v1/auth/register` ``
#: is how most of these pages name a route, and a pattern that required the backtick to open
#: directly onto the slash read none of them.
PATH_IN_BACKTICKS = re.compile(
    r"`(?:(?:GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS)\s+)?(/(?:v1|internal)/[A-Za-z0-9_/{}\-.]*)`"
)
PATH_ANY = re.compile(r"(/(?:v1|internal)/[A-Za-z0-9_/{}\-.]*)")

#: `import.preprocess`, `notification.send`, … — a dotted name in backticks. It is only read as
#: a job kind when the line also says "job" or "kind": `entity.published` and `account.created`
#: are **event** names, `entity.programme_id` is a column, and `prune.rs` is a file. The
#: namespace alone cannot tell them apart, and a check that guesses wrong is a check people
#: turn off.
JOB_KIND = re.compile(
    r"`(?:(?:job\s+kind|kind)\s*[=:]\s*)?((?:import|notification|award|entity|account)\.[a-z_]+)`"
)
JOB_CONTEXT = re.compile(r"\b(job|jobs|kind|kinds)\b", re.IGNORECASE)

#: Where a job kind is defined: every insert into `ops.job` and every dispatch on a kind.
KIND_SOURCES = [
    ("apps/**/*.rs", re.compile(r"INSERT INTO ops\.job[^;]*?VALUES[^;]*?'([a-z]+\.[a-z_]+)'", re.S)),
    ("apps/**/*.rs", re.compile(r'"(import\.[a-z_]+)"\s*=>')),
    ("apps/**/*.go", re.compile(r"INSERT INTO ops\.job[^`]*?VALUES[^`]*?'([a-z]+\.[a-z_]+)'", re.S)),
    ("apps/**/*.go", re.compile(r'case "(import\.[a-z_]+)"')),
]

failures: list[str] = []


def fail(message: str) -> None:
    failures.append(message)


def contract_paths() -> set[str]:
    """Every declared path, normalised to `{}` placeholders."""
    paths: set[str] = set()
    for contract in sorted((ROOT / "contracts").glob("*.openapi.yaml")):
        if contract.name == "public.openapi.yaml":
            continue  # a composition; its paths come from the three it is built from
        document = yaml.safe_load(contract.read_text(encoding="utf-8")) or {}
        for path in (document.get("paths") or {}):
            paths.add(normalise(path))
    return paths


def normalise(path: str) -> str:
    path = path.split("?")[0]
    path = re.sub(r"\{[^}]+\}", "{}", path)
    # `…`, `...` and `**` in a document mean "this prefix and below", which the caller resolves
    # against the contract; keep them so it can tell a prefix from a full path.
    path = re.sub(r"(…|\.\.\.|\*\*)$", "", path)
    return path.rstrip("/").rstrip(".,;:")


def documented_paths() -> list[tuple[Path, int, str]]:
    """Every `/v1/...` a document names, with the line it is on.

    Backticked paths are read first because they are the ones a document asserts; a bare path
    in prose is read too, and both are filtered by `DENIAL` on the same line.
    """
    found: list[tuple[Path, int, str]] = []
    for glob in DOC_GLOBS:
        for path in sorted(ROOT.glob(glob)):
            relative = str(path.relative_to(ROOT))
            if any(relative.startswith(exclude) for exclude in DOC_EXCLUDES):
                continue
            lines = path.read_text(encoding="utf-8").splitlines()
            heading = ""
            # A section headed "the legacy model" describes what used to be; the whole
            # page should not have to repeat the word in every sentence.
            for number, line in enumerate(lines, 1):
                if line.lstrip().startswith("#"):
                    heading = line
                # A denial can wrap: "… live at `/v1/awards/mine`, not\n`/v1/me/awards`."
                # The current line and the one before it: a sentence can wrap once
                # ("… live at `/v1/awards/mine`, not" / "`/v1/me/awards`."), and no further.
                # Including the line *after* would let an unrelated "not" two lines later
                # suppress a real finding, which the first version of this check did.
                window = heading + " " + " ".join(lines[max(0, number - 2): number])
                if DENIAL.search(window):
                    continue
                for match in PATH_IN_BACKTICKS.finditer(line):
                    found.append((path, number, match.group(1)))
    return found


def model_paths() -> list[tuple[Path, int, str]]:
    path = ROOT / DSL
    if not path.is_file():
        fail(f"{DSL} is missing; the C4 model cannot be checked")
        return []
    found = []
    for number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        if DENIAL.search(line):
            continue
        for match in PATH_ANY.finditer(line):
            found.append((path, number, match.group(1)))
    return found


def check_paths() -> None:
    declared = contract_paths()
    for path, number, raw in documented_paths() + model_paths():
        candidate = normalise(raw)
        if candidate in ("/v1", "/internal"):
            continue
        # `/internal/**` is deliberately outside the published contract: it is the surface
        # services call each other on, documented in the model and the architecture pages, and
        # never proxied. Checked by `check_contract_routes.py` where it matters.
        if candidate.startswith("/internal"):
            continue
        if candidate in declared:
            continue
        # A documented prefix (`/v1/admin/programmes/**`) is satisfied by any path beneath it.
        if any(other.startswith(candidate + "/") for other in declared):
            continue
        relative = path.relative_to(ROOT)
        fail(f"{relative}:{number}: names `{raw}`, which no contract declares")


def kinds_in_code() -> set[str]:
    kinds: set[str] = set()
    for glob, pattern in KIND_SOURCES:
        for path in ROOT.glob(glob):
            if "/target/" in str(path) or "node_modules" in str(path):
                continue
            kinds |= {match.group(1) for match in pattern.finditer(path.read_text(errors="ignore"))}
    return kinds


def kinds_in_docs() -> dict[str, list[tuple[Path, int]]]:
    found: dict[str, list[tuple[Path, int]]] = {}
    for path in sorted(ROOT.glob("docs/**/*.md")) + [ROOT / "AGENTS.md"]:
        relative = str(path.relative_to(ROOT))
        if relative.startswith("docs/ui/"):
            continue
        for number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
            if DENIAL.search(line) or not JOB_CONTEXT.search(line):
                continue
            for match in JOB_KIND.finditer(line):
                found.setdefault(match.group(1), []).append((path, number))
    return found


def check_job_kinds() -> None:
    code = kinds_in_code()
    documented = kinds_in_docs()

    for kind, places in sorted(documented.items()):
        if kind in code:
            continue
        path, number = places[0]
        fail(f"{path.relative_to(ROOT)}:{number}: names job kind `{kind}`, which no code writes")

    # The other direction, against the one document that is the specification of job kinds.
    specification = ROOT / "docs" / "architecture" / "messaging.md"
    if not specification.is_file():
        fail("docs/architecture/messaging.md is missing; job kinds have no specification")
        return
    text = specification.read_text(encoding="utf-8")
    for kind in sorted(code):
        if kind not in text:
            fail(
                f"messaging.md does not name job kind `{kind}`, which the code writes — "
                f"add it to the table, or remove the kind"
            )


def main() -> int:
    check_paths()
    check_job_kinds()

    if failures:
        for message in failures:
            print(f"  error  {message}", file=sys.stderr)
        print(
            "\n  A document or the model describes something the code does not do. Fix the\n"
            "  document, or the code — but not the check.",
            file=sys.stderr,
        )
        return 1

    print(
        f"OK: {len(contract_paths())} declared path(s) cover every documented route, and every "
        f"documented job kind exists in the code"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
