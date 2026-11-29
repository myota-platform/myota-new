<script setup>
// The Participants section: support at volume.
//
// The screen is organised around the two questions support actually gets:
//
//   * **"I never got the email."** The panel at the top of the detail names the address's
//     state — unverified, or suppressed after a hard bounce — and the notification ledger
//     beneath it shows what was queued and what happened to it. Answering this from a mail
//     log is the thing this screen exists to replace.
//   * **"My callsign is not verified."** The callsign list shows each claim with its
//     evidence, and the decision form requires a reason. The reason is the record: it is
//     stored, attributed and shown back to the next reviewer.
//
// There is deliberately no way to grant authority here. The section says so on the page,
// because an operator who has to guess which screen holds a control will find the wrong
// one.
import { computed, onMounted, reactive, ref } from 'vue'
import { ApiError, api, session } from '../api.js'
import ReauthDialog from '../components/ReauthDialog.vue'
import { useReauth } from '../useReauth.js'

const loading = ref(true)
const error = ref(null)
const items = ref([])
const nextCursor = ref(null)

const filters = reactive({ q: '', status: '', emailState: '' })

const expanded = ref(null)
const detail = reactive({ account: null, loading: false, error: null })

/** The callsign whose decision form is open, and the form's own state. */
const deciding = reactive({
  callsignId: null,
  verb: null,
  reason: '',
  validTo: '',
  busy: false,
  error: null,
})

const reauth = useReauth()

/** The accounts on this page whose address cannot be reached. */
const unreachable = computed(() =>
  items.value.filter((account) => account.emailBounced || !account.emailVerified),
)

async function load(reset = true) {
  error.value = null
  if (reset) {
    loading.value = true
    nextCursor.value = null
  }
  const query = new URLSearchParams({ limit: '25' })
  if (filters.q.trim()) query.set('q', filters.q.trim())
  if (filters.status) query.set('status', filters.status)
  if (filters.emailState) query.set('emailState', filters.emailState)
  if (!reset && nextCursor.value) query.set('cursor', nextCursor.value)

  try {
    const page = await api(`/v1/admin/identity/participants?${query}`)
    items.value = reset ? page.items : [...items.value, ...page.items]
    nextCursor.value = page.nextCursor
  } catch (cause) {
    error.value =
      cause instanceof ApiError && cause.status === 403
        ? 'This account cannot manage participants: it does not hold identity.participants.manage.'
        : (cause.message ?? 'The list could not be loaded.')
  } finally {
    loading.value = false
  }
}

async function openDetail(account) {
  if (expanded.value === account.id) {
    expanded.value = null
    return
  }
  expanded.value = account.id
  detail.account = null
  detail.error = null
  detail.loading = true
  deciding.callsignId = null
  try {
    detail.account = await api(`/v1/admin/identity/participants/${account.id}`)
  } catch (cause) {
    detail.error = cause.message ?? 'The account could not be loaded.'
  } finally {
    detail.loading = false
  }
}

async function reloadDetail() {
  if (!expanded.value) return
  try {
    detail.account = await api(`/v1/admin/identity/participants/${expanded.value}`)
  } catch (cause) {
    detail.error = cause.message ?? 'The account could not be reloaded.'
  }
}

function startDecision(callsignId, verb) {
  deciding.callsignId = callsignId
  deciding.verb = verb
  deciding.reason = ''
  deciding.validTo = ''
  deciding.error = null
}

function cancelDecision() {
  deciding.callsignId = null
  deciding.verb = null
  deciding.error = null
}

async function submitDecision(account) {
  deciding.error = null
  // The client refuses an empty reason before the request: the server answers 400, and a
  // round trip to learn what the form already knows is a worse experience.
  if (deciding.reason.trim().length < 3) {
    deciding.error =
      'Give a reason of at least three characters. It is what the participant is told.'
    return
  }
  deciding.busy = true
  try {
    await api(
      `/v1/admin/identity/participants/${account.id}/callsigns/${deciding.callsignId}/${deciding.verb}`,
      {
        method: 'POST',
        body: {
          reason: deciding.reason.trim(),
          ...(deciding.validTo ? { validTo: deciding.validTo } : {}),
        },
      },
    )
    cancelDecision()
    await reloadDetail()
  } catch (cause) {
    deciding.error =
      cause instanceof ApiError && cause.status === 400
        ? cause.message
        : (cause.message ?? 'The decision was refused.')
  } finally {
    deciding.busy = false
  }
}

async function closeAccount(account) {
  if (!window.confirm(`Close ${account.email}? Its sessions are revoked; the history is kept.`)) {
    return
  }
  const done = await reauth.run(
    () =>
      api(`/v1/admin/identity/participants/${account.id}/deactivate`, {
        method: 'POST',
        body: { reason: 'Closed from the admin console.' },
      }),
    `Closing ${account.email}`,
  )
  if (done) {
    await load()
    await reloadDetail()
  }
}

async function reopenAccount(account) {
  const done = await reauth.run(
    () => api(`/v1/admin/identity/participants/${account.id}/reactivate`, { method: 'POST' }),
    `Reopening ${account.email}`,
  )
  if (done) {
    await load()
    await reloadDetail()
  }
}

async function resendVerification(account) {
  const done = await reauth.run(
    () =>
      api(`/v1/admin/identity/participants/${account.id}/resend-verification`, { method: 'POST' }),
    `Queueing a verification email for ${account.email}`,
  )
  if (done) {
    await reloadDetail()
  }
}

const stateLabel = (account) => {
  if (account.status === 'closed') return 'Closed'
  if (account.emailBounced) return 'Unreachable'
  if (!account.emailVerified) return 'Unverified'
  return 'Active'
}

const stateClass = (account) => {
  if (account.status === 'closed') return 'suspended'
  if (account.emailBounced) return 'suspended'
  if (!account.emailVerified) return 'blocked'
  return 'active'
}

function when(value) {
  if (!value) return '—'
  const date = new Date(value)
  const days = Math.floor((Date.now() - date.getTime()) / 86_400_000)
  if (days <= 0) return 'today'
  if (days === 1) return 'yesterday'
  if (days < 30) return `${days} days ago`
  return date.toLocaleDateString()
}

const dateOnly = (value) => (value ? new Date(value).toLocaleDateString() : '—')

onMounted(() => load())
</script>

<template>
  <div>
    <section class="hero" style="padding: 30px 36px">
      <span class="tagline">Participants · identity.participants.manage</span>
      <h1 style="font-size: 30px; margin: 6px 0 10px">Support at volume.</h1>
      <p class="lede" style="margin: 0">
        Callsign evidence, address deliverability and account state. Nothing on this page
        grants authority — that is the Admins section, and the route does not exist here.
      </p>
    </section>

    <p v-if="error" class="alert" role="alert" style="margin-bottom: 18px">{{ error }}</p>
    <p v-if="reauth.state.error" class="alert" role="alert" style="margin-bottom: 18px">
      {{ reauth.state.error }}
    </p>

    <div
      v-if="unreachable.length"
      class="card"
      style="margin-bottom: 18px; border-left: 4px solid var(--ochre)"
    >
      <div class="card-body" style="padding: 16px 22px">
        <strong>{{ unreachable.length }} on this page cannot be reached by email</strong>
        <ul style="margin: 8px 0 0; padding-left: 20px; font-size: 14px; color: var(--ink-2)">
          <li v-for="account in unreachable" :key="account.id">
            {{ account.displayName }} ({{ account.email }}) —
            {{ account.emailBounced ? 'the address hard-bounced' : 'the address is unconfirmed' }}
          </li>
        </ul>
        <p class="tiny" style="margin: 8px 0 0">
          Nothing was sent to these addresses. Open one to see the notification ledger.
        </p>
      </div>
    </div>

    <div class="card">
      <div class="card-head" style="display: flex; gap: 12px; align-items: center; flex-wrap: wrap">
        <h2 style="margin: 0">Participant accounts</h2>
        <span style="flex: 1"></span>
        <form
          style="display: flex; gap: 8px; flex-wrap: wrap; align-items: center"
          @submit.prevent="load()"
        >
          <label class="sr-only" for="p-q">Search by callsign, name or address</label>
          <input
            id="p-q"
            v-model="filters.q"
            class="inp"
            type="search"
            placeholder="Callsign, name, address"
            style="width: 220px"
          />
          <label class="sr-only" for="p-status">Account state</label>
          <select id="p-status" v-model="filters.status" class="sel" style="width: 140px">
            <option value="">Any state</option>
            <option value="pending">Pending</option>
            <option value="active">Active</option>
            <option value="closed">Closed</option>
          </select>
          <label class="sr-only" for="p-email">Address state</label>
          <select id="p-email" v-model="filters.emailState" class="sel" style="width: 150px">
            <option value="">Any address</option>
            <option value="verified">Verified</option>
            <option value="unverified">Unverified</option>
            <option value="bounced">Bounced</option>
          </select>
          <button class="go" type="submit">Filter</button>
        </form>
      </div>

      <div class="card-body" style="padding: 6px 22px 18px">
        <p v-if="loading" class="skeleton" style="margin: 18px 0" aria-live="polite">Loading…</p>

        <table v-else style="width: 100%; border-collapse: collapse; font-size: 14px">
          <caption class="sr-only">
            Participant accounts, their callsigns and address state
          </caption>
          <thead>
            <tr style="text-align: left; color: var(--ink-2); font-size: 12.5px">
              <th scope="col" style="padding: 10px 8px">Account</th>
              <th scope="col" style="padding: 10px 8px">State</th>
              <th scope="col" style="padding: 10px 8px">Callsign</th>
              <th scope="col" style="padding: 10px 8px">Registered</th>
              <th scope="col" style="padding: 10px 8px"><span class="sr-only">Actions</span></th>
            </tr>
          </thead>
          <tbody>
            <template v-for="account in items" :key="account.id">
              <tr style="border-top: 1px solid var(--line)">
                <td style="padding: 12px 8px">
                  <div style="font-weight: 620">{{ account.displayName }}</div>
                  <div class="tiny">{{ account.email }}</div>
                </td>
                <td style="padding: 12px 8px">
                  <span :class="['badge', `badge-${stateClass(account)}`]">
                    {{ stateLabel(account) }}
                  </span>
                </td>
                <td style="padding: 12px 8px">
                  <span v-if="account.primaryCallsign" class="scope">
                    {{ account.primaryCallsign }}
                  </span>
                  <span v-else class="tiny">none</span>
                </td>
                <td style="padding: 12px 8px">{{ when(account.createdAt) }}</td>
                <td style="padding: 12px 8px; text-align: right">
                  <button
                    class="go go-quiet"
                    type="button"
                    :aria-expanded="expanded === account.id"
                    :aria-controls="`p-detail-${account.id}`"
                    @click="openDetail(account)"
                  >
                    {{ expanded === account.id ? 'Close' : 'Review' }}
                  </button>
                </td>
              </tr>

              <tr v-if="expanded === account.id" :id="`p-detail-${account.id}`">
                <td colspan="5" style="padding: 6px 8px 22px; background: var(--sand-2)">
                  <p v-if="detail.loading" class="tiny">Loading the account…</p>
                  <p v-else-if="detail.error" class="alert" role="alert">{{ detail.error }}</p>

                  <div
                    v-else-if="detail.account"
                    style="display: grid; gap: 22px; padding: 12px 4px 0"
                  >
                    <!-- ── unreachable address ─────────────────────────────── -->
                    <section
                      v-if="detail.account.emailBounced || !detail.account.emailVerified"
                      class="card"
                      style="border-left: 4px solid var(--ochre)"
                    >
                      <div class="card-body" style="padding: 16px 18px">
                        <h3 style="margin: 0 0 6px; font-size: 15px">
                          The address cannot be reached
                        </h3>
                        <p style="margin: 0; font-size: 14px">
                          <template v-if="detail.account.emailBounced">
                            <strong>{{ detail.account.email }}</strong> is on the suppression
                            list: mail to it hard-bounced, so nothing more is sent until an
                            operator releases it.
                          </template>
                          <template v-else>
                            <strong>{{ detail.account.email }}</strong> was registered but never
                            confirmed.
                          </template>
                        </p>
                        <button
                          v-if="!detail.account.emailVerified && detail.account.status !== 'closed'"
                          class="go go-quiet"
                          type="button"
                          style="margin-top: 10px"
                          @click="resendVerification(detail.account)"
                        >
                          Queue a verification email
                        </button>
                        <p class="tiny" style="margin: 8px 0 0">
                          Queued, not sent: delivery is the notification worker's job, and it
                          records the outcome below.
                        </p>
                      </div>
                    </section>

                    <!-- ── notification ledger ─────────────────────────────── -->
                    <section>
                      <h3 style="margin: 0 0 6px; font-size: 15px">Recent notifications</h3>
                      <ul
                        v-if="detail.account.recentNotifications?.length"
                        style="margin: 0; padding-left: 18px"
                      >
                        <li
                          v-for="note in detail.account.recentNotifications"
                          :key="note.id"
                          style="margin-bottom: 6px"
                        >
                          <span class="scope">{{ note.template }}</span>
                          <span class="tiny">{{ note.status }}</span>
                          <span class="tiny"> · queued {{ when(note.createdAt) }}</span>
                          <span v-if="note.sentAt" class="tiny">
                            · sent {{ when(note.sentAt) }}
                          </span>
                          <span v-if="note.failureReason" class="tiny">
                            · {{ note.failureReason }}
                          </span>
                        </li>
                      </ul>
                      <p v-else class="tiny" style="margin: 0">
                        Nothing has been queued for this address.
                      </p>
                    </section>

                    <!-- ── callsigns and evidence ──────────────────────────── -->
                    <section>
                      <h3 style="margin: 0 0 6px; font-size: 15px">Callsigns</h3>
                      <p v-if="!detail.account.callsigns?.length" class="tiny" style="margin: 0">
                        This account has not claimed a callsign.
                      </p>
                      <div
                        v-for="callsign in detail.account.callsigns"
                        :key="callsign.id"
                        class="card"
                        style="margin-bottom: 12px"
                      >
                        <div class="card-body" style="padding: 16px 18px">
                          <div
                            style="display: flex; gap: 10px; align-items: baseline; flex-wrap: wrap"
                          >
                            <strong style="font-family: var(--num); font-size: 15px">
                              {{ callsign.value }}
                            </strong>
                            <span
                              :class="[
                                'badge',
                                callsign.status === 'VERIFIED'
                                  ? 'badge-active'
                                  : callsign.status === 'RETIRED'
                                    ? 'badge-suspended'
                                    : 'badge-blocked',
                              ]"
                            >
                              {{
                                callsign.status === 'UNVERIFIED' ? 'Awaiting review' : callsign.status
                              }}
                            </span>
                            <span v-if="callsign.primary" class="scope">primary</span>
                            <span v-if="callsign.validTo" class="tiny">
                              licence valid to {{ dateOnly(callsign.validTo) }}
                            </span>
                          </div>

                          <p v-if="callsign.decisionNote" class="tiny" style="margin: 8px 0 0">
                            <strong>Decision:</strong> {{ callsign.decisionNote }}
                            <span v-if="callsign.decidedAt">
                              ({{ when(callsign.decidedAt) }})</span
                            >
                          </p>

                          <h4 style="margin: 12px 0 4px; font-size: 13px">Evidence</h4>
                          <ul
                            v-if="callsign.evidence?.length"
                            style="margin: 0; padding-left: 18px; font-size: 14px"
                          >
                            <li
                              v-for="item in callsign.evidence"
                              :key="item.id"
                              style="margin-bottom: 4px"
                            >
                              {{ item.evidenceType.replace('_', ' ') }}
                              <span class="tiny">· {{ item.status }}</span>
                              <span v-if="item.hasObject" class="tiny">
                                · a document is attached
                              </span>
                              <span v-else class="tiny">· no document attached</span>
                            </li>
                          </ul>
                          <p v-else class="tiny" style="margin: 0">No evidence was submitted.</p>

                          <!-- The decision form. A reason is mandatory on both. -->
                          <div v-if="callsign.status !== 'RETIRED'" style="margin-top: 12px">
                            <div v-if="deciding.callsignId !== callsign.id" style="display: flex; gap: 8px">
                              <button
                                class="go"
                                type="button"
                                @click="startDecision(callsign.id, 'verify')"
                              >
                                Verify
                              </button>
                              <button
                                class="go go-quiet"
                                type="button"
                                @click="startDecision(callsign.id, 'reject')"
                              >
                                Reject
                              </button>
                            </div>

                            <form
                              v-else
                              style="display: grid; gap: 8px"
                              @submit.prevent="submitDecision(detail.account)"
                            >
                              <label
                                :for="`reason-${callsign.id}`"
                                style="font-size: 13px; font-weight: 620"
                              >
                                Reason for
                                {{ deciding.verb === 'verify' ? 'verifying' : 'rejecting' }}
                                <span class="tiny">
                                  (required — it is what the participant is told)
                                </span>
                              </label>
                              <textarea
                                :id="`reason-${callsign.id}`"
                                v-model="deciding.reason"
                                class="inp"
                                rows="2"
                                required
                                minlength="3"
                                maxlength="2000"
                                :placeholder="
                                  deciding.verb === 'verify'
                                    ? 'What you checked, and what settled it.'
                                    : 'What is wrong with the claim.'
                                "
                              ></textarea>
                              <div
                                v-if="deciding.verb === 'verify'"
                                style="display: flex; gap: 8px; align-items: center"
                              >
                                <label :for="`validto-${callsign.id}`" style="font-size: 13px">
                                  Licence valid to
                                </label>
                                <input
                                  :id="`validto-${callsign.id}`"
                                  v-model="deciding.validTo"
                                  class="inp"
                                  type="date"
                                />
                              </div>
                              <p v-if="deciding.error" class="alert" role="alert" style="margin: 0">
                                {{ deciding.error }}
                              </p>
                              <div style="display: flex; gap: 8px">
                                <button class="go" type="submit" :disabled="deciding.busy">
                                  {{ deciding.busy ? 'Saving…' : 'Record the decision' }}
                                </button>
                                <button class="go go-quiet" type="button" @click="cancelDecision">
                                  Cancel
                                </button>
                              </div>
                            </form>
                          </div>
                          <p v-else class="tiny" style="margin: 8px 0 0">
                            A retired callsign is history; it cannot be re-decided.
                          </p>
                        </div>
                      </div>
                    </section>

                    <!-- ── account state ───────────────────────────────────── -->
                    <section style="display: flex; gap: 10px; flex-wrap: wrap; align-items: center">
                      <button
                        v-if="detail.account.status === 'closed'"
                        class="btn btn-ghost"
                        type="button"
                        @click="reopenAccount(detail.account)"
                      >
                        Reopen the account
                      </button>
                      <button
                        v-else
                        class="btn btn-ghost"
                        type="button"
                        :disabled="detail.account.id === session.accountId"
                        @click="closeAccount(detail.account)"
                      >
                        Close the account
                      </button>
                      <span class="tiny">
                        Closing revokes every session and publishes
                        <code>core.account.closed.v1</code>. Nothing is deleted.
                      </span>
                    </section>

                    <p class="tiny" style="margin: 0">
                      This section cannot grant a role, and there is no route here that could:
                      privilege belongs to the Admins section.
                    </p>
                  </div>
                </td>
              </tr>
            </template>
          </tbody>
        </table>

        <p v-if="!loading && !items.length" class="empty">No participant matches that filter.</p>

        <button
          v-if="nextCursor"
          class="go go-quiet"
          type="button"
          style="margin-top: 14px"
          @click="load(false)"
        >
          Load more
        </button>
      </div>
    </div>
  </div>

  <ReauthDialog
    :open="reauth.state.open"
    :action="reauth.state.action"
    @done="reauth.retryNow()"
    @cancel="reauth.cancel()"
  />
</template>

<style scoped>
.badge {
  display: inline-block;
  padding: 3px 10px;
  border-radius: 999px;
  font-size: 12px;
  font-weight: 650;
}
.badge-active {
  background: var(--sage-soft);
  color: #2f4a2c;
}
.badge-blocked {
  background: var(--clay-soft);
  color: #6d2f14;
}
.badge-suspended {
  background: var(--ochre-soft);
  color: #6a4a10;
}
.scope {
  font-family: var(--num);
  font-size: 11px;
  padding: 2px 8px;
  border-radius: 6px;
  background: var(--card);
  color: var(--ink-2);
  display: inline-block;
  margin-right: 4px;
}
.go-quiet {
  background: var(--sand-2);
  color: var(--ink);
  padding: 6px 14px;
}
textarea.inp {
  width: 100%;
  font: inherit;
  color: var(--ink);
  background: var(--card);
  border: 1.5px solid var(--line);
  border-radius: var(--r-ctl);
  padding: 10px 12px;
  resize: vertical;
}
</style>
