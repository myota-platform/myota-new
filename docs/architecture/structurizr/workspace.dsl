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

        participant = person "Participant" "Activates places and logs contacts"
        administrator = person "Administrator" "Curates the catalogue and programmes"

        // ------------------------------------------------------------------
        // The system
        // ------------------------------------------------------------------

        myota = softwareSystem "MyOTA" "Activation platform for radio programmes" {

            gateway = container "API Gateway" "Single entry point; holds the contract" "Go, Chi"

            core = container "core" "Identity, authority, programmes, mail" "Rust, Axum, SQLx"
            geodata = container "geodata" "Spatial catalogue, imports, proposals" "Rust, Axum, SQLx, geozero"
            activity = container "activity" "Activations, awards, statistics" "Go, net/http, pgx"

            adminWeb = container "Admin Console" "Operator interface" "Vue 3, Vite" "Static"
            participantWeb = container "Participant App" "Participant interface" "Svelte 5, Vite" "Static"

            coreDb = container "myota_core" "Accounts, roles, programmes, mail" "PostgreSQL 16" "Database"
            geoDb = container "myota_geo" "Entities, geometry, imports" "PostgreSQL 16, PostGIS" "Database"
            activityDb = container "myota_activity" "Activations, QSOs, awards" "PostgreSQL 16" "Database"
        }

        // ------------------------------------------------------------------
        // External systems
        // ------------------------------------------------------------------

        objectStorage = softwareSystem "Silo object storage" "S3-compatible object store" "External"
        // The relay is real, not hypothetical: the mailcow instance this server already runs
        // (X33). Its settings are a ConfigMap and its password a Secret — deployment detail
        // that would be two orphan boxes in the deployment view, so the wiring is drawn in
        // `email-flows.md` and stated here rather than added as unconnected nodes.
        smtp = softwareSystem "SMTP Relay" "mail.spainip.es:587, STARTTLS" "External"
        tiles = softwareSystem "Tile server" "Raster map tiles" "External"

        // ------------------------------------------------------------------
        // Relationships — people to front ends
        // ------------------------------------------------------------------

        participant -> participantWeb "Uses" "HTTPS"
        participantWeb -> tiles "Draws the basemap" "HTTPS"
        adminWeb -> tiles "Draws the basemap" "HTTPS"
        administrator -> adminWeb "Uses" "HTTPS"
        // A presigned URL is a capability the browser exercises itself: the bytes go from
        // the client to storage, and the API's cost per upload is a few hundred bytes of
        // JSON regardless of file size.
        administrator -> objectStorage "Uploads with a presigned URL" "HTTPS"

        // ------------------------------------------------------------------
        // Relationships — front ends to gateway
        // ------------------------------------------------------------------

        participantWeb -> gateway "Calls the API" "HTTPS, JSON"
        adminWeb -> gateway "Calls the API" "HTTPS, JSON"

        // ------------------------------------------------------------------
        // Relationships — gateway to services
        // ------------------------------------------------------------------

        gateway -> core "Routes /v1/auth, /v1/me, /v1/admin" "HTTPS"
        gateway -> geodata "Routes /v1/entities, /v1/imports" "HTTPS"
        gateway -> activity "Routes /v1/activations, /v1/awards" "HTTPS"

        // ------------------------------------------------------------------
        // Relationships — services to their own database
        //
        // One owner per database. Nothing else connects to it. Connections pass
        // through PgBouncer in deployment; that is infrastructure, modelled in
        // the deployment view, not a container of the system.
        // ------------------------------------------------------------------

        core -> coreDb "Reads and writes" "SQL"
        geodata -> geoDb "Reads and writes" "SQL"
        activity -> activityDb "Reads and writes" "SQL"

        // ------------------------------------------------------------------
        // Relationships — services to external systems
        // ------------------------------------------------------------------

        geodata -> objectStorage "Streams imports; stores attachments" "HTTPS, presigned"
        activity -> objectStorage "Stores award certificates" "HTTPS, presigned"
        core -> objectStorage "Stores callsign evidence" "HTTPS, presigned"
        core -> smtp "Sends account mail" "SMTP over TLS"

        // ------------------------------------------------------------------
        // Relationships — service to service
        //
        // Events are the only asynchronous path and there is no broker: each
        // service writes to its own ops.outbox_event and peers pull from it.
        // The three synchronous calls are bounded integrity checks, not request
        // composition.
        // ------------------------------------------------------------------

        core -> activity "Publishes events" "pulled by activity"
        core -> geodata "Publishes events" "pulled by geodata"
        geodata -> activity "Publishes events" "pulled by activity"
        activity -> core "Publishes events" "pulled by core"

        // The one authorisation decision. Every service asks `core`, with a 60-second
        // service token from the client-credentials exchange; the answer is recomputed
        // from the open grants rather than read from the caller's token.
        geodata -> core "Asks authorisation; reads the catalogue" "HTTPS, service token"
        activity -> core "Asks authorisation and callsign facts" "HTTPS, service token"
        activity -> geodata "Reads entity geometry" "HTTPS"
        activity -> geodata "Reads name and elevation" "HTTPS"

        // ------------------------------------------------------------------
        // ------------------------------------------------------------------
        // Deployment — local K3s, namespace myota, Fleet workspace myota
        //
        // Every instance carries a variable so the two deployment views can include a
        // *subset*: including everything produces one edge per pair of instances, and three
        // containers with four, three and three instances multiply a single relationship into
        // a dozen. The split is by concern — the request path, and the background work.
        // ------------------------------------------------------------------

        deploymentEnvironment "Local K3s" {

            deploymentNode "spainip-k3s" "Single-node K3s cluster" "K3s" {

                deploymentNode "myota" "Namespace myota-test; Fleet workspace myota" "Kubernetes" {

                    infrastructureNode traefik "TLS, rate limiting, retries" "Traefik" "Infrastructure,Ingress"
                    infrastructureNode pgbouncer "One pooler per database" "PgBouncer" "Infrastructure,Pooler"
                    infrastructureNode fleetConfig "Reconciled from Git" "ConfigMap" "Infrastructure,Config"
                    infrastructureNode sopsSecrets "Applied by an operator" "SOPS + age" "Infrastructure,Config"
                    infrastructureNode signingSecret "Token and TOTP keys" "Secret" "Infrastructure,Config"
                    infrastructureNode serviceClients "Service tokens" "Secret" "Infrastructure,Config"
                    infrastructureNode releaseRecords "Helm release records" "Secret" "Infrastructure,Config"
                    infrastructureNode fleetWatchdog "Clears stuck releases" "Go, client-go" "Infrastructure,Watchdog"

                    gatewayIn = containerInstance gateway
                    adminWebIn = containerInstance adminWeb
                    participantWebIn = containerInstance participantWeb

                    coreIn = containerInstance core
                    coreWorker = containerInstance core "worker" "Sends queued mail"
                    coreRelay = containerInstance core "relay" "Publishes the outbox"
                    corePuller = containerInstance core "puller" "Consumes geodata's feed"
                    corePrune = containerInstance core "prune" "Nightly retention sweep"

                    geodataIn = containerInstance geodata
                    geodataWorker = containerInstance geodata "worker" "Runs imports and the schedule tick"
                    geodataRelay = containerInstance geodata "relay" "Publishes the outbox"

                    activityIn = containerInstance activity
                    activityWorker = containerInstance activity "worker" "Evaluates awards"
                    activityRelay = containerInstance activity "relay" "Publishes the outbox"

                    coreDbIn = containerInstance coreDb
                    geoDbIn = containerInstance geoDb
                    activityDbIn = containerInstance activityDb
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

        // No separate "data ownership" view. Including the three services and their databases
        // also includes the relationships between the services, and those edges' labels land on
        // the boxes in a six-element picture — measured at two layouts, both worse than not
        // drawing it. The ownership rule is visible in the Containers view, where each database
        // sits beside the service that owns it, and is stated in `data-model.md`.

        // The import pipeline as a numbered flow. Steps run in declaration
        // order and must correspond to relationships declared above.
        dynamic myota "ImportPipeline" "An administrator imports a geodata source and publishes the result." {
            administrator -> adminWeb "Opens an upload session for a source file"
            adminWeb -> gateway "POST /v1/imports/uploads"
            gateway -> geodata "Records size/checksum; mints part URLs"
            administrator -> objectStorage "PUTs each part straight to storage"
            adminWeb -> gateway "POST …/uploads/{id}/complete"
            gateway -> geodata "Assembles, verifies the checksum, writes the snapshot"
            administrator -> adminWeb "Starts a run from the snapshot"
            adminWeb -> gateway "POST /v1/imports"
            gateway -> geodata "Writes import_run and ops.job in one transaction"
            geodata -> objectStorage "The worker claims the job and streams the object"
            geodata -> geoDb "Stages candidates; validates and scores them"
            administrator -> adminWeb "Tunes the weights for a category, or for one programme"
            adminWeb -> gateway "PUT …/conflation-weights/{code}"
            gateway -> geodata "Validates the weights sum to 1 and the category exists"
            administrator -> adminWeb "Reviews candidates and decides each proposed match"
            adminWeb -> gateway "POST …/imports/{id}/publish"
            gateway -> geodata "Queues promotion of at most 300 candidates"
            geodata -> geoDb "Promotes in one transaction: entities, provenance, outbox"
            autolayout lr
        }

        // A place written by hand, corrected, and published.
        dynamic myota "EntityAuthoring" "An administrator writes a place, corrects it, and publishes it." {
            administrator -> adminWeb "Writes a place that no source file carries"
            adminWeb -> gateway "POST /v1/entities"
            gateway -> geodata "Checks geodata.import and the programme's geometry policy"
            geodata -> geoDb "Writes the entity in draft, provenance, audit"
            administrator -> adminWeb "Corrects a coordinate"
            adminWeb -> gateway "PATCH …/entities/{id} with the revision"
            gateway -> geodata "A stale revision is refused"
            geodata -> geoDb "revision + 1, entity_review, audit row"
            administrator -> adminWeb "Publishes it"
            adminWeb -> gateway "POST …/entities/{id}/publish"
            gateway -> geodata "Checks geodata.review and re-checks the geometry policy"
            geodata -> geoDb "Sets published_at and enqueues entity.published.v1"
            activity -> core "Pulls entity.published.v1; the place is activatable"
            autolayout lr
        }

        // Registration and activation, end to end.
        dynamic myota "RegistrationFlow" "A participant registers and activates their account." {
            participant -> participantWeb "Submits the registration form"
            participantWeb -> gateway "POST /v1/auth/register"
            gateway -> core "Creates a pending account and a verification token"
            core -> coreDb "Commits account, token and notification in one transaction"
            core -> smtp "Sends account-verify.v1 with a single-use link"
            participant -> participantWeb "Clicks the link in the mail"
            participantWeb -> gateway "POST /v1/auth/verify-email"
            gateway -> core "Redeems the token: purpose and address checked, marked used"
            core -> coreDb "account.status becomes active, session issued"
            core -> smtp "Sends account-welcome.v1"
            autolayout lr
        }

        // A callsign claim is reviewed. The decision is attributed, and the reason is what
        // the participant is told.
        dynamic myota "CallsignReview" "Support reviews a callsign claim." {
            administrator -> adminWeb "Opens the Participants section"
            adminWeb -> gateway "GET …/identity/participants/{id}"
            gateway -> core "Reads the account, its callsigns and their evidence"
            core -> coreDb "Reads account, callsign, callsign_evidence"
            administrator -> adminWeb "Records a decision, with a reason"
            adminWeb -> gateway "POST …/callsigns/{cid}/verify or /reject"
            gateway -> core "Checks the scope; updates the callsign"
            core -> coreDb "Writes lifecycle_status, decided_by, decided_at, decision_note"
            autolayout lr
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
            adminWeb -> gateway "PATCH …/policy-drafts/{draftId}"
            gateway -> core "Checks programmes.manage and freshness"
            core -> coreDb "Rewrites a draft; a submitted one refuses"
            administrator -> adminWeb "Publishes the programme"
            adminWeb -> gateway "POST …/programmes/{id}/publish"
            gateway -> core "Checks programmes.manage and freshness"
            core -> coreDb "status=active and the outbox event"
            geodata -> core "Pulls core.programme.published.v1 on its next cycle"
            activity -> core "Pulls core.programme.published.v1 on its next cycle"
            administrator -> adminWeb "Publishes a new policy version"
            adminWeb -> gateway "POST …/policy-drafts/{draftId}/publish"
            gateway -> core "Checks programmes.manage and freshness"
            core -> coreDb "Writes the immutable version and the event"
            geodata -> core "Pulls programme.updated.v1; re-caches categories"
            activity -> core "Pulls core.programme.updated.v1 and replaces the rules it cached"
            adminWeb -> gateway "GET …/programmes/{id}/policy-versions"
            gateway -> core "Serves the immutable history, newest first"
            autolayout lr
        }

        // An administrator signs in. The password buys a challenge; only a second
        // factor buys a session, and the gateway refuses the session's audience on any
        // route that did not issue it.
        dynamic myota "AdminSignIn" "An administrator signs in with a password and a TOTP code." {
            administrator -> adminWeb "Enters address and password"
            adminWeb -> gateway "POST /v1/admin/auth/login"
            gateway -> core "Checks the password; issues a challenge"
            core -> coreDb "Writes mfa_challenge, the failed-attempt count, the audit row"
            administrator -> adminWeb "Enters the six-digit code"
            adminWeb -> gateway "POST /v1/admin/auth/mfa/challenge"
            gateway -> core "Consumes the challenge and creates the session"
            core -> coreDb "Commits auth_session with audience=admin and the access token id"
            adminWeb -> gateway "Stores no token; the cookie is the credential"
            administrator -> adminWeb "Lands on the console with an administrator session"
            autolayout lr
        }

        // One service asking whether an account may do something.
        dynamic myota "AuthorizeDecision" "geodata asks core whether an account may review an entity." {
            geodata -> core "POST /internal/token with its own credential"
            core -> coreDb "Compares the credential; the token is stateless"
            geodata -> core "POST /internal/authorize with the account, scope and programme"
            core -> coreDb "Re-reads the open grants and the session"
            core -> geodata "200 allowed/effectiveScopes, or allowed=false"
            autolayout lr
        }

        // The messaging path, to make the absence of a broker explicit.
        dynamic myota "EventDelivery" "How a fact reaches another service without a broker." {
            core -> coreDb "Writes the fact to ops.outbox_event in the domain transaction"
            activity -> core "Pulls GET /internal/events?after=<seq>"
            activity -> activityDb "Inserts an idempotent ops.job and advances the cursor"
            autolayout lr
        }

        // A participant proposes a place, and an administrator's decision is what creates it.
        dynamic myota "Proposal" "A participant proposes a place; a reviewer decides it." {
            participant -> participantWeb "Finds a summit the catalogue does not have"
            participantWeb -> gateway "POST /v1/proposals"
            gateway -> geodata "Validates the geometry against the programme's accepted types"
            geodata -> core "Checks the scope and reads the programme"
            geodata -> geoDb "Writes the proposal in open; nothing in entity changes"
            administrator -> adminWeb "Opens the review queue"
            adminWeb -> gateway "GET /v1/admin/proposals"
            gateway -> geodata "Serves the queue, oldest first"
            administrator -> adminWeb "Approves it"
            adminWeb -> gateway "POST …/proposals/{id}/approve"
            gateway -> geodata "Checks geodata.review for that programme"
            geodata -> geoDb "One transaction: entity, provenance, decision"
            autolayout lr
        }

        // A wrong contact after the activation closed: a request, a decision, and an evaluation.
        dynamic myota "QsoCorrection" "A participant requests a correction to a closed contact; a reviewer decides it." {
            participant -> participantWeb "Notices the logged band is wrong"
            participantWeb -> gateway "POST …/qsos/{id}/corrections"
            gateway -> activity "Refuses it while the activation is open, naming the direct edit"
            activity -> activityDb "Writes qso_correction in requested"
            administrator -> adminWeb "Opens the correction queue"
            adminWeb -> gateway "GET /v1/admin/qso-corrections"
            gateway -> activity "Checks activity.review; serves the queue oldest first"
            administrator -> adminWeb "Approves it, with a note"
            adminWeb -> gateway "POST …/qso-corrections/{id}/approve"
            gateway -> activity "Checks activity.review"
            activity -> activityDb "One transaction: contact, decision, job"
            activity -> activityDb "The worker evaluates and sets award_progress.satisfied"
            autolayout lr
        }

        // A role change and what it invalidates.
        dynamic myota "RoleChange" "An administrator grants a role, and the consumer learns." {
            administrator -> adminWeb "Grants a role from the Admins section"
            adminWeb -> gateway "POST /v1/admin/auth/reauth (both factors)"
            gateway -> core "Records fresh_until on the session"
            adminWeb -> gateway "POST …/admins/{id}/roles"
            gateway -> core "Forwards with the administrator session"
            core -> coreDb "Checks the scopes and writes the grant"
            geodata -> core "Pulls the role-changed event on its next cycle"
            geodata -> core "Asks again; the cached decision is no longer used"
            autolayout lr
        }

        // Two views, not one. `include *` over twelve instances derives an edge for every pair
        // of instances whose containers relate — a single service relationship becomes a dozen
        // lines, and the picture is unreadable however it is laid out.
        deployment myota "Local K3s" "Deployment" "The request path: ingress, services, databases." {
            include "element.tag==Ingress"
            include "element.tag==Pooler"
            include gatewayIn
            include adminWebIn
            include participantWebIn
            include coreIn
            include geodataIn
            include activityIn
            include coreDbIn
            include geoDbIn
            include activityDbIn
            autolayout lr
        }

        // No separate view of the background workloads. Every instance pair inherits an edge
        // from its containers' relationships, so eight background instances of three services
        // produce an unreadable web however it is laid out — measured, not assumed. The twelve
        // workloads, their modes and their replica counts are in `scaling.md`, and the
        // Deployment view above is the request path.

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
