# ADR-0037 — The C4 model is published as a built site, not as committed HTML

**Status:** accepted · 2026-12-02
**Provenance:** directed — the operator asked to *"publish the structurizr diagrams under
https://myota-test-struct.ea7klk.es"*. What was left to decide was how the site gets there and how
it stays the same as the model.

## Context

`docs/architecture/structurizr/workspace.dsl` is the authoritative C4 model. Until now the only
way to look at it was to open the DSL in the Structurizr playground or run the CLI locally — and
the playground, as this repository's own README records, rejects a model that the local validator
accepts. A model nobody can see without tooling is a model that goes stale unnoticed, which is
exactly what A20's audit found: the DSL called core's relay "planned and not built" while four
relay Deployments ran.

Three facts shaped the publication:

1. **The export is large and generated.** `structurizr-cli export -format static` produces 34
   files and ~3 MiB, most of it vendored jquery, bootstrap and lodash. Committing it puts a second
   copy of the truth in git and makes "is the deployed diagram older than the model?" a question
   nobody can answer from the repository.
2. **The export silently produces nothing useful without Graphviz.** The views use `autolayout`;
   without `dot` the CLI writes the site, fails half-way through layout, and leaves a page that
   loads and draws nothing. "The export exited 0" and "a diagram appears" are different claims.
3. **The cluster already has a pattern for a static tree.** Both front ends are nginx images with
   a read-only root filesystem, an `IngressRoute` on `websecure` with `certResolver:
   acmeresolver`, and a digest pin in the Fleet values.

## Decision

**The model is published at `myota-test-struct.ea7klk.es` by building an image in CI from the
model, verifying it in a browser, and pinning the digest.**

- **The model is the source; the site is a build artifact.** `.github/workflows/structurizr-site.yml`
  runs the export on every change to the DSL, then `tools/check_structurizr_site.mjs` loads the
  result in Chromium and fails unless a diagram draws — an SVG with real text and more than three
  groups. It also decodes `workspace.js` and checks the workspace name, so an export of a stale
  copy cannot pass.
- **The image is pinned by digest**, like every other image this project publishes, and the chart
  deploys it from `deploy/myota/templates/deployment-structurizr.yaml`. The digest is what makes
  "which model is that host serving?" answerable: the commit that pinned it.
- **Off in the chart's defaults, on in an environment with a hostname.** `structurizr.enabled`
  is `false` in `values.yaml`; the test environment turns it on. Documentation is not a service the
  platform needs in order to run, and an environment without a hostname for it should not render a
  Deployment nobody can reach.
- **The workload is a front end in shape**: nginx on 8080, read-only root filesystem, the three
  emptyDir mounts nginx needs, its own `Referrer-Policy: no-referrer` (unlike the console, nothing
  here draws from a third-party tile server), a CSP with `script-src 'self'`, and an `IngressRoute`
  carrying `helm.sh/resource-policy: keep`.
- **It takes no `/v1` route and is not in `web.apps`.** It is not a front end and must not inherit
  the API routing or the participant/admin host pairing.

## Alternatives

- **Commit the exported site under `docs/`** and serve it from a ConfigMap or a baked image. It
  makes the deployment independent of CI, at the cost of ~3 MiB of vendored third-party code in
  git and two sources of truth for one model. Rejected.
- **Serve the DSL to the Structurizr playground from the repository** and link to it. The
  playground is where the recorded grammar traps happened; a link that fails on a model the local
  validator accepts is a worse experience than no link. Rejected.
- **A runtime exporter**: a CronJob or init container that runs the CLI and writes to a PVC. It
  needs a Java runtime and Graphviz in the cluster, and the site would change without a commit —
  the property the digest pin exists to prevent. Rejected.
- **Include `!docs` and `!decisions` in the workspace** so the site also renders the architecture
  pages and the ADRs. Attractive, and deferred rather than rejected: Structurizr's docs feature
  expects its own numbering and resolves links differently from the repository, and a
  half-working documentation tab is worse than a views-only site that is entirely correct. It is
  the obvious next step if the site earns its keep.

## Consequences

- The model is one URL away, always the version of the commit that built it, with no local
  tooling required to read it.
- A model change that breaks the layout fails the build before it can be published, which is a
  second line of defence behind `tools/check_diagrams.py`'s compilation check.
- Adding a second published environment (production) is a values change — `structurizr.enabled`
  and `host` — not a new template.

**Cost.** A merge that touches the DSL now waits for a Java runtime, a browser and a Docker build
— a few minutes — before the site updates. The alternative is a stale diagram, and the whole point
of this ADR is that the diagram is the thing people trust.

**Cost, and three defects that proved the point.**

- **The publish step published and could not pin.** The checkout had `persist-credentials:
  false`, so the push had no credential and the image existed with nothing pointing at it. The
  workflow now documents why this one, alone among the read-only ones, persists them.
- **The first model was unreadable on the site it published.** Every element carried a
  paragraph, so each box was as large as its description; the viewer zoomed out to fit and the
  container view became a grey web of boxes and labels. Every structural check passed — the
  DSL compiled, the links resolved, the site drew — because none of them asked whether a person
  could read it. The fix is three rules now enforced by `tools/check_diagrams.py`: short
  descriptions (≤ 60 characters; the detail lives in the architecture docs), `autolayout` on
  every dynamic view (without it the export writes every element at (0,0), which is why the
  dynamic views were a knot), and a deployment view that includes a subset of instances rather
  than all twelve. AGENTS §13 carries the same rules.
- **The web server's CSP blocked the export's own inline script.** `script-src 'self'` looked
  correct — the export loads fourteen scripts from files — but `index.html` also carries one
  inline block the CLI writes, so the deployed page answered `200` and drew nothing, with the
  refusal only in the browser console. The policy now allows inline scripts, and
  `tools/check_structurizr_site.mjs` compares the export against the CSP in the image's
  `nginx.conf` before the image is built. Both were found by pointing the checker at the
  **deployed host**, which is why it takes a URL as well as a directory: it is the only mode
  that exercises the server's real headers.

## Verification

- `node tools/check_structurizr_site.mjs` — the export loads, draws (`132 group(s) · 1841
  characters`), decodes to workspace `MyOTA` with 5 view sets, and raises no console error or
  failed request.
- `.github/workflows/structurizr-site.yml` run for `52d0261` — export, browser check, build and
  push all succeeded; the pin failed on credentials, which is what the workflow fix addresses.
- The deployed site: `https://myota-test-struct.ea7klk.es` serving
  `structurizr@sha256:3201b463…`, pinned in `deploy/fleet/myota-test/values.yaml` and reconciled
  by Fleet — one replica Ready, HTTP/2 `200`, a Let's Encrypt certificate for the host, and the
  headers above.
- `node tools/check_structurizr_site.mjs https://myota-test-struct.ea7klk.es` — the diagram
  draws, with no console error and no failed request. The same check against a local
  export proves the *model*, and against the host proves the *policy*.
- `helm template … --show-only templates/deployment-structurizr.yaml` renders one Service, one
  Deployment and one IngressRoute with `Host(\`myota-test-struct.ea7klk.es\`)`.
