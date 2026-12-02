#!/usr/bin/env python3
"""Check that the SMTP configuration is configuration and the password is a secret.

    python3 tools/check_smtp.py

`core` sends account mail through an SMTP relay, and the split the operator asked for is
deliberate: **the relay's settings live in a ConfigMap, the password lives in a Secret.**

  host, port, TLS mode, sender, username   → ConfigMap `myota-core-smtp`, reviewable in a diff
  password                                 → Secret `myota-core-smtp`, one key, applied by hand

A rule stated once is a rule somebody breaks in a hurry, so this reads the **rendered chart**
rather than the values, and asserts five things:

  no password in a ConfigMap   `CORE_SMTP_PASSWORD` may never appear as a ConfigMap key. A chart
                               that templated one would put a credential in `helm get values`, in
                               a ConfigMap diff and in whatever dumps configuration at startup.
  settings in the ConfigMap    when the transport is `smtp`, the settings come from a ConfigMap
                               and are **not** repeated inline in the container's `env` — the
                               whole point of moving them is that there is one place to read.
  the password is referenced   when a username is configured, the deployment reads `password`
                               from a Secret. A username with no password is a combination the
                               binary refuses at startup, so the chart must not render it.
  anonymous is supported       when no username is configured, no password is referenced. A relay
                               on a private network may not authenticate.
  nothing when there is none   a transport that is not `smtp` renders neither the ConfigMap nor
                               any `CORE_SMTP_*` value, so a maildrop environment is unchanged.

It renders twice — the test environment's values and the chart's own defaults — because an
assertion that passes on the defaults can pass by rendering nothing.
"""

from __future__ import annotations

import subprocess
import sys
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parent.parent
CHART = ROOT / "deploy" / "myota"
TEST_VALUES = ROOT / "deploy" / "fleet" / "myota-test" / "values.yaml"
CONFIG_MAP = "myota-core-smtp"

failures: list[str] = []


def fail(message: str) -> None:
    failures.append(message)


def render(values: list[Path]) -> list[dict]:
    """Render the chart with `values` layered over its own defaults, in order.

    A layer rather than a replacement: `helm template -f` merges maps, so a file that sets only
    `services.core.mail` keeps the enabled flags from the environment's own values. Passing the
    overlay alone rendered no workloads at all — every service is disabled in the chart's
    defaults — and the check then failed for "no workload configures mail", which is true and
    unhelpful.
    """
    command = ["helm", "template", "myota", str(CHART), "--namespace", "myota-test"]
    for path in values:
        command += ["--values", str(path)]
    result = subprocess.run(command, capture_output=True, text=True, timeout=120)
    if result.returncode != 0:
        raise RuntimeError(f"helm template failed: {result.stderr.strip()[:400]}")
    return [document for document in yaml.safe_load_all(result.stdout) if document]


def containers(objects: list[dict]):
    """Every container in **core's** workloads, with the workload's name for the message.

    Core is the only service that sends mail, and its workloads are `core` and the four modes of
    the same image (`core-worker`, `core-relay`, `core-puller`, `core-prune`). Scoping by name
    rather than by "has any env at all" keeps the check from asking the front ends and the
    poolers to read a ConfigMap they have no use for — which is what its first version did, and
    the noise would have made it something people turn off.
    """
    for obj in objects:
        name = obj.get("metadata", {}).get("name", "")
        if not (name == "core" or name.startswith("core-")):
            continue
        kind = obj.get("kind")
        if kind == "Deployment":
            spec = obj["spec"]["template"]["spec"]
        elif kind == "CronJob":
            spec = obj["spec"]["jobTemplate"]["spec"]["template"]["spec"]
        else:
            continue
        for container in spec.get("containers", []):
            yield f"{kind}/{obj['metadata']['name']}/{container['name']}", container, spec


def transport_of(values: Path | None) -> str:
    """What `services.core.mail.transport` resolves to, defaults merged with the values file."""
    base = yaml.safe_load((CHART / "values.yaml").read_text()) or {}
    merged = (base.get("services") or {}).get("core", {}).get("mail", {}) or {}
    if values is not None:
        overlay = yaml.safe_load(values.read_text()) or {}
        mail = ((overlay.get("services") or {}).get("core", {}) or {}).get("mail") or {}
        merged = {**merged, **mail}
        if "smtp" in mail:
            merged["smtp"] = {**(base.get("services", {}).get("core", {}).get("mail", {}).get("smtp", {}) or {}), **mail["smtp"]}
    return str(merged.get("transport") or "")


def check(objects: list[dict], label: str, values: Path | None) -> None:
    transport = transport_of(values)
    config_maps = [o for o in objects if o.get("kind") == "ConfigMap"]
    smtp_map = next((m for m in config_maps if m["metadata"]["name"] == CONFIG_MAP), None)

    # ── never a password in a ConfigMap ────────────────────────────────────────
    for config_map in config_maps:
        for key in (config_map.get("data") or {}):
            if "PASSWORD" in key.upper():
                fail(
                    f"{label}: ConfigMap {config_map['metadata']['name']} carries {key}; a "
                    f"credential belongs in a Secret, never in a rendered ConfigMap"
                )

    # ── an environment without a relay renders nothing ─────────────────────────
    if transport != "smtp":
        if smtp_map is not None:
            fail(f"{label}: transport is {transport!r} but a {CONFIG_MAP} ConfigMap is rendered")
        for where, container, _ in containers(objects):
            for entry in container.get("env", []) or []:
                name = str(entry.get("name", ""))
                if name.startswith("CORE_SMTP_") or name in ("CORE_MAIL_TRANSPORT", "CORE_MAIL_FROM", "CORE_MAIL_FROM_NAME"):
                    fail(f"{label}: {where} sets {name} with transport {transport!r}")
        return

    # ── the settings are a ConfigMap ───────────────────────────────────────────
    if smtp_map is None:
        fail(f"{label}: transport is smtp but no {CONFIG_MAP} ConfigMap is rendered")
        return
    data = smtp_map.get("data") or {}
    for key in ("CORE_SMTP_HOST", "CORE_SMTP_PORT", "CORE_SMTP_TLS", "CORE_MAIL_FROM"):
        if not data.get(key):
            fail(f"{label}: {CONFIG_MAP} has no {key}")

    # A workload that configures mail must take the settings from the ConfigMap, and a username
    # needs the password beside it. `core-puller` sends no mail and reads none of it, so it is
    # not asked to — the rule is about the mail configuration, not about being a core workload.
    configures_mail = False
    for where, container, _ in containers(objects):
        env = container.get("env", []) or []
        env_names = {str(entry.get("name")) for entry in env}

        inline = sorted(
            name for name in env_names
            if (name.startswith("CORE_SMTP_") or name in ("CORE_MAIL_TRANSPORT", "CORE_MAIL_FROM", "CORE_MAIL_FROM_NAME"))
            and name not in ("CORE_SMTP_PASSWORD", "CORE_MAIL_DIR")
        )
        if inline:
            fail(
                f"{label}: {where} sets {', '.join(inline)} inline; the SMTP and sender settings "
                f"come from the {CONFIG_MAP} ConfigMap so there is one place to read them"
            )

        sources = [
            str((entry.get("configMapRef") or {}).get("name"))
            for entry in container.get("envFrom", []) or []
        ]
        reads_settings = CONFIG_MAP in sources
        if not reads_settings and not any(name.startswith(("CORE_SMTP_", "CORE_MAIL_")) for name in env_names):
            continue
        configures_mail = True

        # `envFrom` entries carry `configMapRef` directly — not under `valueFrom`, which is the
        # shape of a single `env` entry and the bug in this check's first version.
        if CONFIG_MAP not in sources:
            fail(f"{label}: {where} configures mail but does not read {CONFIG_MAP} through envFrom")

        password = next((entry for entry in env if entry.get("name") == "CORE_SMTP_PASSWORD"), None)
        if data.get("CORE_SMTP_USERNAME"):
            if password is None:
                fail(
                    f"{label}: {where} has a username but no CORE_SMTP_PASSWORD; the binary refuses "
                    f"a username without a password and the pod would not start"
                )
                continue
            if "value" in password:
                fail(f"{label}: {where} sets CORE_SMTP_PASSWORD as a literal value")
            reference = (password.get("valueFrom") or {}).get("secretKeyRef") or {}
            if reference.get("key") != "password":
                fail(f"{label}: {where} reads CORE_SMTP_PASSWORD from a non-password key ({reference.get('key')!r})")
            if reference.get("name") != CONFIG_MAP:
                fail(f"{label}: {where} reads CORE_SMTP_PASSWORD from {reference.get('name')!r}, expected {CONFIG_MAP!r}")
        elif password is not None:
            fail(
                f"{label}: {where} references a password with no username configured; an anonymous "
                f"relay must render no credential at all"
            )

    if not configures_mail:
        fail(f"{label}: transport is smtp but no workload configures mail")


def main() -> int:
    try:
        check(render([TEST_VALUES]), "deploy/fleet/myota-test/values.yaml", TEST_VALUES)
        check(render([]), "deploy/myota/values.yaml", None)

        # And the anonymous shape: a relay with no credential is a supported environment, so it
        # is rendered and checked rather than assumed. Written to a temporary file because the
        # values are an input to `helm template`, not something the checker may edit in place.
        import tempfile

        overlay = {
            "services": {"core": {"mail": {
                "transport": "smtp",
                "from": "relay@example.org",
                "smtp": {"host": "relay.internal", "port": 25, "tls": "none", "username": "", "allowPlaintext": True},
            }}}
        }
        with tempfile.NamedTemporaryFile("w", suffix=".yaml", delete=False) as handle:
            yaml.safe_dump(overlay, handle)
            anonymous = Path(handle.name)
        try:
            check(render([TEST_VALUES, anonymous]), "anonymous relay overlay", TEST_VALUES)
        finally:
            anonymous.unlink(missing_ok=True)
    except RuntimeError as error:
        print(f"  error  {error}", file=sys.stderr)
        return 1

    if failures:
        for message in failures:
            print(f"  error  {message}", file=sys.stderr)
        print(
            "\n  The relay's settings belong in the ConfigMap and its password in the Secret.\n"
            "  Fix the chart, not this check.",
            file=sys.stderr,
        )
        return 1

    print(
        "OK: the SMTP settings are a ConfigMap, the password is the Secret's one key, and a "
        "transport without a relay renders neither"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
