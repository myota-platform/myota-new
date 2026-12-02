#!/usr/bin/env python3
"""Fail the build when production lands before the leaked age recipient is rotated.

    python3 tools/check_secret_rotation_gate.py

Issue #69 (X32) was **deferred on 2026-12-02**, not closed: thirteen public chart versions
(0.1.0 – 0.11.1) shipped `deploy/myota/secrets/`, X20 deleted them from GHCR and verified each
unpullable — but deletion is not recall, and a copy pulled beforehand is still one age identity
away from the plaintext. Rotation needs the operator's private key and, because the recipient is
shared with `infra`, `bminfo` and `spainip-k3s`, it is a deliberate cross-repository act rather
than something a build host can do on its own.

Deferring was the decision; forgetting is not. The issue's own words are the trigger — *"Do it
before production exists."* — so this check is the mechanism that makes the deferral expire.

The gate:

  * No `deploy/fleet/myota/values.yaml` → production workloads do not exist, nothing
    production-intent is running, and a chart pulled before 2026-12-02 is worth little. Passes and
    says what it is waiting for.
  * That file exists → production is being deployed, and `deploy/.sops.yaml` must no longer name
    the recipient that was in the leaked charts. If it still does, this fails and names the
    procedure.

What it cannot check, and does not pretend to: whether the old identity was destroyed after the
soak. That is an operator act recorded in `docs/architecture/secrets-and-config.md`, and a check
that guessed at it would be worse than one that names it.

ADR-0030 records the deferral and the alternatives, so whoever lands the production bundle does
not have to re-derive the choice — only make it.
"""

from __future__ import annotations

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

PRODUCTION_VALUES = ROOT / "deploy" / "fleet" / "myota" / "values.yaml"
SOPS_CONFIG = ROOT / "deploy" / ".sops.yaml"
SECRETS_DOC = ROOT / "docs" / "architecture" / "secrets-and-config.md"
ADR = ROOT / "docs" / "decisions" / "0030-the-age-recipient-is-rotated-before-production.md"

#: The recipient that was inside chart versions 0.1.0 – 0.11.1 (X20, #44). It is written here as
#: a constant on purpose: the check must recognise the *leaked* key, and a check that read it from
#: wherever it happens to be configured now would pass on the day the config was reverted.
PRE_INCIDENT_RECIPIENT = "age1cvpkdlz2uysxef3vf4q4zca9trcjdcy3u2dfmy4wfaeqssnsxalqp5u9h2"


def recipient_in_use() -> str | None:
    """The `age:` recipient `deploy/.sops.yaml` names, or `None` if it cannot be read.

    Read with a regex rather than a YAML parse because the file is a *policy* with comments that
    matter, and a parser round-trip would tempt someone to rewrite it; the only fact needed is the
    recipient string.
    """
    if not SOPS_CONFIG.is_file():
        return None
    text = SOPS_CONFIG.read_text(encoding="utf-8")
    # Every `age:` value in the file — a rotation must change all of them, so a file with one
    # rotated rule and one stale rule must not pass. Compared as a set by the caller.
    matches = re.findall(r"^\s*age:\s*\"?([a-z0-9]+)\"?\s*$", text, re.M)
    return matches[0] if matches else None


def all_recipients() -> list[str]:
    if not SOPS_CONFIG.is_file():
        return []
    text = SOPS_CONFIG.read_text(encoding="utf-8")
    return re.findall(r"^\s*age:\s*\"?([a-z0-9]+)\"?\s*$", text, re.M)


def main() -> int:
    if not ADR.is_file():
        print(f"FAIL  {ADR.relative_to(ROOT)} is missing")
        print("      The deferral of #69 has to be recorded where the next person will look.")
        return 1

    recipients = all_recipients()
    if not recipients:
        print(f"FAIL  {SOPS_CONFIG.relative_to(ROOT)} names no age recipient")
        print("      A secrets policy with no recipient cannot decrypt anything, and this gate")
        print("      cannot tell whether the leaked key is still in use.")
        return 1

    if not PRODUCTION_VALUES.is_file():
        state = (
            "the pre-incident recipient"
            if PRE_INCIDENT_RECIPIENT in recipients
            else "a recipient that is not the leaked one"
        )
        print("ok    no production Fleet bundle exists yet")
        print(f"      deploy/fleet/myota/ holds bootstrap.yaml only, so production cannot create")
        print(f"      anything the leaked ciphertexts would be worth reading.")
        print(f"      deploy/.sops.yaml currently names {state}.")
        print("      Deferred by decision — see #69 and ADR-0030. This check fails the moment the")
        print("      production bundle appears while the leaked recipient is still in use.")
        return 0

    if PRE_INCIDENT_RECIPIENT in recipients:
        print("FAIL  production is being deployed and the leaked age recipient is still in use")
        print(f"      {PRE_INCIDENT_RECIPIENT} was inside chart versions 0.1.0 – 0.11.1, which")
        print("      were public before X20 deleted them. A copy pulled beforehand is one key")
        print("      away from myota's database passwords, signing seed, MFA key and S3")
        print("      credentials — and production is where those start being worth stealing.")
        print("      Rotate before this bundle ships:")
        print("        1. age-keygen -o ~/.config/sops/age/myota-<year>.txt   # on the operator host")
        print("        2. update the age: recipient in deploy/.sops.yaml")
        print("        3. sops updatekeys -y deploy/myota/secrets/*.sops.yaml")
        print("        4. sops -d <file> | kubectl -n <ns> apply -f -   # for each, both namespaces")
        print("        5. after a soak, destroy the old identity and record the date in")
        print("           docs/architecture/secrets-and-config.md")
        print("      ADR-0030 explains why this was deferred and what it costs to keep deferring.")
        return 1

    if not SECRETS_DOC.is_file():
        print(f"FAIL  {SECRETS_DOC.relative_to(ROOT)} is missing; the rotation record has no home")
        return 1

    print("ok    production is being deployed and the leaked age recipient is no longer in use")
    print(f"      deploy/.sops.yaml names {recipient_in_use()}")
    print("      Remaining operator act, which this check cannot see: destroy the old identity")
    print("      after the soak and record the date in docs/architecture/secrets-and-config.md.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
