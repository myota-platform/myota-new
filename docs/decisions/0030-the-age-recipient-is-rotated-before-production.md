# ADR-0030 — The age recipient is rotated before production, and the gap is accepted until then

**Status:** accepted · 2026-12-02
**Provenance:** directed — the user chose option **C** of three presented while working X32
(#69): defer the rotation, record the accepted risk, and bind the deferral to production
landing rather than to anyone's memory.

## Context

Thirteen public chart versions (0.1.0 – 0.11.1) shipped `deploy/myota/secrets/` — seven
age-encrypted Kubernetes Secret manifests. X20 (#44) deleted every one of those versions from GHCR
on 2026-12-02 and verified each is unpullable, and every remaining version was pulled back and
confirmed to carry no `secrets/` path.

**Deletion removes the retrieval path, not the copies.** Anyone who pulled a chart before the
deletion — a CI runner, a workstation, GHCR's own garbage-collection window — still holds seven
files that are one age identity away from the database passwords, the core signing seed, the MFA
key, the two service-client credentials and both S3 credentials.

Rotation was attempted and could not be performed here, for two concrete reasons:

1. **The identity is not on this machine.** `~/.config/sops/age/` does not exist and
   `sops -d deploy/myota/secrets/core.sops.yaml` fails. The private half lives on the operator's
   machine and in a password-manager record; no tool on this host can re-wrap the files.
2. **The recipient is shared.** `age1cvpkdlz2uysxef3vf4q4zca9trcjdcy3u2dfmy4wfaeqssnsxalqp5u9h2`
   is the cluster's existing age key, used by `infra`, `bminfo` and `spainip-k3s` as well.
   `deploy/.sops.yaml` says so on purpose: *"one cluster, one recipient, or an operator ends up
   holding two keys and remembering which file needs which."* Rotating it for myota alone is a
   deliberate departure from that rule; rotating it for all four is four repositories' worth of
   re-encryption, and nothing suggests the key itself is compromised.

What the exposure actually requires, stated plainly: an attacker needs **both** a copy of a chart
pulled before 2026-12-02 **and** the age identity. Neither the repository nor the registry holds
the second. The risk is "someone who pulled a deleted chart in time later obtains a key that has
not been shown to be exposed" — real, bounded, and not urgent in the way a published plaintext
would be.

The countervailing pressure is timing, and it is the reason the issue exists at all: rotation is
cheap now, while nothing depends on the key — and expensive the moment production holds real
accounts, because rotating then means re-encrypting, re-applying and restarting every consumer.

## Decision

**Rotate later, and make "later" a condition the build enforces rather than a date someone
remembers.**

- **The rotation is deferred to the operator, with the identity they already hold**, and must be
  complete **before `deploy/fleet/myota/values.yaml` exists** — before production can create
  anything that makes the leaked ciphertexts worth having.
- **The deferral is bound to production landing by a check, not by a note.**
  `tools/check_secret_rotation_gate.py` runs in `make checks-static`, compares the recipient in
  `deploy/.sops.yaml` with the pre-incident recipient, and **fails** the moment a production Fleet
  bundle is added while the recipient is still the leaked one. The build, not a person, notices.
- **The step is written where the operator will be standing**: the rotation procedure in
  `docs/architecture/secrets-and-config.md` stays exact (generate, update `.sops.yaml`, `sops
  updatekeys`, re-apply, destroy the old identity after a soak) and the ADR is what explains why it
  was not done on 2026-12-02.
- **Deferring is not relaxing anything else.** The packaging guard
  (`deploy/myota/.helmignore`, the `chart carries no secrets` step), the `.dockerignore` exclusion
  and the gitleaks job stay exactly as they are. The leak happened once through a missing ignore
  rule; the rules are the part that must not drift while the rotation waits.
- **X32 (#69) stays open.** A deferral that closes its issue is a deferral nobody can find.

## Alternatives

- **A: rotate myota alone, now.** Re-encrypt the seven files to a new key from the values the
  cluster is running, change `deploy/.sops.yaml`, re-apply. Rejected at the operator's direction —
  it needs the identity this host does not have, and it splits one cluster key into two, which is
  the exact cost `deploy/.sops.yaml` was written to avoid.
- **B: rotate the shared cluster identity for all four repositories.** The right blast radius if
  the key were suspect; it is not, and it would make a myota issue a four-repository change with
  its own risk of locking an operator out of `bminfo` or `spainip-k3s`.
- **C: defer, record, and gate on production (chosen).** No other repository is touched, the
  residual risk is written down with its precondition, and the gate makes the deferral expire on
  its own.

## Consequences

- Nothing in the cluster changes today. The seven files stay as they are, the secrets they hold are
  the ones running, and no consumer restarts.
- The residual risk has a **defined end**: the day the production bundle appears, the build goes
  red until the recipient has changed. That is the same mechanism ADR-0020 uses for the records
  backup, so an operator meeting one has already met the other.
- The rotation, when it happens, still needs the operator's identity — the gate cannot perform it,
  only refuse to let it be forgotten.

**Cost.** Between today and that day, a copy of a deleted chart plus the current age key is
sufficient to read myota's production-intent credentials. The mitigation is that neither half has
been shown to leak: the charts were public but require the key, and the key has never been in the
repository or a registry. That is a mitigation, not an elimination, and it is why this is recorded
rather than assumed.

**Cost if the gate is deleted.** The deferral becomes permanent silently, and the next person reads
`deploy/.sops.yaml` and concludes the shared recipient is fine forever. The gate is the whole
difference between a decision and an omission, which is why it lives in `make checks-static` and not
in a checklist.

**Cost when it is time to rotate.** Every consumer of every rotated secret restarts once, and the
old identity must survive a soak (about a week) in case a file was missed. That window is in the
procedure, and it is the reason the work should not be deferred past the production bundle.

## Verification

- `python3 tools/check_secret_rotation_gate.py` passes today, printing that no production bundle
  exists and which recipient the build is waiting to change.
- The gate is exercised against its own failure: a placeholder `deploy/fleet/myota/values.yaml`
  makes it exit 1, naming the pre-incident recipient and the procedure to follow.
- `tools/check_secret_rotation_gate.py` runs inside `make checks-static` (and so `make verify`),
  **and in the `deploy` workflow's `chart` job**, which is the job that runs on
  `deploy/fleet/**`. The second matters more: a gate that only runs on a developer's machine
  is a gate a merge can bypass, and the production bundle is exactly a `deploy/fleet/**`
  change. The same job runs `tools/check_backup_gate.py`, so the two deferrals that expire
  with production are enforced side by side.
- X20's evidence stands beside this: the thirteen versions are unpullable and every remaining
  version carries no `secrets/` path, so the only surviving copies are outside the registry.
