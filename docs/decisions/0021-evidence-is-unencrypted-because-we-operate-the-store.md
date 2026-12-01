# ADR-0021 — Evidence is stored unencrypted at rest, because we operate the store

**Status:** accepted · 2026-12-01
**Provenance:** directed — the user's decision on X4 (#28): "We manage silo, so there is no need
to encrypt the evidence." The threat model, the trigger that would reverse it, and the one
place it does not cover are recorded here.

## Context

`evidence/` in `myota-<env>-records` is where scans of amateur-radio licences will live: a name,
an address and a photograph. X4 asked for encryption at rest and proposed two routes — a KMS
master key for Silo with SSE-S3, or application-layer encryption in `core`.

Two facts measured while working the issue changed the question:

1. **Silo is ours.** It runs in this cluster (`silo/silo`), from `spainip/my-silo`, on a single
   `local-path` PersistentVolumeClaim on `spainip-k3s` — the same node that runs every service.
   It is not a hosted provider and there is no second party in the storage path.
2. **There is no evidence pipeline yet.** `POST /v1/me/callsigns` accepts `evidenceObjectKey`
   from the client and stores the string; nothing uploads, checks ownership, or fetches. The
   encryption question was being asked of bytes that nothing writes. (The acceptance of a free
   text key is a separate defect, filed as X23.)

## Decision

**No encryption at rest for evidence. The object store is ours, so the control that
encryption-at-rest would provide is not a control here.**

- **What SSE-S3 defends against is a party who has the disk but not the running system** — a
  cloud provider's staff, a snapshot handed to a repair vendor, a stolen drive. In this
  deployment there is no such party: the disk is a local volume on a machine we operate, and a
  KMS key would live in a Kubernetes Secret on that same disk. Someone who can read the volume
  can read the Secret, and the Silo process holds both in memory while it serves.
  Encryption at rest against that adversary is a ritual, not a boundary — it moves the key one
  file away from the data and calls the distance security.
- **What actually protects the evidence is access control**, and it is in place: the bucket is
  not public, the credential cannot list or read other tenants' buckets, every read is a
  presigned URL with a short expiry, and policies cannot delete under `certificates/`
  (`docs/architecture/object-storage.md`, enforced by `tools/provision_silo.py --check`).
- **The disk is not encrypted either.** LUKS on the node would be the only control in this
  class that means something, and that is a host-level decision outside this repository. Until
  it exists, adding SSE-S3 above an unencrypted volume would be the appearance of a control.
- **The operations that would hand the disk to someone else are the trigger to revisit this**:
  moving to a hosted object store, shipping a snapshot off-site, sending the node for repair,
  or backing the records bucket up to a destination we do not control (which ADR-0020 defers
  and will require). **A backup of `evidence/` to an off-site destination must be encrypted
  before it leaves this node** — that is the one place this decision does not reach, and it is
  recorded as a condition on the backup work rather than left to be remembered.

## Alternatives

- **Provision the KMS key and enable SSE-S3** (X4's option 1). Rejected: it requires a change
  to `spainip/my-silo`, a service shared by ten buckets across four projects, to defend against
  an adversary who, by the argument above, is not present. The cost is real (shared-service
  change, key custody, CPU on one node) and the benefit is not.
- **Application-layer encryption in `core`** (option 2). Rejected on the same grounds: it would
  encrypt bytes against a key held by the same operator on the same disk. It would also move
  evidence uploads through the API — defensible for one small file per claim, but a cost paid
  for a protection that is not there.
- **Defer and disable the field.** Rejected by the decision: the field is the beginning of the
  pipeline, and the pipeline is wanted; only the encryption layer is not.
- **Encrypt only the licence scans, not the imports.** Rejected as a middle ground that adds a
  second storage path and a second key for no gain over either extreme.

## Consequences

Gains:

- No change to a shared cluster service, no new key, no new failure mode in the storage path.
- The decision is written down with its reasoning, so "why is the licence scan not encrypted?"
  has an answer that is not "nobody got to it".

**Cost**

- **A licence scan sits in cleartext on `/dev/md2`.** Anyone who can read the volume — physical
  access to the host, a root compromise, a snapshot — reads it. That is a real residual risk
  and it is accepted, not denied.
- **The reasoning is load-bearing on "we operate the store".** The day any part of the storage
  path becomes somebody else's — a managed bucket, a backup provider, a hardware RMA — this ADR
  no longer applies. It names those triggers so the reversal is a decision rather than an
  oversight.
- **The threat table in `object-storage.md` now has a row that says "accepted"** where a future
  reader might expect "mitigated". The document states the residual risk in the same sentence
  as the acceptance.

## Verification

- `docs/architecture/object-storage.md` § *Encryption at rest* states the decision, the
  residual risk and the triggers, and no longer describes the gap as unresolved.
- `docs/decisions/0009-three-buckets-per-environment.md` no longer tracks X4 as an open cost.
- `tools/check_adrs.py` passes: the ADR carries the required sections, an accepted status, and a
  reference from `AGENTS.md`.
- The evidence *pipeline* is X23 (#53): a client-supplied object key, no ownership check and no
  fetch. That issue is unaffected by this decision and remains open.
