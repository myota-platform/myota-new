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
