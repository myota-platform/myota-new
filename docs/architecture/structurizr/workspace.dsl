// MyOTA — C4 model in Structurizr DSL
//
// This is the authoritative model of the system: people, the software system,
// its containers, external systems, and the relationships between them. The
// Mermaid diagrams in the sibling documents are a readable projection of this
// model. When the two disagree, this file is right and the diagram is stale.
//
// Render (requires Java 17+, or the Docker image):
//
//   structurizr-cli export -workspace workspace.dsl -format mermaid -output out
//   structurizr-cli export -workspace workspace.dsl -format plantuml -output out
//   docker run --rm -v "$PWD":/usr/local/structurizr structurizr/cli \
//     export -workspace workspace.dsl -format mermaid -output /usr/local/structurizr/out
//
// Or paste the contents into https://structurizr.com/dsl — no install needed.
//
// Validated with structurizr-cli 2025.11.09: `validate` passes and `export
// -format mermaid` produces all six views. Check it with:
//
//   python3 tools/check_diagrams.py --full
//
// Grammar notes that are easy to get wrong (each cost a debugging round):
//   - tags are ONE comma-separated string, never separate arguments
//   - softwareSystem takes name, description, tags — there is no technology field
//   - the DSL is line-oriented: "{" must end the line
//   - !identifiers hierarchical would make containers resolvable only as
//     myota.<name> from outside the software system, so it is deliberately absent
//   - a deployment view's environment name doubles as its key ([a-zA-Z0-9_-])
//   - "theme default" fetches over the network and is omitted so this validates offline

workspace "MyOTA" "Programme-agnostic outdoor activation platform for amateur radio initiatives." {

    // Flat identifiers: every element name below is unique, so relationships can use
    // short names at any scope. With `!identifiers hierarchical` a container declared
    // inside the software system would only resolve as `myota.<name>` from outside it.

    model {

        // ------------------------------------------------------------------
        // People
        // ------------------------------------------------------------------

        participant = person "Participant" "Finds eligible places, activates them, logs QSOs, and earns awards. Uses the participant login."
        administrator = person "Administrator" "Curates the place catalogue, defines programmes and policy, and runs award issuance. Uses the admin login with a second factor."

        // ------------------------------------------------------------------
        // The system
        // ------------------------------------------------------------------

        myota = softwareSystem "MyOTA" "Activation platform: spatial catalogue, activations, awards, and programme administration." {

            gateway = container "API Gateway" "Single entry point. Holds the composed OpenAPI contract, serves the playground at /docs, routes by prefix, and enforces the session audience against the route class. Stateless; no database." "Go 1.24, Chi"

            core = container "core" "Identity, credentials, sessions and MFA, callsigns, roles, programme configuration and content, and the single notification ledger with its operator surfaces (ledger, suppressions, redrive). Also the audit trail and administrator sessions. Four Deployments from one image by argument: `core` serves HTTP, `core worker` claims notification.send jobs and delivers, `core relay` publishes this service's outbox, `core puller` consumes a peer's feed (import.notify) and `core prune` runs as a nightly CronJob." "Rust 2024, Axum, SQLx"
            geodata = container "geodata" "Spatial catalogue: entities and geometry, the public list/detail reads, vector tiles built with ST_ASMVT, source adapters and imports, conflation, review, and provenance. Also proposals: the one write path a participant has, a request for review that an administrator decides. PostGIS lives only here. Three Deployments from one image: `geodata` serves HTTP, `geodata worker` runs imports and the schedule tick, `geodata relay` publishes the outbox." "Rust 2024, Axum, SQLx, geozero"
            activity = container "activity" "Activations, live QSO logging, award definitions, evaluation and issuance (issued on evidence: no approver and no queue — ADR-0036), statistics, and the two ways a wrong contact stops being wrong: a direct edit while the activation is open, and a recorded correction decision after it closes. Verifies participant tokens itself, from core's published keys; writes award certificates to the records bucket. Three Deployments from one image: `activity` serves HTTP, `activity worker` claims award.evaluate jobs, `activity relay` publishes the outbox." "Go 1.24, net/http, pgx"

            adminWeb = container "Admin Console" "Operator interface: sign-in with a second factor, imports and review, programmes and awards, identity administration. Holds no token in storage: the refresh credential is an HttpOnly cookie and the access token lives in memory." "Vue 3, Vite" "Static"
            participantWeb = container "Participant App" "Participant interface: discover, map, live activation, awards." "Svelte 5, Vite" "Static"

            coreDb = container "myota_core" "Accounts, sessions, roles, programmes, notifications, and the ops schema." "PostgreSQL 16" "Database"
            geoDb = container "myota_geo" "Entities, geometry, sources, imports, conflation, provenance, and the ops schema." "PostgreSQL 16, PostGIS" "Database"
            activityDb = container "myota_activity" "Activations, QSOs, awards, statistics, and the ops schema." "PostgreSQL 16" "Database"
        }

        // ------------------------------------------------------------------
        // External systems
        // ------------------------------------------------------------------

        objectStorage = softwareSystem "Silo object storage" "S3-compatible store (PGSTY Silo) in namespace silo, shared with other tenants. Three buckets per environment: imports (expires 30 days), content, records. Uploads use presigned URLs signed for the public host, so file bytes never traverse an API replica." "External"
        smtp = softwareSystem "SMTP Relay" "SMTP relay for outbound email. Consumed by core-worker only, from the notification ledger. An environment without a relay runs the maildrop transport instead, which writes .eml files and is refused in production." "External"
        tiles = softwareSystem "Tile server" "Raster map tiles for both front ends. Named in libs/ui-map/tiles.json; the Content-Security-Policy of each app allows exactly that host in img-src and nothing else. OpenStreetMap tile usage policy by default: attribution visible, zoom capped at 19." "External"

        // ------------------------------------------------------------------
        // Relationships — people to front ends
        // ------------------------------------------------------------------

        participant -> participantWeb "Browses places, activates, and tracks awards" "HTTPS"
        participantWeb -> tiles "Draws the basemap under the catalogue" "HTTPS, raster tiles"
        adminWeb -> tiles "Draws the basemap under the review map" "HTTPS, raster tiles"
        administrator -> adminWeb "Curates the catalogue — by import, by hand, and by deciding proposals — and administers programmes" "HTTPS"
        // A presigned URL is a capability the browser exercises itself: the bytes go from
        // the client to storage, and the API's cost per upload is a few hundred bytes of
        // JSON regardless of file size.
        administrator -> objectStorage "Uploads or downloads a file with a presigned URL" "HTTPS"

        // ------------------------------------------------------------------
        // Relationships — front ends to gateway
        // ------------------------------------------------------------------

        participantWeb -> gateway "Calls the participant API" "HTTPS, JSON"
        adminWeb -> gateway "Calls the admin API" "HTTPS, JSON"

        // ------------------------------------------------------------------
        // Relationships — gateway to services
        // ------------------------------------------------------------------

        gateway -> core "Routes /v1/auth, /v1/me, /v1/programmes, /v1/admin/auth" "HTTPS"
        gateway -> geodata "Routes /v1/entities, /v1/imports, /v1/tiles, /v1/proposals" "HTTPS"
        participant -> geodata "Reads the published catalogue and the map tiles, anonymously, and proposes a place or a correction" "HTTPS"
        gateway -> activity "Routes /v1/activations, /v1/qsos, /v1/awards, /v1/statistics" "HTTPS"

        // ------------------------------------------------------------------
        // Relationships — services to their own database
        //
        // One owner per database. Nothing else connects to it. Connections pass
        // through PgBouncer in deployment; that is infrastructure, modelled in
        // the deployment view, not a container of the system.
        // ------------------------------------------------------------------

        core -> coreDb "Reads and writes core state" "SQL"
        geodata -> geoDb "Reads and writes spatial state" "SQL"
        activity -> activityDb "Reads and writes activity state" "SQL"

        // ------------------------------------------------------------------
        // Relationships — services to external systems
        // ------------------------------------------------------------------

        geodata -> objectStorage "Streams import sources and writes attachments" "HTTPS, presigned"
        activity -> objectStorage "Stores award certificates" "HTTPS, presigned"
        core -> objectStorage "Stores callsign evidence" "HTTPS, presigned"
        core -> smtp "The worker sends verification, recovery, and address-change mail" "SMTP over TLS, or a file in test"

        // ------------------------------------------------------------------
        // Relationships — service to service
        //
        // Events are the only asynchronous path and there is no broker: each
        // service writes to its own ops.outbox_event and peers pull from it.
        // The three synchronous calls are bounded integrity checks, not request
        // composition.
        // ------------------------------------------------------------------

        core -> activity "Publishes account and programme facts" "Events, pulled"
        core -> geodata "Publishes programme and account facts" "Events, pulled"
        geodata -> activity "Publishes entity published and retired facts" "Events, pulled"
        activity -> core "Publishes award issued and activation closed facts" "Events, pulled"

        // The one authorisation decision. Every service asks `core`, with a 60-second
        // service token from the client-credentials exchange; the answer is recomputed
        // from the open grants rather than read from the caller's token.
        geodata -> core "Asks whether an account may review or import (POST /internal/authorize)" "HTTPS, 2s timeout, 60 s service token"
        geodata -> core "Reads the category vocabulary and the programme slugs, cached 5 minutes" "HTTPS, public"
        activity -> core "Asks whether an account may manage awards (POST /internal/authorize)" "HTTPS, 2s timeout, 60 s service token"
        activity -> geodata "Reads entity geometry when an activation closes" "HTTPS, 2s timeout"
        activity -> geodata "Captures the entity name and elevation at activation start" "HTTPS, 5s timeout"
        activity -> core "Asks whether the caller holds a verified callsign (POST /internal/callsigns/verify)" "HTTPS, service token"
        activity -> core "Asks whether an administrator may manage an award (POST /internal/authorize)" "HTTPS, service token"
        activity -> objectStorage "Writes an award certificate and mints a presigned download" "HTTPS, presigned"
        geodata -> activity "Reads deletion impact before retiring an entity" "HTTPS, 2s timeout"

        // ------------------------------------------------------------------
        // Deployment — local K3s, namespace myota, Fleet workspace myota
        // ------------------------------------------------------------------

        deploymentEnvironment "Local K3s" {

            deploymentNode "spainip-k3s" "Single-node K3s cluster" "K3s" {

                deploymentNode "myota" "Kubernetes namespace myota, Fleet workspace myota" "Kubernetes" {

                    infrastructureNode traefik "TLS termination, rate limiting, circuit breaking, retries. Single ingress; counters are global." "Traefik"
                    infrastructureNode pgbouncer "Transaction-mode pooler, one instance per database. Replicas hold pools of 20; the pooler presents 25 server connections regardless of replica count." "PgBouncer"
                    infrastructureNode fleetConfig "Non-secret configuration, reconciled from Git by Fleet. A change is a pull request; a rollback is a revert." "Kubernetes ConfigMap"
                    infrastructureNode sopsSecrets "SOPS-encrypted secrets under deploy/myota/secrets. Applied by an operator step, never reconciled, because an automated sync that can decrypt is an automated sync that can leak. The age recipient is shared: myota and bminfo hold ciphertexts under it, and it is rotated before production is deployed (ADR-0030) because thirteen public chart versions shipped these files before X20 deleted them." "SOPS + age"
                    infrastructureNode signingSecret "myota-core-signing: the Ed25519 seed that signs access and service tokens, and the AES-256-GCM key that encrypts TOTP seeds at rest. Read only by core; the gateway fetches the public half as a JWKS." "Kubernetes Secret"
                    infrastructureNode serviceClients "myota-core-service-clients: one credential per calling service, exchanged for a 60-second service token. Absent means no service may call an internal endpoint." "Kubernetes Secret"
                    infrastructureNode releaseRecords "Helm release records: one Secret per revision, written by Helm and read only for its labels (owner, status, name, version). Deleting the newest record of a release left pending past twenty minutes is what frees the release." "Kubernetes Secret"
                    infrastructureNode fleetWatchdog "fleet-watchdog: a CronJob every ten minutes that deletes a release record stuck pending-install, pending-upgrade or pending-rollback (ADR-0029). Deletes rather than rolls back, because a rollback needs write access to every workload in the namespace. Dry run by default in both the chart and the program." "Go 1.24, client-go"

                    containerInstance gateway

                    containerInstance core
                    coreWorker = containerInstance core "worker" "Claims notification.send: renders the template, sends it, records the attempt."
                    coreRelay = containerInstance core "relay" "Publishes this service's outbox events, then idles."
                    corePuller = containerInstance core "puller" "Consumes geodata's event feed into import.notify jobs, one cursor."
                    corePrune = containerInstance core "prune" "Nightly CronJob: deletes expired rows in bounded batches (retention.md)."

                    containerInstance geodata
                    geodataWorker = containerInstance geodata "worker" "Runs imports, and on every tick turns a due import_schedule row into one import.refresh job — the slot is claimed through ops.job's unique (kind, scheduled_for) index."
                    geodataRelay = containerInstance geodata "relay" "Publishes this service's outbox events."

                    containerInstance activity
                    activityWorker = containerInstance activity "worker" "Claims award.evaluate and keeps progress current after a close or a correction."
                    activityRelay = containerInstance activity "relay" "Publishes this service's outbox events."

                    containerInstance adminWeb
                    containerInstance participantWeb

                    containerInstance coreDb
                    containerInstance geoDb
                    containerInstance activityDb
                }
            }
        }
    }

    // The watchdog and the release records are deployment-only nodes, and this Structurizr
    // version cannot resolve a relationship between them ("source element does not exist" at
    // every position tried, including hierarchical identifiers). The two nodes and their
    // descriptions carry the fact; the repair flow is a Mermaid diagram in the architecture
    // README, which is the other half of the rule in §13.

    // ----------------------------------------------------------------------
    // Views
    // ----------------------------------------------------------------------

    views {

        systemContext myota "SystemContext" "Who uses MyOTA and what it depends on." {
            include *
            autolayout lr
        }

        container myota "Containers" "Services, front ends, and one database each." {
            include *
            autolayout lr
        }

        container myota "DataOwnership" "Which container owns which database, and nothing else connects." {
            include core
            include geodata
            include activity
            include coreDb
            include geoDb
            include activityDb
            autolayout lr
        }

        // The import pipeline as a numbered flow. Steps run in declaration
        // order and must correspond to relationships declared above.
        dynamic myota "ImportPipeline" "An administrator imports a geodata source and publishes the result." {
            administrator -> adminWeb "Opens an upload session for a source file"
            adminWeb -> gateway "POST /v1/imports/uploads"
            gateway -> geodata "Records the declared size and checksum, mints presigned part URLs"
            administrator -> objectStorage "PUTs each part straight to storage"
            adminWeb -> gateway "POST /v1/imports/uploads/{id}/complete"
            gateway -> geodata "Assembles, reads the object back, verifies size and SHA-256, writes the snapshot"
            administrator -> adminWeb "Starts a run from the snapshot"
            adminWeb -> gateway "POST /v1/imports"
            gateway -> geodata "Writes import_run and ops.job in one transaction"
            geodata -> objectStorage "The worker claims the job and streams the object"
            geodata -> geoDb "Stages candidates, validates geometry in PostGIS, scores conflation with the weights the category's row gives"
            administrator -> adminWeb "Tunes the weights for a category, or for one programme"
            adminWeb -> gateway "PUT /v1/admin/conflation-weights/{categoryCode}"
            gateway -> geodata "Validates the weights sum to 1 and the category exists"
            administrator -> adminWeb "Reviews candidates and decides each proposed match"
            adminWeb -> gateway "POST /v1/imports/{id}/publish"
            gateway -> geodata "Queues promotion of at most 300 candidates"
            geodata -> geoDb "Promotes in one transaction: entities, provenance, outbox"
        }

        // A place written by hand, corrected, and published.
        dynamic myota "EntityAuthoring" "An administrator writes a place, corrects it, and publishes it." {
            administrator -> adminWeb "Writes a place that no source file carries"
            adminWeb -> gateway "POST /v1/entities"
            gateway -> geodata "Checks geodata.import and the programme's geometry policy"
            geodata -> geoDb "Writes the entity in draft with kind=manual provenance and an audit row"
            administrator -> adminWeb "Corrects a coordinate"
            adminWeb -> gateway "PATCH /v1/entities/{id} with the revision it read"
            gateway -> geodata "A stale revision is refused"
            geodata -> geoDb "revision + 1, entity_review, and an audit row with before and after"
            administrator -> adminWeb "Publishes it"
            adminWeb -> gateway "POST /v1/entities/{id}/publish"
            gateway -> geodata "Checks geodata.review and re-checks the geometry policy"
            geodata -> geoDb "Sets published_at and enqueues entity.published.v1"
            activity -> core "Pulls geodata.entity.published.v1 and learns the place is activatable"
        }

        // Registration and activation, end to end.
        dynamic myota "RegistrationFlow" "A participant registers and activates their account." {
            participant -> participantWeb "Submits the registration form"
            participantWeb -> gateway "POST /v1/auth/register"
            gateway -> core "Creates a pending account and a verification token"
            core -> coreDb "Commits account, token and notification in one transaction"
            core -> smtp "Sends account-verify.v1 with a single-use link"
            participant -> participantWeb "Clicks the link in the mail"
            participantWeb -> gateway "POST /v1/auth/verify-email with the token from the link"
            gateway -> core "Redeems the token: purpose and address checked, marked used"
            core -> coreDb "account.status becomes active, session issued"
            core -> smtp "Sends account-welcome.v1"
        }

        // A callsign claim is reviewed. The decision is attributed, and the reason is what
        // the participant is told.
        dynamic myota "CallsignReview" "Support reviews a callsign claim." {
            administrator -> adminWeb "Opens the Participants section"
            adminWeb -> gateway "GET /v1/admin/identity/participants/{id}"
            gateway -> core "Reads the account, its callsigns and their evidence"
            core -> coreDb "Reads account, callsign, callsign_evidence"
            administrator -> adminWeb "Records a decision, with a reason"
            adminWeb -> gateway "POST …/callsigns/{cid}/verify or /reject"
            gateway -> core "Checks identity.participants.manage, updates the callsign and its evidence"
            core -> coreDb "Writes lifecycle_status, decided_by, decided_at, decision_note"
        }

        // A programme becomes live. The event is the only way the services that accept
        // submissions learn the programme's categories.
        // A programme's rules pass through a draft, a review and a publication. The draft is
        // editable only while it is still a draft: a submitted or approved draft is what a
        // reviewer signed off on, and a published version is what an award was evaluated
        // under. Correcting either means a new draft, which is why the console can also
        // correct a draft and read the version history it is replacing.
        dynamic myota "ProgrammePublish" "An administrator drafts, corrects and publishes a programme's rules." {
            administrator -> adminWeb "Composes the rules from the catalogue"
            adminWeb -> gateway "GET /v1/admin/programme-rules"
            gateway -> core "Serves the rule catalogue: ids, parameters, bounds, exclusions"
            administrator -> adminWeb "Corrects a draft's rules"
            adminWeb -> gateway "PATCH /v1/admin/programmes/{id}/policy-drafts/{draftId}"
            gateway -> core "Checks programmes.manage and freshness"
            core -> coreDb "Rewrites rules while status=draft; a submitted draft refuses the write"
            administrator -> adminWeb "Publishes the programme"
            adminWeb -> gateway "POST /v1/admin/programmes/{id}/publish"
            gateway -> core "Checks programmes.manage and freshness"
            core -> coreDb "Sets status=active, writes the outbox event in the same transaction"
            geodata -> core "Pulls core.programme.published.v1 on its next cycle"
            activity -> core "Pulls core.programme.published.v1 on its next cycle"
            administrator -> adminWeb "Publishes a new policy version"
            adminWeb -> gateway "POST /v1/admin/programmes/{id}/policy-drafts/{draftId}/publish"
            gateway -> core "Checks programmes.manage and freshness"
            core -> coreDb "Adds revision 1, the immutable version and the outbox event in one transaction"
            geodata -> core "Pulls core.programme.updated.v1 and replaces the categories it cached"
            activity -> core "Pulls core.programme.updated.v1 and replaces the rules it cached"
            adminWeb -> gateway "GET /v1/admin/programmes/{id}/policy-versions"
            gateway -> core "Serves the immutable history, newest first"
        }

        // An administrator signs in. The password buys a challenge; only a second
        // factor buys a session, and the gateway refuses the session's audience on any
        // route that did not issue it.
        dynamic myota "AdminSignIn" "An administrator signs in with a password and a TOTP code." {
            administrator -> adminWeb "Enters address and password"
            adminWeb -> gateway "POST /v1/admin/auth/login"
            gateway -> core "Verifies the password, finds a confirmed factor, issues a challenge"
            core -> coreDb "Writes mfa_challenge, the failed-attempt count, the audit row"
            administrator -> adminWeb "Enters the six-digit code"
            adminWeb -> gateway "POST /v1/admin/auth/mfa/challenge"
            gateway -> core "Consumes the challenge and creates the session"
            core -> coreDb "Commits auth_session with audience=admin and the access token id"
            adminWeb -> gateway "Stores no token; the browser holds the __Host-myota_admin_sid cookie"
            administrator -> adminWeb "Lands on the console with an administrator session"
        }

        // One service asking whether an account may do something.
        dynamic myota "AuthorizeDecision" "geodata asks core whether an account may review an entity." {
            geodata -> core "POST /internal/token with its own credential"
            core -> coreDb "Compares the credential and records nothing: the token is stateless"
            geodata -> core "POST /internal/authorize with the account, scope and programme"
            core -> coreDb "Re-reads the open grants and the session"
            core -> geodata "200 {allowed, effectiveScopes} — a refusal is an answer, not an error"
        }

        // The messaging path, to make the absence of a broker explicit.
        dynamic myota "EventDelivery" "How a fact reaches another service without a broker." {
            core -> coreDb "Writes the fact to ops.outbox_event in the domain transaction"
            activity -> core "Pulls GET /internal/events?after=<seq>"
            activity -> activityDb "Inserts an idempotent ops.job and advances the cursor"
        }

        // A participant proposes a place, and an administrator's decision is what creates it.
        dynamic myota "Proposal" "A participant proposes a place; a reviewer decides it." {
            participant -> participantWeb "Finds a summit the catalogue does not have"
            participantWeb -> gateway "POST /v1/proposals"
            gateway -> geodata "Validates the geometry against the programme's accepted types"
            geodata -> core "Asks whether the account may propose, and reads the programme's default entity type"
            geodata -> geoDb "Writes the proposal in open; nothing in entity changes"
            administrator -> adminWeb "Opens the review queue"
            adminWeb -> gateway "GET /v1/admin/proposals"
            gateway -> geodata "Serves the queue, oldest first"
            administrator -> adminWeb "Approves it"
            adminWeb -> gateway "POST /v1/admin/proposals/{id}/approve"
            gateway -> geodata "Checks geodata.review for that programme"
            geodata -> geoDb "One transaction: the entity in draft, its provenance, and the decision"
        }

        // A wrong contact after the activation closed: a request, a decision, and an evaluation.
        dynamic myota "QsoCorrection" "A participant requests a correction to a closed contact; a reviewer decides it." {
            participant -> participantWeb "Notices the logged band is wrong"
            participantWeb -> gateway "POST /v1/qsos/{id}/corrections"
            gateway -> activity "Refuses it while the activation is open, naming the direct edit"
            activity -> activityDb "Writes qso_correction in requested, with the changes and the reason"
            administrator -> adminWeb "Opens the correction queue"
            adminWeb -> gateway "GET /v1/admin/qso-corrections"
            gateway -> activity "Checks activity.review with core, then serves the queue oldest first"
            administrator -> adminWeb "Approves it, with a note"
            adminWeb -> gateway "POST /v1/admin/qso-corrections/{id}/approve"
            gateway -> activity "Checks activity.review"
            activity -> activityDb "One transaction: the contact, the decision, and the evaluation job"
            activity -> activityDb "The worker evaluates and sets award_progress.satisfied"
        }

        // A role change and what it invalidates.
        dynamic myota "RoleChange" "An administrator grants a role, and the consumer learns." {
            administrator -> adminWeb "Grants a role from the Admins section"
            adminWeb -> gateway "POST /v1/admin/auth/reauth — password and code, because the session must be fresh"
            gateway -> core "Records fresh_until on the session"
            adminWeb -> gateway "POST /v1/admin/identity/admins/{id}/roles"
            gateway -> core "Forwards with the administrator session"
            core -> coreDb "Checks the conferred scopes ⊆ actor_scopes, writes account_role (with its narrowing) and the outbox event"
            geodata -> core "Pulls the role-changed event on its next cycle"
            geodata -> core "Asks again; the cached decision is no longer used"
        }

        deployment myota "Local K3s" "LocalK3s" "Deployment on the local K3s cluster." {
            include *
            autolayout lr
        }

        styles {
            element "Person" {
                shape Person
            }
            element "Database" {
                shape Cylinder
            }
            element "External" {
                background "#fbfcfb"
            }
            element "Static" {
                background "#fbfcfb"
            }
        }

    }
}
