# Fleet definitions

One directory per environment, holding the `fleet.yaml` Fleet reads and the values for that
environment. The chart is not here — it is published to GHCR and pinned by version.
`deploy/fleet/myota/bootstrap.yaml` holds the cluster objects that make the workspace exist.

- `myota-test/` — namespace `myota-test`, `https://myota-test.ea7klk.es` and
  `https://myota-admin-test.ea7klk.es`.
- `myota/` — production. Not deployed. It shares the name `myota` with the workspace itself,
  which is accepted and recorded in [ADR-0010](../../docs/decisions/0010-workspace-and-production-share-a-name.md).

## The flow

A commit to `main` that touches `deploy/myota/` publishes a chart; a commit that touches
`deploy/fleet/<environment>/` changes what is deployed. Fleet polls the repository, builds a
bundle from the `fleet.yaml` it finds under the GitRepo's `paths`, and the cluster converges.
Nothing applies manifests by hand to ship, and nothing is deployed to test that is not in a
commit.

The GitRepo lives in the workspace namespace `myota`, not in the namespace it deploys to. That
is Fleet's model: the workspace holds the *intent*, the workloads land in `myota-test`.

## The chart is published, not vendored

```yaml
helm:
  chart: oci://ghcr.io/myota-platform/charts/myota
  version: 0.1.0
  valuesFiles:
    - values.yaml
```

`deploy/myota` is packaged and pushed by the `publish-chart` job in
[`.github/workflows/deploy.yml`](../../.github/workflows/deploy.yml), using the `GITHUB_TOKEN`
the workflow already has. The package is public, so Fleet — and anyone else — pulls it without
a credential. Fleet downloads the OCI chart itself and unrolls it into the bundle, so
`valuesFiles` still come from the bundle directory.

**Publish it only from the workflow.** A package pushed from a laptop with a personal token
is created *private and unlinked*, and GitHub has no API left that can change a package's
visibility — REST exposes only `GET`, `DELETE`, `restore` and `versions`. The only remedy is to
delete the package and let the job recreate it. The job pulls the chart back with an empty
registry config after pushing, so a private package fails CI rather than a Fleet reconcile.

**A published version is immutable.** Re-publishing changed content under an existing version
fails the job with a message naming the two files to edit:

```
myota 0.1.0 is already published with different contents.
Bump version in deploy/myota/Chart.yaml and in deploy/fleet/*/fleet.yaml, then merge.
```

Re-running the job on unchanged content is a no-op instead of a failure, so a re-run or a force
push does not turn the branch red. `tools/check_fleet_bundles.py` then asserts that every
bundle's `version` equals `deploy/myota/Chart.yaml`, because a published chart nobody points at
is a deploy that never happens.

Why not a chart inside the bundle:

- **It is a second copy.** The deployment definition would exist once per environment, and the
  copy that matters is the one nobody edited.
- **A packaged `.tgz` does not deploy.** Fleet stores the archive as an encoded blob, the agent
  cannot load it as a chart, and it falls back to a synthesised chart with no manifests: Helm
  reports the release `deployed`, the bundle reports `Ready`, and the namespace stays empty.
- **A chart directory does deploy, and was what F6 shipped** — 19 files copied per environment
  by a script, guarded by a drift check. That worked and is gone: the registry does the same
  job without a copy, and the version pin is a stronger guarantee than a file comparison.

## Three silent failures, and what each one looks like

All three produce a green GitRepo and no workload. They are recorded because each one cost
time, and because the display alone does not distinguish them.

**1. No `BundleNamespaceMapping`.** Fleet resolves target clusters inside the bundle's own
namespace plus the namespaces matched by every `BundleNamespaceMapping` in that namespace. The
local cluster is in `fleet-local`. Without a mapping, `targets: [{clusterName: local}]` matches
nothing: the GitRepo shows `0/0`, the bundle shows `Ready` with an empty partition, and no
`BundleDeployment` exists anywhere. The fix is the `local-cluster` mapping in
`myota/bootstrap.yaml` — and the bundle must also carry the
`fleet.spainip.es/workspace: myota` label the mapping selects on.

**2. `targets` in both `fleet.yaml` and the GitRepo.** Fleet appends a `fleet.yaml`'s targets to
the GitRepo's, so declaring `clusterName: local` in both yields two identical targets and again
no `BundleDeployment`, with no error and no event. Targeting belongs in the GitRepo, which is the
per-environment object. `tools/check_fleet_bundles.py` rejects `targets` in a bundle.

**3. A chart that cannot be loaded.** A packaged `.tgz` inside the bundle installs an empty
release; a chart path outside the bundle directory resolves in the clone but those files are
never shipped. Both report `Ready` with nothing running. The published OCI chart removes the
question — the reference either resolves in the registry or the bundle fails loudly.

## Deploying by hand, when you must

`bootstrap.yaml` is the only hand-applied file. It is idempotent:

```sh
export KUBECONFIG=/etc/rancher/k3s/k3s.yaml
kubectl apply -f deploy/fleet/myota/bootstrap.yaml
kubectl -n myota get gitrepo myota-test        # 1/1 when the bundle is ready
```

To make Fleet rebuild a bundle from the current commit — after changing `fleet.yaml`, the pinned
chart version, or the GitRepo's labels — bump `spec.forceSyncGeneration` on the GitRepo. Fleet
treats an unchanged commit as an unchanged bundle and otherwise keeps the bundle it already
built, which means a label change does not propagate.

## When a deploy fails

Every bundle sets `helm.atomic: true`, and `tools/check_fleet_bundles.py` fails when one does not.
That is the difference between a failed deploy and a wedged environment.

### What atomic buys

`helm upgrade --wait` that times out leaves the release **`pending-upgrade`** with the unready
resources applied. Helm then refuses every later operation on that release with

```
another operation (install/upgrade/rollback) is in progress
```

so Fleet cannot deploy the fix — and because the existing workload is unready, Fleet also refuses
to apply a new bundle over it. A two-sided deadlock: the broken revision cannot succeed and the
corrected one cannot land. This happened once while deploying `geodata`, and clearing it took a
manual `helm rollback`, a delete of the pending release Secret and a delete of the
BundleDeployment.

`atomic` is set on every bundle because it is the right default and it does help — when
**Helm's own** `--wait` times out, Helm rolls the release back inside the same operation.

**It is not sufficient, and X19 measured that.** On Fleet v0.16.2 with a workload that can never
become ready, a failed upgrade still left the release `pending-upgrade` with `atomic: true`:

```
$ helm -n myota-x19-probe history myota-x19
4        deployed          Rollback to 2
5        pending-upgrade   Preparing upgrade      ← the failing revision
```

Fleet waits for the applied resources itself and then uninstalls on failure, and an uninstall
against a *pending* release is exactly what Helm refuses. So a bundle that cannot become ready
still wedges the environment; `atomic` narrows the window, it does not close it. The rollback in
the recovery below is what clears it, and the next sync then deploys the corrected revision with
no further step — measured: one `helm rollback`, then `forceSyncGeneration`, then `1/1`.

### First: the watchdog may have cleared it already

`fleet-watchdog` (ADR-0029) runs in the release namespace every ten minutes and deletes the newest
revision of any release left `pending-*` for more than twenty minutes. Check before reaching for
`helm rollback`:

```sh
kubectl -n $NS get cronjob fleet-watchdog
kubectl -n $NS get jobs -l app.kubernetes.io/name=fleet-watchdog \
  --sort-by=.metadata.creationTimestamp | tail -3
kubectl -n $NS logs job/$(kubectl -n $NS get jobs -l app.kubernetes.io/name=fleet-watchdog \
  --sort-by=.metadata.creationTimestamp -o jsonpath='{.items[-1:].metadata.name}')
```

A line `watchdog finished … "cleared":1` means it deleted the record and the next Fleet sync is
already free to apply the corrected bundle — go to step 4 (`forceSyncGeneration`) and stop.

**It is in dry run until an environment says otherwise.** `watchdog.dryRun: true` is the chart's
default, and a line `would clear a stuck release` is the watchdog telling you it found the same
record you are about to look at. Flip it to `false` in `deploy/fleet/<env>/values.yaml` only after
the acceptance run recorded in X30.

**When not to wait for it.** If the *replacement* revision is what is broken — an image that will
never pull — the watchdog will clear the record every twenty minutes and Fleet will keep retrying a
bundle that cannot become ready. Fix the bundle first, then force a sync; the watchdog handling the
stale record is what makes that possible without a person.

### The recovery, in order, if a release is ever stuck

Stop and read `helm history` first: it says whether the last revision is `pending-upgrade`,
`pending-rollback` or `failed`, and the three have different answers.

```sh
export KUBECONFIG=/etc/rancher/k3s/k3s.yaml
NS=myota-test

helm -n $NS history myota                 # find the last `deployed` revision number
helm -n $NS rollback myota <revision>     # 1. go back to the revision that worked
```

If `rollback` itself refuses because a pending operation holds the release:

```sh
# 2. Delete the pending release record. This changes no workload — the Secret only records the
#    release state, and the resources it names are already applied by Fleet. It is the step that
#    looks destructive and is not, and it is the step `fleet-watchdog` performs on its own after
#    twenty minutes (ADR-0029). Run it by hand when you are here now and the watchdog is in dry
#    run, or when the rollback above was refused.
kubectl -n $NS delete secret -l owner=helm,status=pending-upgrade
helm -n $NS status myota                  # now `deployed`
```

If Fleet still refuses to replace an unready workload:

```sh
# 3. Delete the Deployment, not the release. Fleet recreates it from the bundle on the next sync;
#    pods, Services, PVCs and data are untouched. This is needed only when a pod is stuck in a
#    state Helm's wait treats as terminal (CrashLoopBackOff with an image that will never pull).
kubectl -n $NS delete deploy <name>

# 4. Make Fleet rebuild the bundle from the current commit.
kubectl -n myota patch gitrepo myota-test --type merge \
  -p "{\"spec\":{\"forceSyncGeneration\":$(date +%s)}}"
```

Then fix the cause — a bad image digest in `deploy/fleet/<env>/values.yaml`, a crash-looping
migration, a chart version that was never published — and let the ordinary flow deploy it. A
deploy that failed and recovered without a manual step means `atomic` is working; a deploy that
needs any of the steps above means the release was already pending before `atomic` was set, or
something outside Helm's upgrade path failed.

### Why not `helm uninstall`

An uninstall deletes the release's resources, and `keepResources: true` plus the Namespace's
`helm.sh/resource-policy: keep` is what keeps the databases through an accidental
`kubectl delete gitrepo`. An uninstall is the one operation that would take the data with it;
rollback never does.

## Two names for one namespace

The Fleet workspace and the production environment are both called `myota`. Its workloads, its
Helm release secrets and this workspace's GitRepos share one namespace. Accepted, with the
consequences written down in
[ADR-0010](../../docs/decisions/0010-workspace-and-production-share-a-name.md). The operational
rule that follows from it: **never delete the namespace `myota`** — that is production and the
deploy intent in one command.

### What exists in production today, and what does not

The namespace is the workspace (created with `bootstrap.yaml`), so it predates the first
production deployment. What has been done to prepare it:

| Step | State |
| --- | --- |
| Namespace `myota`, labelled `fleet.spainip.es/workspace: myota` | done |
| `FleetWorkspace` and `BundleNamespaceMapping` (the bootstrap's other two objects) | done |
| `s3-credentials` Secret, keyed `access-key` / `secret-key` | **applied** (`kubectl -n myota get secret s3-credentials`) |
| The `myota-prod` Silo user and its `myota-prod-only` policy | done at provisioning; the credential the Secret holds is a key created for it |
| Buckets `myota-prod-{imports,content,records}` | done at provisioning |
| `deploy/fleet/myota/fleet.yaml` and `values.yaml` — the bundle | **not written** |
| The first `helm install` of the chart (databases, poolers, migration Job) | **not done** |
| Hostnames, DNS records and the Traefik certificate | **not decided** |

The Git file `deploy/myota/secrets/s3-credentials.myota-prod.sops.yaml` holds the *same*
credential the cluster Secret holds: both were encrypted from one value when the key was
created, so `sops --decrypt … | kubectl apply -f -` reproduces what is running rather than
restoring something older. The test file was re-encrypted from that environment's live Secret
for the same reason. **One key per environment** — rotate by creating a key, applying it, and
re-encrypting the file, never by adding a second key beside the first.

The remaining steps for a first deployment, in order, are in
[deploy/myota/README.md](../myota/README.md) § *Applying it*, with the namespace step already
done. Before the bundle is written, three decisions are missing and none of them is technical:
the production hostnames, whether production shares this cluster permanently (ADR-0010's
"revisit" case), and who holds the age key that decrypts these files.

## Secrets

Not here, by design. Database passwords and S3 credentials are SOPS-encrypted files in
`deploy/myota/secrets/`, applied by hand (ADR-0003). Configuration that is not secret goes
through `values.yaml` and the chart's ConfigMaps; a `Secret` object never enters a bundle this
workspace reconciles.
