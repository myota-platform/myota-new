<script setup>
// Operations: the platform's own state, in one screen.
//
// Two calls, one per service, because no service reads another's database (ADR-0001) —
// `core` answers for accounts, callsigns and notifications, `geodata` for imports, review
// queues and the catalogue. Each half renders on its own, so a service that is down shows
// as a failed panel rather than a blank page.
//
// Everything here is a figure from one of those two responses. A notice is derived from a
// row — a dead job, a failed run, an unresolved match, an age that has grown — and every
// notice names the record it came from so it can be acted on. Nothing on this screen is
// invented or hard-coded; that is the difference between an operations screen and a
// decorative one.
//
// The one figure the console alone can know is latency: it measures each call itself.
import { computed, onMounted, reactive } from 'vue'
import { ApiError, api } from '../api.js'

/** An outbox older than this is a relay that has stopped. Five minutes is well past a cycle. */
const STALE_OUTBOX_SECONDS = 300
/** A review queue older than a week is a queue nobody is working. */
const STALE_QUEUE_SECONDS = 7 * 24 * 3600

const panels = reactive({
  core: { data: null, error: null, ms: null, loading: true },
  catalogue: { data: null, error: null, ms: null, loading: true },
})

onMounted(() => {
  load()
})

async function load() {
  await Promise.all([
    call('core', '/v1/admin/operations'),
    call('catalogue', '/v1/admin/catalogue/operations'),
  ])
}

/** One service's snapshot, with the time it took — the figure only the console can know. */
async function call(key, path) {
  panels[key].loading = true
  panels[key].error = null
  const started = performance.now()
  try {
    panels[key].data = await api(path)
  } catch (cause) {
    panels[key].data = null
    panels[key].error =
      cause instanceof ApiError && cause.status === 403
        ? 'This account cannot see the platform state: it does not hold audit.read.'
        : (cause.message ?? 'The service did not answer.')
  } finally {
    panels[key].ms = Math.round(performance.now() - started)
    panels[key].loading = false
  }
}

const core = computed(() => panels.core.data?.domain ?? null)
const geo = computed(() => panels.catalogue.data?.domain ?? null)

/** Jobs from both services, merged, so "is anything stuck" is one list. */
const jobs = computed(() => [
  ...(panels.core.data?.jobs ?? []).map((row) => ({ ...row, service: 'core' })),
  ...(panels.catalogue.data?.jobs ?? []).map((row) => ({ ...row, service: 'geodata' })),
])

const kpis = computed(() => {
  const activeImports = geo.value?.runs?.active ?? 0
  const awaitingReview = geo.value?.candidates?.awaitingReview ?? 0
  const deadJobs = jobs.value.reduce((sum, row) => sum + (row.dead ?? 0), 0)
  const failedRuns = geo.value?.runs?.byStatus?.failed ?? 0
  const participants = core.value?.accounts?.active ?? 0
  return [
    { key: 'imports', label: 'Imports in flight', value: activeImports, tint: activeImports ? 'tint-good' : '' },
    { key: 'review', label: 'Candidates awaiting review', value: awaitingReview, tint: awaitingReview ? 'tint-accent' : '' },
    {
      key: 'failed',
      label: 'Failed',
      value: deadJobs + failedRuns,
      tint: deadJobs + failedRuns ? 'tint-warn' : '',
      detail: `${deadJobs} dead job${deadJobs === 1 ? '' : 's'} · ${failedRuns} failed run${failedRuns === 1 ? '' : 's'}`,
    },
    { key: 'participants', label: 'Active participants', value: participants, tint: '' },
  ]
})

/**
 * Notices, derived from rows.
 *
 * Severity is the decision this screen makes: `error` is something a person must act on
 * now, `warn` is something heading that way.
 */
const notices = computed(() => {
  const out = []

  for (const [service, panel] of [
    ['core', panels.core],
    ['geodata', panels.catalogue],
  ]) {
    for (const letter of panel.data?.deadLetters?.recent ?? []) {
      out.push({
        severity: 'error',
        when: letter.createdAt,
        text: `${service}: a dead letter in ${letter.sourceTable} — ${letter.reason}`,
      })
    }
    const age = panel.data?.outbox?.oldestAgeSeconds
    if (age !== null && age !== undefined && age > STALE_OUTBOX_SECONDS) {
      out.push({
        severity: 'warn',
        when: null,
        text: `${service}: the oldest unpublished event is ${duration(age)} old. The relay is behind or stopped; consumers have not seen it.`,
      })
    }
  }

  for (const run of geo.value?.recentRuns ?? []) {
    if (run.status === 'failed') {
      out.push({
        severity: 'error',
        when: run.createdAt,
        text: `Import ${short(run.id)} failed at stage ${run.stage}. Its errors are on the Geodata screen.`,
      })
    }
  }

  const unresolved = geo.value?.conflations?.unresolved ?? 0
  if (unresolved > 0) {
    out.push({
      severity: 'warn',
      when: null,
      text: `${unresolved} proposed match${unresolved === 1 ? '' : 'es'} undecided. A run with one cannot publish.`,
    })
  }

  const queueAge = geo.value?.candidates?.oldestAgeSeconds
  if (queueAge !== null && queueAge !== undefined && queueAge > STALE_QUEUE_SECONDS) {
    out.push({
      severity: 'warn',
      when: null,
      text: `The oldest candidate has waited ${duration(queueAge)}. Imported places are not reaching the catalogue.`,
    })
  }

  const callsignAge = core.value?.callsigns?.oldestAgeSeconds
  if (callsignAge !== null && callsignAge !== undefined && callsignAge > STALE_QUEUE_SECONDS) {
    out.push({
      severity: 'warn',
      when: null,
      text: `The oldest callsign claim has waited ${duration(callsignAge)}. That participant cannot activate anything.`,
    })
  }

  const deadNotifications = core.value?.notifications?.dead ?? 0
  if (deadNotifications > 0) {
    out.push({
      severity: 'error',
      when: null,
      text: `${deadNotifications} notification${deadNotifications === 1 ? '' : 's'} could not be delivered. Check the email suppressions and the SMTP settings.`,
    })
  }

  return out
})

const unhealthy = computed(() => notices.value.filter((notice) => notice.severity === 'error').length)

/** The hero's sentence: what a person needs to know before scrolling. */
const summary = computed(() => {
  if (panels.core.error && panels.catalogue.error) {
    return 'Neither service answered, so nothing here is current.'
  }
  const parts = []
  const inFlight = geo.value?.runs?.active ?? 0
  const waiting = geo.value?.candidates?.awaitingReview ?? 0
  if (inFlight) parts.push(`${inFlight} import${inFlight === 1 ? '' : 's'} in flight`)
  if (waiting) parts.push(`${waiting} place${waiting === 1 ? '' : 's'} waiting for review`)
  if (unhealthy.value) parts.push(`${unhealthy.value} thing${unhealthy.value === 1 ? '' : 's'} needing attention`)
  if (!parts.length) return 'Nothing in flight, nothing waiting, nothing broken.'
  const sentence = parts.join(', ')
  return sentence.charAt(0).toUpperCase() + sentence.slice(1) + '.'
})

function short(id) {
  return String(id ?? '').slice(0, 8)
}

function duration(seconds) {
  if (seconds === null || seconds === undefined) return '—'
  if (seconds < 90) return `${Math.round(seconds)} s`
  if (seconds < 5400) return `${Math.round(seconds / 60)} min`
  if (seconds < 172800) return `${Math.round(seconds / 3600)} h`
  return `${Math.round(seconds / 86400)} d`
}

function when(value) {
  if (!value) return ''
  return new Date(value).toLocaleString(undefined, {
    month: 'short',
    day: 'numeric',
    hour: '2-digit',
    minute: '2-digit',
  })
}

const statusClass = (status) =>
  ({ published: 'badge-active', review: 'badge-idle', failed: 'badge-blocked', cancelled: 'badge-suspended' })[status] ??
  'badge-idle'
</script>

<template>
  <div>
    <section class="hero" style="padding: 30px 36px">
      <span class="tagline">Operations · audit.read</span>
      <h1 style="font-size: 30px; margin: 6px 0 10px">{{ summary }}</h1>
      <p class="lede" style="margin: 0">
        What is running, what is stuck and what needs a person — read from
        <code>core</code> and <code>geodata</code> separately, because neither can answer
        for the other's database.
      </p>
    </section>

    <p v-if="panels.core.error || panels.catalogue.error" class="alert" role="alert" style="margin-bottom: 18px">
      <template v-if="panels.core.error">core: {{ panels.core.error }}</template>
      <template v-if="panels.core.error && panels.catalogue.error"> · </template>
      <template v-if="panels.catalogue.error">geodata: {{ panels.catalogue.error }}</template>
    </p>

    <section class="kpis">
      <div v-for="kpi in kpis" :key="kpi.key" :class="['kpi', kpi.tint]">
        <div class="k">{{ kpi.label }}</div>
        <div class="v">{{ kpi.value }}</div>
        <div v-if="kpi.detail" class="d" :class="kpi.value ? 'down' : ''">{{ kpi.detail }}</div>
      </div>
    </section>

    <div class="split">
      <div class="stack">
        <section class="card">
          <div class="card-head">
            <h2>Recent import runs</h2>
            <span style="flex: 1"></span>
            <RouterLink to="/geodata" class="tiny">Open Geodata</RouterLink>
          </div>
          <div class="card-body">
            <p v-if="panels.catalogue.loading" class="skeleton" aria-live="polite">Loading…</p>
            <p v-else-if="!geo?.recentRuns?.length" class="tiny" style="margin: 0">
              No runs yet. A source file imported on the Geodata screen appears here.
            </p>
            <table v-else style="width: 100%; border-collapse: collapse; font-size: 14px">
              <caption class="sr-only">The five most recent import runs</caption>
              <thead>
                <tr style="text-align: left; color: var(--ink-2); font-size: 12.5px">
                  <th scope="col" style="padding: 8px 6px">Run</th>
                  <th scope="col" style="padding: 8px 6px">Status</th>
                  <th scope="col" style="padding: 8px 6px">Features</th>
                  <th scope="col" style="padding: 8px 6px">Started</th>
                </tr>
              </thead>
              <tbody>
                <tr v-for="run in geo.recentRuns" :key="run.id" style="border-top: 1px solid var(--line)">
                  <td style="padding: 10px 6px"><code>{{ short(run.id) }}</code></td>
                  <td style="padding: 10px 6px">
                    <span :class="['badge', statusClass(run.status)]">{{ run.status }}</span>
                    <span class="tiny"> · {{ run.stage }}</span>
                  </td>
                  <td style="padding: 10px 6px" class="tiny">
                    {{ run.counts?.total ?? 0 }} total · {{ run.counts?.valid ?? 0 }} valid ·
                    {{ run.counts?.invalid ?? 0 }} invalid
                  </td>
                  <td style="padding: 10px 6px" class="tiny">{{ when(run.createdAt) }}</td>
                </tr>
              </tbody>
            </table>
          </div>
        </section>

        <section class="card">
          <div class="card-head">
            <h2>Needs attention</h2>
            <span style="flex: 1"></span>
            <span class="pill-count">{{ notices.length }}</span>
          </div>
          <div class="card-body">
            <p v-if="!notices.length" class="tiny" style="margin: 0">
              Nothing to report: no dead letters, no failed runs, and no queue or outbox older
              than the thresholds.
            </p>
            <ul v-else style="margin: 0; padding-left: 0; list-style: none; display: grid; gap: 10px">
              <li v-for="(notice, index) in notices" :key="index" style="display: flex; gap: 10px">
                <span :class="['badge', notice.severity === 'error' ? 'badge-blocked' : 'badge-suspended']">
                  {{ notice.severity }}
                </span>
                <span style="font-size: 13.5px">
                  <span v-if="notice.when" class="tiny">{{ when(notice.when) }} · </span>{{ notice.text }}
                </span>
              </li>
            </ul>
          </div>
        </section>
      </div>

      <div class="stack">
        <section class="card">
          <div class="card-head"><h2>Job queue</h2><span style="flex: 1"></span><span class="pill-count">ops.job</span></div>
          <div class="card-body">
            <table v-if="jobs.length" style="width: 100%; border-collapse: collapse; font-size: 13.5px">
              <caption class="sr-only">The job table of each service, by kind and state</caption>
              <thead>
                <tr style="text-align: left; color: var(--ink-2); font-size: 12px">
                  <th scope="col" style="padding: 6px 4px">Kind</th>
                  <th scope="col" style="padding: 6px 4px">Service</th>
                  <th scope="col" style="padding: 6px 4px">Queued</th>
                  <th scope="col" style="padding: 6px 4px">Running</th>
                  <th scope="col" style="padding: 6px 4px">Dead</th>
                </tr>
              </thead>
              <tbody>
                <tr v-for="row in jobs" :key="`${row.service}-${row.kind}`" style="border-top: 1px solid var(--line)">
                  <td style="padding: 8px 4px"><code>{{ row.kind }}</code></td>
                  <td style="padding: 8px 4px" class="tiny">{{ row.service }}</td>
                  <td style="padding: 8px 4px">{{ row.queued }}</td>
                  <td style="padding: 8px 4px">{{ row.leased }}</td>
                  <td style="padding: 8px 4px">
                    <span :class="row.dead ? 'badge badge-blocked' : 'tiny'">{{ row.dead }}</span>
                  </td>
                </tr>
              </tbody>
            </table>
            <p v-else class="tiny" style="margin: 0">No jobs have run yet.</p>
          </div>
        </section>

        <section class="card">
          <div class="card-head">
            <h2>Services</h2>
            <span style="flex: 1"></span>
            <button class="go go-quiet" type="button" @click="load">Refresh</button>
          </div>
          <div class="card-body" style="display: grid; gap: 10px">
            <div v-for="(panel, key) in panels" :key="key" style="display: flex; gap: 10px; align-items: baseline">
              <strong style="min-width: 96px">{{ key === 'core' ? 'core' : 'geodata' }}</strong>
              <span v-if="panel.loading" class="tiny">…</span>
              <span v-else-if="panel.error" class="badge badge-blocked">unreachable</span>
              <template v-else>
                <span class="badge badge-active">answered</span>
                <span class="tiny">
                  {{ panel.ms }} ms · outbox {{ panel.data.outbox.unpublished }} unpublished<template
                    v-if="panel.data.outbox.oldestAgeSeconds !== null"
                  >, oldest {{ duration(panel.data.outbox.oldestAgeSeconds) }}</template>
                </span>
              </template>
            </div>
            <p class="tiny" style="margin: 6px 0 0">
              Latency is measured here, in the browser, on this request. It is the only figure
              on this screen the services do not produce.
            </p>
          </div>
        </section>

        <section v-if="core" class="card">
          <div class="card-head"><h2>People</h2></div>
          <div class="card-body tiny" style="display: grid; gap: 6px">
            <div>
              {{ core.accounts.active }} active · {{ core.accounts.pending }} pending ·
              {{ core.accounts.closed }} closed
            </div>
            <div>
              {{ core.callsigns.awaitingVerification }} callsign claim(s) awaiting a decision<template
                v-if="core.callsigns.oldestAgeSeconds !== null"
              >, oldest {{ duration(core.callsigns.oldestAgeSeconds) }}</template>
            </div>
            <div>
              {{ core.programmes.active }} active programme(s) · {{ core.programmes.draft }} draft ·
              {{ core.programmes.archived }} archived
            </div>
            <div v-if="core.suppressions">
              {{ core.suppressions }} address(es) suppressed after a bounce
            </div>
          </div>
        </section>

        <section v-if="core?.securityEvents?.length" class="card">
          <div class="card-head"><h2>Security, last day</h2></div>
          <div class="card-body">
            <ul style="margin: 0; padding-left: 0; list-style: none; display: grid; gap: 4px">
              <li v-for="event in core.securityEvents.slice(0, 6)" :key="event.type" class="tiny">
                <code>{{ event.type }}</code> — {{ event.count }}
              </li>
            </ul>
          </div>
        </section>
      </div>
    </div>
  </div>
</template>
