#!/usr/bin/env python3
"""Fail the build when production lands without a backup of the records bucket.

    python3 tools/check_backup_gate.py

Issue #27 (X3) was **deferred on 2026-12-01**, not closed: `myota-prod-records` held a single
5-byte probe object, the cluster is one node with one `local-path` claim, and a backup
destination is a recurring bill that nobody had chosen. Deferring was the decision; forgetting
is not, and the issue's own words are the trigger — *"it becomes blocking the moment P6 issues
the first certificate, because from then on a disk loss is data loss for a real person."*

So this check is the mechanism that makes the deferral safe. It reads the repository, not the
cluster, because it runs in CI where there is no `kubectl` and no credentials — and that is
enough, because the thing that turns a test environment into one where real people earn real
certificates is **a production bundle being added**.

The gate:

  * No `deploy/fleet/myota/values.yaml` → production workloads do not exist yet, so nothing
    irreplaceable can be created there. The check passes and says what it is waiting for.
  * That file exists → production is being deployed, and the repository must then carry three
    things: a backup CronJob in the chart, a destination credential encrypted by SOPS beside
    the other secrets, and a documented restore procedure. If any is missing, this fails and
    names which.

ADR-0020 records the deferral and the four options that were weighed, so that whoever lands
the production bundle does not have to re-derive the choice — only make it.
"""

from __future__ import annotations

import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

PRODUCTION_VALUES = ROOT / "deploy" / "fleet" / "myota" / "values.yaml"
CHART = ROOT / "deploy" / "myota" / "templates"
SECRETS = ROOT / "deploy" / "myota" / "secrets"
ADR = ROOT / "docs" / "decisions" / "0020-backups-are-deferred-until-production.md"


def production_bundle_exists() -> bool:
    """Whether a production Fleet bundle has been added."""
    return PRODUCTION_VALUES.is_file()


def backup_cronjob() -> Path | None:
    """The chart's backup workload, whatever it ends up being named."""
    for pattern in ("cronjob-backup*.yaml", "cronjob-*.yaml"):
        for candidate in sorted(CHART.glob(pattern)):
            if "backup" in candidate.name or "restic" in candidate.name or "rclone" in candidate.name:
                return candidate
    return None


def backup_secret() -> Path | None:
    """A SOPS-encrypted destination credential beside the other secrets."""
    for candidate in sorted(SECRETS.glob("*.sops.yaml")):
        name = candidate.name.lower()
        if any(word in name for word in ("backup", "restic", "rclone", "storagebox")):
            return candidate
    return None


def restore_procedure() -> Path | None:
    """A restore drill that is written down, not merely promised."""
    for candidate in (
        ROOT / "docs" / "operations" / "restore-records.md",
        ROOT / "docs" / "architecture" / "backup-and-restore.md",
        ROOT / "RUNBOOK.md",
    ):
        if candidate.is_file():
            return candidate
    return None


def main() -> int:
    if not ADR.is_file():
        print(f"FAIL  {ADR.relative_to(ROOT)} is missing")
        print("      The deferral of #27 has to be recorded where the next person will look.")
        return 1

    if not production_bundle_exists():
        print("ok    no production Fleet bundle exists yet")
        print("      deploy/fleet/myota/ holds bootstrap.yaml only; its GitRepo targets")
        print("      deploy/fleet/myota-test. Nothing irreplaceable can be created in production")
        print("      until a values file is added here.")
        print("      Deferred by decision — see #27 and ADR-0020. This check fails the moment")
        print("      that bundle appears without a backup.")
        return 0

    missing: list[str] = []
    cronjob = backup_cronjob()
    secret = backup_secret()
    procedure = restore_procedure()

    if cronjob is None:
        missing.append(
            "a backup CronJob in deploy/myota/templates/ (nothing named *backup*, *restic* or "
            "*rclone*)"
        )
    if secret is None:
        missing.append(
            "a SOPS-encrypted destination credential in deploy/myota/secrets/ (nothing named "
            "*backup*, *restic*, *rclone* or *storagebox*)"
        )
    if procedure is None:
        missing.append(
            "a written restore procedure (docs/operations/restore-records.md, "
            "docs/architecture/backup-and-restore.md, or RUNBOOK.md)"
        )

    if missing:
        print("FAIL  production is being deployed and the records bucket is not backed up")
        print("      #27 said this becomes blocking the moment a real certificate can be issued.")
        for item in missing:
            print(f"      missing: {item}")
        print("      ADR-0020 lists the four options that were weighed; one of them has to be")
        print("      chosen and built before this bundle ships.")
        return 1

    print(f"ok    production is deployed and backed up")
    print(f"      workload: {cronjob.relative_to(ROOT)}")
    print(f"      credential: {secret.relative_to(ROOT)}")
    print(f"      procedure: {procedure.relative_to(ROOT)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
