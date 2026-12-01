# ADR-0020 — The records-bucket backup is deferred until production is deployed

**Status:** accepted · 2026-12-01
**Provenance:** directed — the user chose option D of four presented while working X3 (#27):
"defer until the first real certificate is issued". The trigger, the gate that enforces it and
the consequence of the deferral are stated here.

## Context

`myota-<env>-records` holds the only bytes in the system that cannot be regenerated: issued
award certificates (and, historically, callsign evidence). The row in `award_issuance` is a
pointer; without the object it points at, the certificate is gone for a real person.

Silo stores them on a single `local-path` PersistentVolumeClaim on one node — `spainip-k3s`,
the cluster's only node — backed by `/dev/md2` (436 GiB, 70 % used). A lost disk is a lost
archive. Nothing in the cluster backs anything up: no CronJob, no restic, no Velero, and no
destination credential anywhere in the workspace.

Measured while working X3, on 2026-12-01:

| Bucket | Objects | Bytes |
| --- | --- | --- |
| `myota-prod-records` | 1 | 5 (a `certificates/probe` written by the provisioning script) |
| `myota-test-records` | 4 | ~5 KiB (three award certificates from live smokes) |

**Nothing irreplaceable exists in production**, because production has no workloads at all:
`deploy/fleet/myota/` contains `bootstrap.yaml` and nothing else, and its GitRepo targets only
`deploy/fleet/myota-test`. The first real certificate can only be issued after a production
bundle lands.

The issue names the trigger in its own words: *"it becomes blocking the moment P6 issues the
first certificate, because from then on a disk loss is data loss for a real person."* P6 has
issued certificates — in **test**.

Four destinations were weighed:

- **A. Hetzner Storage Box + restic**, reusing the mechanism `infra/BACKUP-RESTORE.md` already
  chose for the whole server (SFTP, `--insecure-no-password`, snapshots with retention). One
  tool and one drill for the platform and the server. ≈ €4/month for 1 TB.
- **B. `rclone sync` to an S3 provider with versioning and object lock** (Backblaze B2). The
  cluster already speaks S3; object lock is the immutability the issue asks for. ≈ $6/TB/month.
- **C. Native Silo bucket replication** (`mc replicate add`) — continuous and near-zero RPO,
  but it propagates deletes, so it only satisfies the issue when paired with versioning or
  object lock at the destination, i.e. on top of A or B.
- **D. Defer until the first production certificate.**

## Decision

**Defer (option D), with a mechanical gate rather than a note.**

- The deferral is **not** a decision that backups are unnecessary; it is a decision not to pay
  for a destination before there is data to put in one.
- **The gate is `tools/check_backup_gate.py`**, run inside `make checks-static` and therefore
  in CI. It reads the repository — not the cluster, because CI has neither `kubectl` nor a
  service account — and fails when `deploy/fleet/myota/values.yaml` exists without three
  things: a backup CronJob in the chart, a SOPS-encrypted destination credential beside the
  other secrets, and a written restore procedure.
- **That file is the exact moment the risk becomes real**: a production bundle is what creates
  the workloads that issue certificates to real people. Anything earlier is deferring a bill
  for an empty bucket; anything later is a window in which a disk failure is unrecoverable.
- **The choice among A, B and C is left open on purpose.** It depends on a recurring charge
  and on which provider the operator already pays for, and neither is a fact the repository
  can decide. ADR-0020 records the options so whoever lands the bundle makes the choice once,
  rather than re-deriving it.

## Alternatives

- **Buy a destination now** (A or B today). Rejected by the user: a monthly charge for a
  bucket that holds five bytes, and a credential to rotate, with no certificate to protect.
- **Keep #27 open as a reminder.** Rejected as the *only* mechanism: an open issue is a
  reminder to whoever reads the backlog, and the person who adds the production bundle may not
  — and if no measurement backs the check, whether the issue is still needed is a judgement
  every time. A check that fails a build is not a judgement.
- **Snapshot the PVC instead.** Rejected in ADR-0009 and unchanged: on one disk it does not
  survive the failure that matters.
- **Replicate to a second bucket on the same Silo.** Same disk, so same non-protection.

## Consequences

Gains:

- No recurring cost while production holds nothing.
- The debt cannot be silently forgotten: the build fails at the exact commit that makes it
  real, and names the three missing pieces.

**Cost**

- **A window exists.** If a production bundle is applied by a route that bypasses `make verify`
  — a hand-written `kubectl apply`, a fork — the gate is not consulted, and the first
  certificate could be issued before a backup exists. The check is a CI gate, not a runtime
  admission control.
- **The choice is still ahead.** A, B or C has to be decided when production lands, along with
  a destination account and a credential. This ADR narrows the work to a choice and three
  artefacts; it does not remove it.
- **`myota-test` is not backed up, and will not be.** Test certificates are smoke artefacts;
  losing them costs a re-run. If that judgement ever changes, the same gate should cover the
  test bundle.
- **An existing gap is now explicit**: `infra/BACKUP-RESTORE.md` describes a whole-server restic
  plan that was never provisioned (`REPLACE_WITH_STORAGEBOX_HOSTNAME`, no
  `/etc/spainip-backup/`). This ADR does not fix that and does not pretend it is done.

## Verification

- `python3 tools/check_backup_gate.py` passes today, printing that no production bundle exists
  and what it is waiting for.
- The gate is exercised against its own failure: creating a placeholder
  `deploy/fleet/myota/values.yaml` makes it exit 1 naming all three missing artefacts.
- `tools/check_backup_gate.py` runs inside `make checks-static`, which `make verify` includes,
  so it is a repository gate rather than a script someone remembers to run.
