// MCP Events (webhook delivery) for `asb connector`. An AI account subscribes to the event inbox.message; when a message comes into
// the inbox of its label, the connector sends one signed POST to the callback of the account. The event has only the sender name and
// the number of waiting messages, never the message text. Callbacks go only to allowed HTTPS hosts (connectors.api.openai.com).
// A subscription belongs to the URL secret of its label: a rotate or an unpair ends it. No log line or error text holds the
// callback URL or a secret.
import { createHash, createHmac, randomBytes, timingSafeEqual } from 'node:crypto';
import { promises as fs, watch } from 'node:fs';
import https from 'node:https';
import path from 'node:path';
import { inboxTail } from './connector-inbox.mjs';
import { stateDir } from './platform-paths.mjs';

export const INBOX_EVENT_NAME = 'inbox.message';
export const DEFAULT_CALLBACK_HOSTS = ['connectors.api.openai.com'];
export const EVENTS_LIFETIME_MS = 7 * 24 * 60 * 60 * 1000;
export const MAX_SUBSCRIPTIONS_PER_LABEL = 5;
// Each subscribe call sends one verification POST, so a URL secret holder gets at most 10 of them an hour (a refresh needs one in 7 days).
export const MAX_SUBSCRIBE_CALLS_PER_HOUR = 10;
export const EVENTS_COALESCE_MS = 60_000;
export const EVENTS_SCAN_MS = 60_000;
export const EVENTS_RETRY_WAITS_MS = [5000, 30_000];
export const EVENTS_REQUEST_TIMEOUT_MS = 10_000;
const LABEL = /^[a-z0-9-]{1,32}$/;
const MAX_CALLBACK_URL = 2048;

export const connectorEventsPath = (env = process.env, platform = process.platform) =>
  (platform === 'win32' ? path.win32 : path.posix).join(stateDir(env, platform), 'connector-events.json');

const record = (value) => value !== null && typeof value === 'object' && !Array.isArray(value);
const ownerOf = (entry) => createHash('sha256').update(entry.secret).digest('hex');
const rpcFailure = (code, message, data) => Object.assign(new Error(message), { rpc: { code, message, ...(data ? { data } : {}) } });
const timeoutError = () => Object.assign(new Error('The callback did not answer in time.'), { code: 'timeout' });

// `whsec_` and base64 of 24 to 64 bytes.
export function validWebhookSecret(value) {
  if (typeof value !== 'string' || !/^whsec_[A-Za-z0-9+/]+={0,2}$/.test(value) || value.slice(6).replace(/=+$/, '').length % 4 === 1) return false;
  const size = Buffer.from(value.slice(6), 'base64').length;
  return size >= 24 && size <= 64;
}

// `v1,` and the base64 HMAC-SHA256 of `<id>.<timestamp>.<body>`, with the decoded key after `whsec_`.
export const signWebhook = (secret, webhookId, timestamp, body) =>
  `v1,${createHmac('sha256', Buffer.from(secret.slice(6), 'base64')).update(`${webhookId}.${timestamp}.${body}`).digest('base64')}`;

// https, an allowed host, the default port, no user information, at most 2048 characters.
export function callbackAllowed(text, hosts = DEFAULT_CALLBACK_HOSTS) {
  if (typeof text !== 'string' || text.length > MAX_CALLBACK_URL) return false;
  let url;
  try { url = new URL(text); } catch { return false; }
  return url.protocol === 'https:' && hosts.includes(url.hostname) && url.port === '' && !url.username && !url.password;
}

// The arguments are always empty (the event takes none), so their canonical JSON is {}.
export const subscriptionId = (label, url, name) =>
  `sub_${createHash('sha256').update(JSON.stringify([label, url, name, {}])).digest('hex').slice(0, 32)}`;

const emptyArguments = (value) => value === undefined || value === null || (record(value) && Object.keys(value).length === 0);

const validSubscription = (value) => record(value) && LABEL.test(value.label) && /^[a-f0-9]{64}$/.test(value.owner)
  && value.name === INBOX_EVENT_NAME && typeof value.url === 'string' && validWebhookSecret(value.secret)
  && Number.isSafeInteger(value.refreshBeforeMs);

// A missing or bad file is an empty store: the account makes its subscription again at its next refresh.
async function loadStore(file) {
  let value = null;
  try { value = JSON.parse(await fs.readFile(file, 'utf8')); }
  catch (error) { if (error.code !== 'ENOENT' && !(error instanceof SyntaxError)) throw error; }
  const store = { schema: 1, subscriptions: {}, notified: {} };
  if (value?.schema !== 1 || !record(value.subscriptions) || !record(value.notified)) return store;
  for (const [id, subscription] of Object.entries(value.subscriptions)) {
    if (/^sub_[a-f0-9]{32}$/.test(id) && validSubscription(subscription)) store.subscriptions[id] = subscription;
  }
  for (const [label, id] of Object.entries(value.notified)) if (LABEL.test(label) && Number.isSafeInteger(id) && id >= 0) store.notified[label] = id;
  return store;
}

// Owner-only, written whole through a temporary file, as the inbox and the connector file.
async function saveStore(file, store) {
  const temporary = `${file}.${process.pid}.tmp`;
  await fs.mkdir(path.dirname(file), { recursive: true, mode: 0o700 });
  await fs.rm(temporary, { force: true });
  try {
    await fs.writeFile(temporary, JSON.stringify(store) + '\n', { flag: 'wx', mode: 0o600 });
    await fs.rename(temporary, file);
    await fs.chmod(file, 0o600);
  } finally { await fs.rm(temporary, { force: true }); }
}

// For `asb connector unpair`: the subscriptions and the notified mark of these labels go.
export async function forgetConnectorEvents(file, labels) {
  const store = await loadStore(file);
  const before = JSON.stringify(store);
  for (const [id, subscription] of Object.entries(store.subscriptions)) if (labels.includes(subscription.label)) delete store.subscriptions[id];
  for (const label of labels) delete store.notified[label];
  if (JSON.stringify(store) !== before) await saveStore(file, store);
}

// Deletes the subscriptions whose label is gone, whose label has a new URL secret, whose time is over, or whose callback is no longer
// allowed (the store is a file, and the host list can change), and the marks of labels that are gone.
function prune(store, connectors, nowMs, hosts) {
  for (const [id, subscription] of Object.entries(store.subscriptions)) {
    const entry = Object.hasOwn(connectors, subscription.label) ? connectors[subscription.label] : null;
    if (!entry || ownerOf(entry) !== subscription.owner || subscription.refreshBeforeMs < nowMs || !callbackAllowed(subscription.url, hosts)) {
      delete store.subscriptions[id];
    }
  }
  for (const label of Object.keys(store.notified)) if (!Object.hasOwn(connectors, label)) delete store.notified[label];
}

// One POST with no redirects, HTTPS only. The reply: its status and at most 64 KiB of its body.
export function httpsPost(url, { headers, body, timeoutMs }) {
  return new Promise((resolve, reject) => {
    const target = new URL(url);
    if (target.protocol !== 'https:') { reject(Object.assign(new Error('Only HTTPS callbacks are allowed.'), { code: 'not-https' })); return; }
    const fail = (error) => reject(error.name === 'AbortError' ? timeoutError() : error);
    const request = https.request(target, { method: 'POST', agent: false, signal: AbortSignal.timeout(timeoutMs),
      headers: { ...headers, 'content-length': Buffer.byteLength(body) } }, (response) => {
      const chunks = [];
      let size = 0;
      response.on('data', (chunk) => { if ((size += chunk.length) <= 64 * 1024) chunks.push(chunk); });
      response.on('error', fail);
      response.on('end', () => resolve({ status: response.statusCode, body: Buffer.concat(chunks).toString('utf8') }));
    });
    request.on('error', fail);
    request.end(body);
  });
}

// `current` gives the connector config of the moment. `deviceCheck(label, entry)` gives 'ok', 'gone' (HTTP 401), or 'unknown'.
// `post(url, { headers, body, timeoutMs })` gives { status, body } or throws (code 'timeout' for a timeout). `log` gets one line
// without a URL or a secret.
export function createConnectorEvents({ file, inboxDir, current, deviceCheck, post = httpsPost, now = Date.now,
  timers = { setTimeout, clearTimeout }, callbackHosts = DEFAULT_CALLBACK_HOSTS, log = () => {}, watchDir = watch }) {
  const connectorsNow = async () => (await current())?.connectors ?? {};
  // One read-change-write of the store at a time in this process. It writes only when the store changed.
  let queue = Promise.resolve();
  const update = (change) => {
    const next = queue.then(async () => {
      const store = await loadStore(file);
      const before = JSON.stringify(store);
      const value = await change(store);
      if (JSON.stringify(store) !== before) await saveStore(file, store);
      return value;
    });
    queue = next.catch(() => {});
    return next;
  };
  const later = (run, ms) => {
    const handle = timers.setTimeout(run, ms);
    handle?.unref?.();
    return handle;
  };
  const signedHeaders = (secret, webhookId, id, body) => {
    const timestamp = String(Math.floor(now() / 1000));
    return { 'content-type': 'application/json', 'webhook-id': webhookId, 'webhook-timestamp': timestamp,
      'webhook-signature': signWebhook(secret, webhookId, timestamp, body), 'X-MCP-Subscription-Id': id };
  };
  // The times of the subscribe calls of the last hour, by label.
  const subscribeCalls = new Map();
  const countOf = (store, label, owner, nowMs) => Object.values(store.subscriptions)
    .filter((subscription) => subscription.label === label && subscription.owner === owner && subscription.refreshBeforeMs >= nowMs).length;

  // A 2xx reply whose JSON body echoes the challenge. null when it passed, else the reason.
  async function verifyCallback(url, secret, id) {
    const challenge = randomBytes(24).toString('base64url');
    const body = JSON.stringify({ type: 'verification', challenge });
    try {
      const reply = await post(url, { headers: signedHeaders(secret, `msg_verification_${randomBytes(16).toString('hex')}`, id, body), body,
        timeoutMs: EVENTS_REQUEST_TIMEOUT_MS });
      let echoed = null;
      try { echoed = JSON.parse(reply.body)?.challenge; } catch {}
      const expected = Buffer.from(challenge);
      const given = Buffer.from(typeof echoed === 'string' ? echoed : '');
      const passed = reply.status >= 200 && reply.status < 300 && given.length === expected.length && timingSafeEqual(given, expected);
      return passed ? null : 'challenge_failed';
    } catch (error) { return error.code === 'timeout' ? 'timeout' : 'challenge_failed'; }
  }

  async function subscribe(label, entry, params) {
    const refuse = (reason, message) => {
      log(`events ${label} subscribe failed ${reason}`);
      return rpcFailure(-32602, message);
    };
    if (params.name !== INBOX_EVENT_NAME) throw refuse('unknown_event', 'Unknown event.');
    if (!emptyArguments(params.arguments)) throw refuse('bad_arguments', 'inbox.message takes no arguments.');
    const delivery = record(params.delivery) ? params.delivery : {};
    if (delivery.mode !== 'webhook') throw refuse('bad_delivery', 'Only webhook delivery is supported.');
    if (!callbackAllowed(delivery.url, callbackHosts)) throw refuse('callback_not_allowed', 'The callback URL is not allowed.');
    if (!validWebhookSecret(delivery.secret)) throw refuse('bad_secret', 'The delivery secret is not valid.');
    const calls = (subscribeCalls.get(label) ?? []).filter((atMs) => now() - atMs < 3_600_000);
    subscribeCalls.set(label, calls);
    if (calls.length >= MAX_SUBSCRIBE_CALLS_PER_HOUR) throw refuse('rate_limited', 'Too many subscribe calls for this account. Try again later.');
    calls.push(now());
    const id = subscriptionId(label, delivery.url, params.name);
    const owner = ownerOf(entry);
    const tooMany = (store, nowMs) => !Object.hasOwn(store.subscriptions, id) && countOf(store, label, owner, nowMs) >= MAX_SUBSCRIPTIONS_PER_LABEL;
    const TOO_MANY = 'Too many subscriptions for this account.';
    if (tooMany(await loadStore(file), now())) throw refuse('too_many', TOO_MANY);
    const reason = await verifyCallback(delivery.url, delivery.secret, id);
    if (reason) {
      log(`events ${label} subscribe failed ${reason}`);
      throw rpcFailure(-32015, 'CallbackEndpointError', { reason });
    }
    const nowMs = now();
    const lifetimeMs = typeof params.ttlMs === 'number' && params.ttlMs > 0 ? Math.min(params.ttlMs, EVENTS_LIFETIME_MS) : EVENTS_LIFETIME_MS;
    const refreshBeforeMs = Math.floor(nowMs + lifetimeMs);
    // Messages that wait now do not fire.
    let baseline = 0;
    try { baseline = (await inboxTail(inboxDir, label, { nowMs })).newest?.id ?? 0; } catch {}
    const connectors = await connectorsNow();
    await update((store) => {
      prune(store, connectors, nowMs, callbackHosts);
      if (tooMany(store, nowMs)) throw refuse('too_many', TOO_MANY);
      store.subscriptions[id] = { label, owner, name: params.name, url: delivery.url, secret: delivery.secret, refreshBeforeMs };
      if (!Object.hasOwn(store.notified, label)) store.notified[label] = baseline;
    });
    log(`events ${label} subscribe ok ${id}`);
    return { id, refreshBefore: new Date(refreshBeforeMs).toISOString(), cursor: null, truncated: false };
  }

  async function unsubscribe(label, params) {
    const delivery = record(params.delivery) ? params.delivery : {};
    if (params.name !== INBOX_EVENT_NAME || !emptyArguments(params.arguments) || typeof delivery.url !== 'string') return {};
    const id = subscriptionId(label, delivery.url, params.name);
    const removed = await update((store) => {
      const had = Object.hasOwn(store.subscriptions, id);
      delete store.subscriptions[id];
      return had;
    });
    if (removed) log(`events ${label} unsubscribe ${id}`);
    return {};
  }

  // The subscription of this id while it is still in force, else null.
  async function liveSubscription(id) {
    const subscription = (await loadStore(file)).subscriptions[id];
    const connectors = await connectorsNow();
    const entry = subscription && Object.hasOwn(connectors, subscription.label) ? connectors[subscription.label] : null;
    if (subscription && !callbackAllowed(subscription.url, callbackHosts)) {
      await update((store) => { delete store.subscriptions[id]; });
      return null;
    }
    return entry && ownerOf(entry) === subscription.owner && subscription.refreshBeforeMs >= now() ? subscription : null;
  }

  // One event, up to 3 attempts. Each attempt reads the subscription again (an unsubscribe, a rotate, or a refresh with a new
  // secret can come between) and signs again with a new timestamp; the body and the event id stay.
  async function deliver(id, label, data) {
    const eventId = `evt_${randomBytes(16).toString('hex')}`;
    const body = JSON.stringify({ eventId, name: INBOX_EVENT_NAME, timestamp: new Date(now()).toISOString(), data, cursor: null });
    let reason = 'error';
    for (let attempt = 0; attempt <= EVENTS_RETRY_WAITS_MS.length; attempt += 1) {
      if (attempt > 0) await new Promise((resolve) => later(resolve, EVENTS_RETRY_WAITS_MS[attempt - 1]));
      const subscription = await liveSubscription(id);
      if (!subscription) return;
      try {
        const { status } = await post(subscription.url, { headers: signedHeaders(subscription.secret, eventId, id, body), body,
          timeoutMs: EVENTS_REQUEST_TIMEOUT_MS });
        if (status >= 200 && status < 300) { log(`events ${label} delivered ${id} HTTP ${status}`); return; }
        reason = `HTTP ${status}`;
        if (status === 410) {
          await update((store) => { delete store.subscriptions[id]; });
          log(`events ${label} delivery failed ${id} HTTP 410, subscription removed`);
          return;
        }
        if (status === 413) break;
      } catch (error) { reason = error.code === 'timeout' ? 'timeout' : 'network error'; }
    }
    log(`events ${label} delivery failed ${id} ${reason}`);
  }

  // One delivery round of a label: one event to each live subscription when the inbox has a message newer than the last event.
  async function round(label) {
    const connectors = await connectorsNow();
    const nowMs = now();
    const live = await update((store) => {
      prune(store, connectors, nowMs, callbackHosts);
      return Object.keys(store.subscriptions).filter((id) => store.subscriptions[id].label === label);
    });
    if (!live.length) return;
    const { newest, waiting } = await inboxTail(inboxDir, label, { nowMs });
    const highest = newest?.id ?? 0;
    if (highest <= ((await loadStore(file)).notified[label] ?? 0)) return;
    // Fail closed, as the inbox tools: a removed device loses its subscriptions; no answer skips this round.
    const device = await deviceCheck(label, connectors[label]);
    if (device === 'gone') {
      await update((store) => { for (const id of live) delete store.subscriptions[id]; });
      for (const id of live) log(`events ${label} delivery failed ${id} device removed, subscription removed`);
      return;
    }
    if (device !== 'ok') return;
    lastRoundAt.set(label, nowMs);
    await Promise.all(live.map((id) => deliver(id, label, { from: newest.from, waiting })));
    await update((store) => { store.notified[label] = Math.max(store.notified[label] ?? 0, highest); });
  }

  // At most one delivery round for each label in 60 s; a message inside that time goes in the next round.
  const lastRoundAt = new Map();
  const waits = new Map();
  const running = new Set();
  const again = new Set();
  let stopped = false;
  let scanTimer = null;
  let watcher = null;
  function poke(label) {
    if (stopped || !LABEL.test(label ?? '')) return;
    if (running.has(label)) { again.add(label); return; }
    if (waits.has(label)) return;
    const waitMs = (lastRoundAt.get(label) ?? -Infinity) + EVENTS_COALESCE_MS - now();
    if (waitMs > 0) {
      waits.set(label, later(() => { waits.delete(label); poke(label); }, waitMs));
      return;
    }
    running.add(label);
    round(label).catch((error) => log(`events ${label} delivery failed - ${typeof error.code === 'string' ? error.code : 'error'}`))
      .finally(() => {
        running.delete(label);
        if (again.delete(label)) poke(label);
      });
  }
  const pokeAll = async () => {
    const store = await loadStore(file);
    for (const label of new Set(Object.values(store.subscriptions).map((subscription) => subscription.label))) poke(label);
  };

  return {
    subscribe,
    unsubscribe,
    poke,
    // A watch on the inbox folder (the CLI `asb connector send` writes from another process) and a scan each 60 s as a fallback.
    async start() {
      await fs.mkdir(inboxDir, { recursive: true, mode: 0o700 });
      try {
        watcher = watchDir(inboxDir, { persistent: false }, (type, name) => {
          const match = /^([a-z0-9-]{1,32})\.json/.exec(String(name ?? ''));
          if (match) poke(match[1]);
          else pokeAll().catch(() => {});
        });
        watcher.on('error', () => {}); // The scan still runs.
      } catch {}
      const scan = () => {
        pokeAll().catch(() => {});
        scanTimer = later(scan, EVENTS_SCAN_MS);
      };
      scan();
    },
    stop() {
      stopped = true;
      watcher?.close();
      timers.clearTimeout(scanTimer);
      for (const handle of waits.values()) timers.clearTimeout(handle);
      waits.clear();
    },
  };
}
