# Secrets and configuration

**Configuration and secrets are two separate stores with two separate lifecycles.
They are never mixed, never share a key, and never share a delivery mechanism.**

| | Configuration | Secrets |
| --- | --- | --- |
| What | behaviour: log level, TTLs, feature switches, endpoints, replica counts | credentials: passwords, keys, connection URLs with a password |
| Where | `deploy/myota/config/*.yaml` — **plaintext in Git** | `deploy/myota/secrets/*.sops.yaml` — encrypted in Git |
| Applied by | **Fleet, automatically** | an operator or pipeline step, deliberately |
| Reviewable | yes — a config change is a diff in a pull request | ciphertext only |
| Rotating it | a commit | reseal and re-apply |
| If it leaks | a behaviour change, visible in review | a compromise |

Provisioning configuration through Fleet is the intended path and is the right
default. Provisioning **secrets** through Fleet is not: an automated sync that can
decrypt is an automated sync that can leak.

CI has its own, third store — **GitHub Actions secrets** — and it holds credentials
for the pipeline only, never for the cluster. See
[ci-secrets.md](ci-secrets.md).

Postgres DSNs live in secrets because they embed a password. Host, port and
database name are configuration. If splitting one DSN across two stores feels
awkward, that is a signal to give the service separate discrete variables rather
than one URL — which is better practice anyway.

**Sealed Secrets is not used.** The cluster still runs the controller for other
applications; `myota-new` does not depend on it, and no Myota secret is a
`SealedSecret`.

## Configuration — provisioned by Fleet

Configuration lives in Git as plain YAML and is reconciled by Fleet like any other
resource. A change is a pull request; a rollback is a revert.

```
deploy/
  myota/                    charts, values and secrets
    config/
      core.yaml             ConfigMap
      geodata.yaml          ConfigMap
      activity.yaml         ConfigMap
      gateway.yaml          ConfigMap
      web.yaml              ConfigMap
    secrets/
      core.sops.yaml        Secret, encrypted — NOT reconciled by Fleet
  fleet/
    myota-test/             bundle → namespace myota-test
    myota/                  bundle → namespace myota (production)
```

The same chart serves both namespaces; only the values and the namespace differ.
A secret is applied **per namespace**. When the value is genuinely shared — a
database password that happens to be identical, a TLS key — that is the *same*
encrypted file applied twice. When it is not, it is one file per environment:

```
secrets/
  s3-credentials.myota-test.sops.yaml    → Secret s3-credentials in myota-test
  s3-credentials.myota-prod.sops.yaml    → Secret s3-credentials in myota
  core.sops.yaml                         → the same file in both
```

The S3 credential is a different *identity* per environment, not a duplicated value.
Putting both in one file would mean an apply in the test namespace carries
production's key, and the mistake that follows — a test pod writing to production
storage — is exactly the one the bucket naming is designed to make impossible.

Configuration that differs per environment follows the same shape:

```
config/
  myota-test/storage.yaml     ConfigMap in myota-test
  myota/storage.yaml          ConfigMap in myota
```

Any value whose correct answer differs between environments lives in the
per-environment directory. A single file cannot be right for both, and the failure
mode is silent.

```yaml
apiVersion: v1
kind: ConfigMap
metadata:
  name: core-config
  namespace: myota
  labels:
    fleet.spainip.es/workspace: myota
data:
  LOG_LEVEL: info
  SESSION_ACCESS_TTL: 15m
  SESSION_REFRESH_IDLE: 720h
  REGISTRATION_ENABLED: "true"
  OTEL_EXPORTER_OTLP_ENDPOINT: ""
```

```yaml
# deployment excerpt
envFrom:
  - configMapRef:
      name: core-config      # non-secret, reconciled by Fleet
  - secretRef:
      name: core-secrets     # secret, applied separately
```

`envFrom` keeps the two visibly separate in the manifest. The rule that goes with
it:

> **No key may exist in both the ConfigMap and the Secret for a service.**
> Kubernetes resolves the later `envFrom` entry first, so an overlap is a silent
> precedence bug waiting to happen. A CI check parses both and fails on
> intersection.

One ConfigMap per service, with defaults that are safe to run without any
override. Nothing in the design requires an environment variable to be set in
order to boot — a missing secret fails readiness with a clear message instead of
starting with an empty value.

This removes a real failure mode: the legacy code gated participant registration
on `MYOTA_PARTICIPANT_PUBLIC_URL` being a valid HTTPS URL and returned `503`
otherwise, which looked like an outage rather than a configuration choice.

### What belongs where

| Value | Store | Why |
| --- | --- | --- |
| `LOG_LEVEL`, `OTEL_*` endpoint | config | behaviour, no credential |
| Session TTLs, refresh windows | config | behaviour |
| Replica counts, resource limits | config (Helm values) | behaviour |
| Feature switches (`REGISTRATION_ENABLED`) | config | behaviour, reviewable |
| IdP issuer URL, audience | config | public by definition |
| SMTP **host and port** | config | not secret; the account is |
| Database **host, port, name** | config | connectivity, not a credential |
| Database **password** | secret | credential |
| Database **host, port, name, user** | config | connectivity; the pooler endpoint, never the database pod |
| Full `DATABASE_URL` containing a password | secret | embeds a credential |
| `core-session-key` (Ed25519 private) | secret | signing key |
| `s3-credentials` | secret | access key and secret |
| SMTP user and password | secret | credential |

The pattern: **the endpoint is configuration, the credential is a secret.** A value
goes in the secret store only when it grants access to something.

## Secrets — never provisioned by Fleet

The rest of this document covers the secret store: why Sealed Secrets is out, what
replaces it, what the inventory is, and how it is applied.

### Why not Sealed Secrets

Sealed Secrets requires a controller that holds a private key inside the cluster.
That key is the only thing standing between an encrypted blob in Git and a
plaintext credential, it cannot be rotated without resealing every secret, and
recovery depends on a resource that lives in the same cluster as the workloads it
protects. That is a single point of failure sitting inside the blast radius.

The infra repository already reached this conclusion —
`infra/REMOVE-SEALED-SECRETS.md` is a runbook for removing it, and `sops` and
`age` are installed with a configured recipient in `infra/.sops.yaml`.

### What replaces it

**SOPS with `age`.** Encrypted files live in Git; decryption happens in an
operator workflow or a pipeline, never in the cluster.

```
myota-new/
  deploy/
    myota/
      config/                 ConfigMaps — plain, non-secret
      secrets/
        core.sops.yaml        encrypted
        geodata.sops.yaml     encrypted
        activity.sops.yaml    encrypted
        gateway.sops.yaml     encrypted
    .sops.yaml                recipient policy
```

`.sops.yaml`:

```yaml
creation_rules:
  - path_regex: "deploy/myota/secrets/.*\\.sops\\.yaml$"
    encrypted_regex: "^(data|stringData)$"
    age: "age1<operator recipient>"
```

Applying:

```sh
sops --decrypt deploy/myota/secrets/core.sops.yaml | kubectl apply -f -
```

Fleet does not decrypt SOPS. The encrypted files are therefore **outside** the
paths Fleet reconciles, and a separate, deliberate step applies them. That is the
point: an automated sync that can decrypt secrets is an automated sync that can
leak them.

### The ciphertexts were published once, and no longer are

A missing `.helmignore` sent `deploy/myota/secrets/` into **thirteen public chart versions**
(0.1.0 – 0.11.1) — the age-encrypted files, one recipient away from the plaintext. X20 records
it. What was done, and what it means:

- **The thirteen versions were deleted from GHCR on 2026-12-02**, each verified unpullable
  afterwards (`not found`), and every one of the twenty remaining versions was pulled back and
  found to contain no `secrets/` path. `deploy/myota/.helmignore` and the packaging check in
  `.github/workflows/deploy.yml` are what keep it that way.
- **Deletion is not recall.** Anyone who pulled those charts before the deletion — a CI runner,
  a workstation, GHCR's own garbage-collection window — still holds the ciphertexts. They are
  useless only to whoever does not have the age identity, so **the age recipient must be
  rotated**, which is X32 (#69). It is cheap now and expensive after production exists.
- **The rotation is deferred, by decision, until just before production** (ADR-0030). What is
  deferred is a choice about the **shared** recipient, not an impossibility:
  - the private half of `age1cvpkdlz…` is not on this host — `~/.config/sops/age/` does not exist
    and `sops -d` fails — so `sops updatekeys` cannot run here;
  - the recipient is the cluster's shared identity, and the blast radius measured on 2026-12-02 is
    **two repositories**: `myota` (7 files) and `bminfo` (7 files). `infra` names it but holds no
    encrypted file, and `spainip-k3s/repo/.sops.yaml` still says `REPLACE_WITH_AGE_PUBLIC_KEY`.
    Rotating for myota alone splits one cluster key into two; rotating for both edits a repository
    this project does not own.
  - **The old key is not actually required to rotate myota.** Every ciphertext has a live
    counterpart in the cluster, so the plaintexts can be re-encrypted to a new recipient without
    decrypting anything (`re-encrypt from the cluster`, below). Rotating needs no identity on this
    host; it needs the operator's decision to split the shared key.
  The risk the deferral accepts, stated in full: a copy of a deleted chart **and** the age key.
  Neither has been shown to leak. `tools/check_secret_rotation_gate.py` (in `make checks-static`,
  and in the `deploy` workflow, which runs on `deploy/fleet/**`) fails the build the moment
  `deploy/fleet/myota/values.yaml` exists while `.sops.yaml` still names the leaked recipient, so
  the deferral expires on its own rather than on someone's memory.

### Rotating the recipient, when it is time

```sh
# 1. on the operator host — the private half never touches this repository
age-keygen -o ~/.config/sops/age/myota-2026.txt          # prints the new age1… recipient

# 2. name it in the policy, replacing the old one everywhere it appears
$EDITOR deploy/.sops.yaml

# 3. re-wrap each file's data key; values are never written to disk in the clear
sops updatekeys -y deploy/myota/secrets/*.sops.yaml

# 4. re-apply to both namespaces so the cluster holds values the operator can still produce
for f in deploy/myota/secrets/*.sops.yaml; do
  sops -d "$f" | kubectl -n myota-test apply -f -
done

# 5. after a soak (about a week), destroy the old identity offline and record the date below
```

`updatekeys` re-wraps each file's existing data key, so it needs the old identity. When that
identity is not on the machine — the situation on 2026-12-02 — the path is to **re-encrypt from
the cluster**, which needs no old key at all:

```sh
# A recipient and an identity that never existed in the repository.
age-keygen -o ~/.config/sops/age/myota-2026.txt
recipient=$(age-keygen -y ~/.config/sops/age/myota-2026.txt)

# For each Secret: read the running plaintext, strip the fields kubectl adds, and write it
# back encrypted to the new recipient. Nothing is decrypted, because nothing here is encrypted.
for pair in myota-test:myota-core-db-credentials myota-test:myota-geo-db-credentials \
            myota-test:myota-activity-db-credentials myota-test:myota-core-signing \
            myota-test:myota-core-service-clients myota-test:s3-credentials \
            myota:s3-credentials; do
  ns=${pair%%:*}; name=${pair##*:}
  kubectl -n "$ns" get secret "$name" -o json \
    | jq 'del(.metadata.resourceVersion, .metadata.uid, .metadata.creationTimestamp,
             .metadata.managedFields, .metadata.ownerReferences,
             .metadata.annotations["kubectl.kubernetes.io/last-applied-configuration"])' \
    | sops --encrypt --input-type json --output-type yaml --age "$recipient" \
           --encrypted-regex '^(data|stringData)$' /dev/stdin \
    > "deploy/myota/secrets/reencrypted-${ns}-${name}.sops.yaml"
done
```

`--input-type json` is not optional: without it sops reads `/dev/stdin` as the **binary** store,
encrypts the whole document into one blob, and writes a file with a `data` field and no `kind` —
which `kubectl` refuses. With it, the output is the same shape as the committed files: `kind`,
`metadata` and `type` readable, `data` encrypted, one `sops.age` entry per recipient.

This captures **what is running**, which is the operative truth, rather than what a file last said.
The trade to accept: a Secret that exists only in a file — the production DB credentials, before
production exists — cannot be recovered this way and must keep the old recipient until the operator
holds the key. That is why ADR-0030 defers rather than rotates from here.

Record here, when it happens: **rotation completed YYYY-MM-DD; old identity destroyed
YYYY-MM-DD; soak ended YYYY-MM-DD.** Until this line carries dates, X32 is open and the gate is
what keeps the deferral from becoming permanent.
- **`.dockerignore` now excludes `deploy/`.** The images never contained the secrets — no
  Dockerfile copies from that tree — but the build context is uploaded to the builder on every
  build, and that was another place they did not need to go.

### Secret inventory

Small and explicit. Every entry has an owner and a rotation path.

| Secret | Keys | Owner | Rotation |
| --- | --- | --- | --- |
| `core-db` | `superuser-password`, `app-password` | core | On compromise; 90-day scheduled |
| `geodata-db` | `superuser-password`, `app-password` | geodata | On compromise; 90-day scheduled |
| `activity-db` | `superuser-password`, `app-password` | activity | On compromise; 90-day scheduled |
| `core-session-key` | `ed25519-private`, `kid` | core (mounted only by core) | 180 days, two keys valid during rollover |
| `s3-credentials` | `access-key`, `secret-key` | core, geodata, activity | 180 days, or on suspicion |
| `myota-core-smtp` | `username`, `password` | core | On relay or provider change |

Six secrets per environment. There is no broker credential: ADR-0004 removed
the message broker, and with it the `nats-credentials` entry this table used to
carry — a secret inventory that lists a component the design does not have is an
inventory an operator provisions by mistake. The `webauthn-rp` entry went the same
way with the passkey factor ([ADR-0023](../decisions/0023-totp-is-the-only-second-factor.md)):
TOTP needs no relying-party secret, and provisioning one would have implied a
ceremony nobody implemented.

The S3 entry holds **only the credential**. The endpoint, the signing endpoint and
the bucket names used to be listed here under `s3-credentials`, which contradicted
the rule three sections above: "the endpoint is configuration, the credential is a
secret". They are a ConfigMap now, per environment, and the reason is not
bookkeeping — a bucket name that differs between test and production *must* be in a
reviewable diff, and a value inside an encrypted file is not.

One user per environment, so the credential exists twice under the same name in two
namespaces. See [object-storage.md](object-storage.md).

**`myota-core-smtp` is not applied yet, and deliberately so.** This cluster has no SMTP
relay, and the test environment uses the `maildrop` transport instead — which is refused when
`CORE_ENVIRONMENT=production` (ADR-0015). The chart references the Secret with `optional:
true` on both keys, so an environment without a relay still starts and renders; the moment a
relay exists, the Secret is applied from a SOPS file under `deploy/myota/secrets/` and the
environment's values flip to `mail.transport: smtp`. Nothing else changes: the relay's host,
port, TLS mode and sender are configuration and live in the values file.

The legacy deployment had `registry-credentials` duplicated into
16 namespaces (`infra/REMOVE-SEALED-SECRETS.md`), plus per-service URL bundles,
SMTP credentials, NATS credentials, and object-storage keys scattered across
`myota-auth`, `myota-database-urls`, `myota-database-migration-urls`,
`myota-nats-credentials`, `myota-object-storage`, `myota-postgres-auth`,
`myota-seaweedfs-s3-config`, `myota-smtp`, and
`myota-smtp-qualification-server`.

#### One namespace, one secret per concern

There is no per-namespace duplication because there is one namespace. Each service
mounts its own database secret plus only the shared secrets it actually uses:

| Service | Mounts |
| --- | --- |
| `core` | `core-db`, `core-session-key`, `smtp-credentials`, `s3-credentials` |
| `geodata` | `geodata-db`, `s3-credentials` |
| `activity` | `activity-db`, `s3-credentials` |
| `gateway` | nothing — it verifies signatures with a public key compiled in |

A service never mounts another service's database secret or the core session key,
so a compromised `activity` pod cannot read credentials for `myota_core`.

#### No registry credentials in the cluster

Images are public on GHCR for now. If a private registry is ever needed, it is one
`imagePullSecret` on the namespace's `default` service account, not fourteen
copies.

## What must never appear in the repository

Enforced by a pre-commit hook and a CI job (`gitleaks`), not by discipline:

- connection strings with passwords
- private keys of any kind
- `age` private keys
- bearer tokens or API keys
- `kubectl`-applied plaintext Secret manifests
- a credential in a ConfigMap
- a secret in a workflow file, even base64-encoded or split across lines

A `.sops.yaml` recipient is public and belongs in Git. The matching private key
never does; it lives on the operator's machine at
`~/.config/sops/age/keys.txt` and in the password manager's recovery record.

## Recovery

The split makes recovery two clearly ordered steps, and the order matters:

1. **Configuration** arrives by itself. Fleet reconciles it from Git as soon as the
   cluster is registered — nothing to restore by hand.
2. **Secrets** are applied deliberately, from the encrypted files.

| Scenario | Recovery |
| --- | --- |
| Operator loses the `age` key | Restore from the password-manager record; reseal from the last known values |
| Cluster lost | Register the cluster with Fleet — config reconciles itself — then apply decrypted secrets |
| Config wrong | Revert the commit; Fleet reconciles the previous state |
| Secret compromised | Rotate at the source, reseal, re-apply, restart consumers |
| SOPS unavailable | `sops --decrypt` is the only requirement; no controller, no CRD |

Recovery does not depend on any in-cluster component. That is the whole argument.

## Checks that enforce all of this

| Check | Where | Fails when |
| --- | --- | --- |
| `gitleaks` | pre-commit + CI | a credential is committed in any form |
| Config/secret key intersection | CI | a key exists in both a service's ConfigMap and its Secret |
| SOPS recipient present | CI | a `*.sops.yaml` file does not match the policy in `.sops.yaml` |
| No plaintext `kind: Secret` | CI | a Secret manifest is committed unencrypted |
| No cluster credential in workflows | CI | a workflow references a kubeconfig or service-account token |

The key-intersection check is the one that catches the most likely real mistake:
someone adds `SMTP_PASSWORD` to the ConfigMap because the app was reading it from
the environment and the ConfigMap was the obvious place.
