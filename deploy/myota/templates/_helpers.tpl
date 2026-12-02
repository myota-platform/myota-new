{{/*
Naming helpers.

Every object is named `<release>-<database>-<role>`, so a release called `myota` in
namespace `myota-test` produces `myota-geo-postgres` — the name the issue's Verify
command uses. Keeping the release name fixed across environments is what makes the two
namespaces differ only by their contents rather than by their naming scheme.
*/}}

{{- define "myota.postgresName" -}}
{{- printf "%s-%s-postgres" .root.Release.Name .name -}}
{{- end -}}

{{- define "myota.pgbouncerName" -}}
{{- printf "%s-%s-pgbouncer" .root.Release.Name .name -}}
{{- end -}}

{{- define "myota.dbCredentialsSecret" -}}
{{- printf "%s-%s-db-credentials" .root.Release.Name .name -}}
{{- end -}}

{{/*
The only host a service should ever use. Nothing in this chart puts a `-postgres` host
into a ConfigMap a workload reads; the pooler is the sole application path, and
`tools/check_deploy.py` fails if that changes.
*/}}
{{- define "myota.serviceDatabaseURL" -}}
{{- printf "postgresql://%s@%s:6432/%s" .root.Values.postgres.appUser (include "myota.pgbouncerName" .) .database -}}
{{- end -}}

{{- define "myota.labels" -}}
app.kubernetes.io/part-of: myota
app.kubernetes.io/managed-by: {{ .Release.Service }}
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end -}}

{{- define "myota.geodata.env" -}}
{{- $geo := .geo }}
{{- $storage := $geo.storage | default dict }}
- name: GEODATA_LISTEN_ADDR
  value: "0.0.0.0:{{ $geo.port }}"
- name: GEODATA_CORE_URL
  value: {{ $geo.coreUrl | quote }}
- name: GEODATA_SERVICE_NAME
  value: "geodata"
- name: GEODATA_TOKEN_ISSUER
  value: "myota-core"
# Discrete variables rather than a DSN, so the password is a Secret reference and
# everything else is readable configuration.
- name: GEODATA_DB_HOST
  value: {{ $geo.database.host | quote }}
- name: GEODATA_DB_PORT
  value: {{ $geo.database.port | quote }}
- name: GEODATA_DB_NAME
  value: {{ $geo.database.name | quote }}
- name: GEODATA_DB_USER
  value: {{ $geo.database.user | quote }}
- name: GEODATA_DB_PASSWORD
  valueFrom:
    secretKeyRef:
      name: {{ $geo.database.secretName }}
      key: {{ $geo.database.secretKey }}
# The same `clients.json` core reads. This service picks its own entry out of it, so one
# Secret describes both sides of the client-credentials exchange. Optional: without it,
# internal calls are refused rather than trusted.
- name: GEODATA_SERVICE_CLIENTS
  valueFrom:
    secretKeyRef:
      name: {{ $geo.serviceClientsSecretName }}
      key: clients.json
      optional: true
{{- if $storage.endpoint }}
- name: GEODATA_S3_ENDPOINT
  value: {{ $storage.endpoint | quote }}
- name: GEODATA_S3_SIGNING_ENDPOINT
  value: {{ $storage.signingEndpoint | quote }}
- name: GEODATA_S3_REGION
  value: {{ $storage.region | default "us-east-1" | quote }}
- name: GEODATA_S3_BUCKET_IMPORTS
  value: {{ $storage.bucketImports | quote }}
{{- /* Attachments (A18) live in the `content` bucket: they outlive the thirty-day imports. */}}
{{- if $storage.bucketContent }}
- name: GEODATA_S3_BUCKET_CONTENT
  value: {{ $storage.bucketContent | quote }}
{{- end }}
# A credential, so from the Secret — and optional, so an environment that has not
# provisioned Silo yet still starts and says what is missing.
- name: GEODATA_S3_ACCESS_KEY
  valueFrom:
    secretKeyRef:
      name: {{ $storage.secretName | default "s3-credentials" }}
      key: access-key
      optional: true
- name: GEODATA_S3_SECRET_KEY
  valueFrom:
    secretKeyRef:
      name: {{ $storage.secretName | default "s3-credentials" }}
      key: secret-key
      optional: true
{{- end }}
{{- if ($geo.fetch).enabled }}
# The hosts a remote source may be fetched from. The allowlist is the control; this is how it
# reaches the process.
- name: GEODATA_FETCH_ALLOWED_HOSTS
  value: {{ join "," ($geo.fetch).allowedHosts | quote }}
{{- end }}
- name: RUST_LOG
  value: {{ $geo.logLevel | default "info" | quote }}
- name: GEODATA_LOG_LEVEL
  value: {{ $geo.logLevel | default "info" | quote }}
{{- end }}

{{- /* A digest of every migration file, so a changed DDL produces a new Job name. */ -}}
{{- define "myota.migrationsChecksum" -}}
{{- $sum := "" -}}
{{- range $path, $_ := .Files.Glob "db/**/*.sql" -}}
{{- $sum = printf "%s%s" $sum ($.Files.Get $path) -}}
{{- end -}}
{{- $sum | sha256sum | trunc 12 -}}
{{- end }}

{{- /*
The `core` container environment, shared by the API and the worker.

One helper rather than two copies: the mail settings are the whole reason the worker
exists, and a worker whose `CORE_MAIL_TRANSPORT` had drifted from the API's would
queue messages the other side could not deliver. The API carries the same block even
though it never sends — a misconfigured transport should fail both pods at startup,
not half the platform hours later.

`CORE_PUBLIC_BASE_URL` is where the participant application is served. Links in email
are built from it rather than from the request, so a message queued by a job carries
the same link a handler would have written.
*/ -}}
{{- define "myota.core.env" -}}
{{- $core := .core }}
{{- $mail := $core.mail | default dict }}
- name: CORE_LISTEN_ADDR
  value: "0.0.0.0:{{ $core.port }}"
- name: CORE_OTP_ISSUER
  value: {{ $core.otpIssuer | quote }}
- name: CORE_ENVIRONMENT
  value: {{ $core.environment | default "production" | quote }}
{{- $sessions := $core.sessions | default dict }}
{{- $admin := $sessions.admin | default dict }}
{{- $participant := $sessions.participant | default dict }}
# Lifetime defaults live in the binary (ADR-0022); these are emitted only when the
# environment configures them, so a values file that says nothing inherits the documented
# behaviour rather than a chart-invented number.
{{- if $admin.idleSeconds }}
- name: CORE_ADMIN_REFRESH_IDLE_SECONDS
  value: {{ $admin.idleSeconds | quote }}
{{- end }}
{{- if $admin.absoluteSeconds }}
- name: CORE_ADMIN_REFRESH_ABSOLUTE_SECONDS
  value: {{ $admin.absoluteSeconds | quote }}
{{- end }}
{{- if $participant.idleSeconds }}
- name: CORE_REFRESH_IDLE_SECONDS
  value: {{ $participant.idleSeconds | quote }}
{{- end }}
{{- if $participant.absoluteSeconds }}
- name: CORE_REFRESH_ABSOLUTE_SECONDS
  value: {{ $participant.absoluteSeconds | quote }}
{{- end }}
{{- if $sessions.reuseGraceSeconds }}
- name: CORE_REFRESH_REUSE_GRACE_SECONDS
  value: {{ $sessions.reuseGraceSeconds | quote }}
{{- end }}
- name: CORE_PUBLIC_BASE_URL
  value: {{ required "services.core.publicBaseUrl is required: every email link is built from it" $core.publicBaseUrl | quote }}
# Discrete variables rather than a DSN, so the password is a Secret reference and
# everything else is readable configuration.
- name: CORE_DB_HOST
  value: {{ $core.database.host | quote }}
- name: CORE_DB_PORT
  value: {{ $core.database.port | quote }}
- name: CORE_DB_NAME
  value: {{ $core.database.name | quote }}
- name: CORE_DB_USER
  value: {{ $core.database.user | quote }}
- name: CORE_DB_PASSWORD
  valueFrom:
    secretKeyRef:
      name: {{ $core.database.secretName }}
      key: {{ $core.database.secretKey }}
- name: CORE_JWT_SEED_BASE64
  valueFrom:
    secretKeyRef:
      name: {{ $core.signingSecretName }}
      key: jwt-seed-base64
- name: CORE_JWT_KEY_ID
  value: {{ $core.signingKeyID | quote }}
- name: CORE_MFA_KEY_BASE64
  valueFrom:
    secretKeyRef:
      name: {{ $core.signingSecretName }}
      key: mfa-key-base64
# The service credentials, as one JSON object. `optional: true` because an environment
# where nothing calls an internal endpoint is a valid state — and the service then
# answers 401 to every service token, which is the correct fail-closed behaviour rather
# than a crash.
- name: CORE_SERVICE_CLIENTS
  valueFrom:
    secretKeyRef:
      name: {{ $core.serviceClientsSecretName }}
      key: clients.json
      optional: true
{{- $storage := $core.storage | default dict }}
{{- if $storage.endpoint }}
# Object storage for callsign evidence. The `records` bucket, and the same credential
# Secret `geodata` mounts: one user per environment (ADR-0009), separate buckets so a
# mistake in one service cannot reach the other's files.
- name: CORE_S3_ENDPOINT
  value: {{ $storage.endpoint | quote }}
- name: CORE_S3_SIGNING_ENDPOINT
  value: {{ $storage.signingEndpoint | quote }}
- name: CORE_S3_REGION
  value: {{ $storage.region | default "us-east-1" | quote }}
- name: CORE_S3_BUCKET_RECORDS
  value: {{ $storage.bucketRecords | quote }}
- name: CORE_S3_ACCESS_KEY
  valueFrom:
    secretKeyRef:
      name: {{ $storage.secretName | default "s3-credentials" }}
      key: access-key
      optional: true
- name: CORE_S3_SECRET_KEY
  valueFrom:
    secretKeyRef:
      name: {{ $storage.secretName | default "s3-credentials" }}
      key: secret-key
      optional: true
{{- end }}
# The gateway forwards X-Forwarded-For; believing it is correct only because nothing
# else can reach this Service directly.
- name: CORE_TRUST_FORWARDED_FOR
  value: "true"
{{- /*
Mail: the transport, the sender, and — for a relay that authenticates — the password.

Everything that is not a credential comes from the `myota-core-smtp` ConfigMap, included as
`envFrom` beside this block (`myota.core.envFrom`). The username is in that ConfigMap, not here:
it is a mailbox, not a secret, and splitting one setting across a Secret and a Deployment is how
a person changing the relay edits the wrong object.

Only the password is a `secretKeyRef`, and it is referenced only when a username is configured.
An empty username means "this relay does not authenticate", which is a normal shape for a relay
on a private network; rendering a password ref anyway would leave the binary with the one
combination it refuses — a username without a password — if the Secret were absent.

The maildrop transport keeps one inline value, its directory, because it is a path inside this
container rather than a property of an external service.
*/ -}}
{{- if eq $mail.transport "maildrop" }}
- name: CORE_MAIL_TRANSPORT
  value: {{ $mail.transport | quote }}
- name: CORE_MAIL_FROM
  value: {{ $mail.from | quote }}
- name: CORE_MAIL_FROM_NAME
  value: {{ $mail.fromName | quote }}
- name: CORE_MAIL_DIR
  value: {{ $mail.maildrop.directory | default "/var/lib/myota/maildrop" | quote }}
{{- end }}
{{- if eq $mail.transport "smtp" }}
{{- $smtp := $mail.smtp }}
{{- if $smtp.username }}
- name: CORE_SMTP_PASSWORD
  valueFrom:
    secretKeyRef:
      name: {{ $smtp.secretName | default "myota-core-smtp" }}
      key: password
{{- end }}
{{- end }}
- name: RUST_LOG
  value: {{ $core.logLevel | quote }}
{{- end }}

{{- /*
The environment `activity` needs: database, `core`, Silo, the JWKS and the log level.

One definition for the API, the worker and the relay. The worker's copy was inline and the relay
would have been a third; three copies of a required environment is three chances to forget a
variable the process refuses to start without.
*/ -}}
{{- /*
The `envFrom` half of the core environment: the SMTP settings ConfigMap, when there is a relay.

Separate from `myota.core.env` because `envFrom` and `env` are different fields, and a template
that emitted both would be copied into each Deployment's `env:` list and fail to parse. Included
beside the `env:` block by the three core workloads that can send mail — the API (a registration
queues, it does not send), the worker (which sends), the relay and the prune CronJob (which need
the same configuration to start).

Renders nothing when the transport is not `smtp`, so an environment with a maildrop or no mail at
all is exactly as it was.
*/ -}}
{{- define "myota.core.envFrom" -}}
{{- $mail := .core.mail }}
{{- if eq $mail.transport "smtp" }}
envFrom:
  - configMapRef:
      name: myota-core-smtp
{{- end }}
{{- end }}

{{- define "myota.activity.env" -}}
{{- $activity := .activity }}
- name: ACTIVITY_LISTEN_ADDR
  value: "0.0.0.0:{{ $activity.port }}"
- name: ACTIVITY_DB_HOST
  value: {{ $activity.database.host | quote }}
- name: ACTIVITY_DB_PORT
  value: {{ $activity.database.port | quote }}
- name: ACTIVITY_DB_NAME
  value: {{ $activity.database.name | quote }}
- name: ACTIVITY_DB_USER
  value: {{ $activity.database.user | quote }}
- name: ACTIVITY_DB_PASSWORD
  valueFrom:
    secretKeyRef:
      name: {{ $activity.database.secretName }}
      key: {{ $activity.database.secretKey }}
- name: ACTIVITY_CORE_URL
  value: {{ $activity.coreUrl | quote }}
- name: ACTIVITY_GEODATA_URL
  value: {{ $activity.geodataUrl | quote }}
- name: ACTIVITY_TOKEN_ISSUER
  value: "myota-core"
- name: ACTIVITY_JWKS_TTL_SECONDS
  value: {{ $activity.jwksTTLSeconds | default 60 | quote }}
{{- with $activity.storage }}
{{- if .endpoint }}
- name: ACTIVITY_S3_ENDPOINT
  value: {{ .endpoint | quote }}
- name: ACTIVITY_S3_SIGNING_ENDPOINT
  value: {{ .signingEndpoint | quote }}
- name: ACTIVITY_S3_REGION
  value: {{ .region | quote }}
- name: ACTIVITY_S3_BUCKET_RECORDS
  value: {{ .bucketRecords | quote }}
- name: ACTIVITY_S3_ACCESS_KEY
  valueFrom:
    secretKeyRef:
      name: {{ .secretName }}
      key: access-key
- name: ACTIVITY_S3_SECRET_KEY
  valueFrom:
    secretKeyRef:
      name: {{ .secretName }}
      key: secret-key
{{- end }}
{{- end }}
- name: ACTIVITY_SERVICE_CLIENTS
  valueFrom:
    secretKeyRef:
      name: {{ $activity.serviceClientsSecretName }}
      key: clients.json
      optional: true
- name: ACTIVITY_LOG_LEVEL
  value: {{ $activity.logLevel | quote }}
{{- end }}
