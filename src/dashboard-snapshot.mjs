import { createHash, randomBytes } from 'node:crypto';
import { constants, watch } from 'node:fs';
import { chmod, lstat, mkdir, open, readdir, rename, stat, unlink, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { getClaudeCacheStats } from './claude-data.mjs';
import { getCodexCacheStats } from './codex-data.mjs';
import { durationSince, hitRatePercent, positiveInteger } from './local-http.mjs';

const DEFAULT_DASHBOARD_WATCH_DEBOUNCE_MS = 500;
// Service mode with full watch coverage: watch events, peer changes, and status expiries start scans; this is the safety scan.
const SERVICE_SAFETY_SCAN_MS = 30_000;
// The safety scan with full watch coverage, also while a local row works.
const SERVICE_REST_SCAN_MS = 300_000;
// The scan interval comes from the local rows; the JSON interval also counts member rows, for the board and the phone.
const scanIntervalMs = (dashboard) => (dashboard?.localRefreshIntervalMs ?? dashboard?.refreshIntervalMs) === 2_000 ? 2_000 : 5_000;
// The list content of a dashboard: all of it but the time and the counters. `summary` keeps the list from being empty.
const contentText = (dashboard) => {
  const { generatedAtMs: _, performance: __, ...rows } = dashboard;
  return JSON.stringify({ ...rows, summary: { ...(rows.summary || {}) } });
};

const SAVED_LIST_VERSION = 1;
const SAVED_LIST_MAX_BYTES = 16 * 1024 * 1024;
const SAVED_LIST_WRITE_MS = 30_000;
const SAVED_LIST_KEYS = new Set(['threads', 'summary', 'providers', 'messages', 'pinnedOrder', 'refreshIntervalMs', 'persistentUnread', 'sourcesRevision']);
const SAVED_SUMMARY_KEYS = ['needs', 'working', 'total'];
const plainObject = (value) => Boolean(value) && typeof value === 'object' && !Array.isArray(value);
const nonNegativeInt = (value) => Number.isSafeInteger(value) && value >= 0;
const validSavedList = (list) => {
  if (!plainObject(list)) return false;
  for (const key of Object.keys(list)) if (!SAVED_LIST_KEYS.has(key)) return false;
  if (!Array.isArray(list.threads) || list.threads.some((row) => !plainObject(row) || typeof row.id !== 'string' || row.remote
    || Object.hasOwn(row, 'questionText') || Object.hasOwn(row, 'question') || Object.hasOwn(row, 'approval'))) return false;
  if (!plainObject(list.summary) || Object.keys(list.summary).length !== SAVED_SUMMARY_KEYS.length
    || !SAVED_SUMMARY_KEYS.every((key) => Object.hasOwn(list.summary, key) && nonNegativeInt(list.summary[key]))) return false;
  if (Object.hasOwn(list, 'providers') && (!Array.isArray(list.providers)
    || list.providers.some((provider) => !plainObject(provider) || (Object.hasOwn(provider, 'message') && typeof provider.message !== 'string')))) return false;
  if (Object.hasOwn(list, 'messages') && (!Array.isArray(list.messages) || list.messages.some((message) => !plainObject(message)))) return false;
  if (Object.hasOwn(list, 'pinnedOrder') && (!Array.isArray(list.pinnedOrder) || list.pinnedOrder.some((id) => typeof id !== 'string'))) return false;
  if (Object.hasOwn(list, 'refreshIntervalMs') && (typeof list.refreshIntervalMs !== 'number'
    || !Number.isFinite(list.refreshIntervalMs) || list.refreshIntervalMs <= 0)) return false;
  if (Object.hasOwn(list, 'persistentUnread') && typeof list.persistentUnread !== 'boolean') return false;
  if (Object.hasOwn(list, 'sourcesRevision') && list.sourcesRevision !== null && typeof list.sourcesRevision !== 'string') return false;
  return true;
};
const listHash = (text) => createHash('sha256').update(text).digest('base64url');
// A regular file of this user with the exact mode. Windows has no mode bits and no user ID for the file.
const privateEntry = (info, mode) => info.isFile() && (process.platform === 'win32' || info.uid === process.getuid() && (info.mode & 0o7777) === mode);
const privateFolder = (info) => info.isDirectory() && (process.platform === 'win32' || info.uid === process.getuid() && (info.mode & 0o7777) === 0o700);

// The content of the saved last list: the same list text, without member rows, their pins, or their messages. The live
// dashboard has no summary counts, so the saved list gets counts of the local rows only.
const savedListText = (dashboard) => {
  const threads = dashboard.threads.filter((row) => !row.remote);
  const ids = new Set(threads.map((row) => row.id));
  const summary = { needs: 0, working: 0, total: 0 };
  for (const row of threads) {
    if (row.archived) continue;
    summary.total += 1;
    if (row.pending === true) summary.needs += 1;
    if (row.state === 'working') summary.working += 1;
  }
  // The phone message field is read at each scan (src/switchboard.mjs), never from the saved list, so it goes from the rows here.
  return contentText({ ...dashboard, threads: threads.map(({ canMessage: _canMessage, canAttach: _canAttach, messageReason: _messageReason, ...row }) => row),
    ...(dashboard.messages && { messages: dashboard.messages.filter(({ from, to }) => ids.has(from) && ids.has(to)) }),
    ...(dashboard.pinnedOrder && { pinnedOrder: dashboard.pinnedOrder.filter((id) => !id.startsWith('m:')) }),
    ...(dashboard.localRefreshIntervalMs && { refreshIntervalMs: dashboard.localRefreshIntervalMs }),
    summary });
};

async function readSavedList(file) {
  try {
    if (!privateFolder(await lstat(path.dirname(file)))) return null;
    const info = await lstat(file);
    if (!privateEntry(info, 0o600) || info.size > SAVED_LIST_MAX_BYTES) return null;
    // O_NOFOLLOW: a path that was replaced by a symlink after the check is not read. O_NONBLOCK: a pipe cannot make the start wait.
    const handle = await open(file, constants.O_RDONLY | (constants.O_NOFOLLOW || 0) | (constants.O_NONBLOCK || 0));
    try {
      const opened = await handle.stat();
      if (!privateEntry(opened, 0o600) || opened.size !== info.size) return null;
      const bytes = Buffer.allocUnsafe(info.size + 1);
      let offset = 0;
      while (offset < bytes.length) {
        const { bytesRead } = await handle.read(bytes, offset, bytes.length - offset, offset);
        if (!bytesRead) break;
        offset += bytesRead;
      }
      if (offset !== info.size) return null;
      const value = JSON.parse(bytes.toString('utf8', 0, offset));
      if (!plainObject(value) || value.version !== SAVED_LIST_VERSION || typeof value.machineId !== 'string' || !value.machineId
        || !Number.isSafeInteger(value.savedAtMs) || value.savedAtMs <= 0
        || !Object.hasOwn(value, 'sourcesRevision') || value.list?.sourcesRevision !== value.sourcesRevision
        || !validSavedList(value.list)) return null;
      return value;
    } finally { await handle.close(); }
  } catch { return null; }
}

// Writes one list. The folder is 0700 and the file 0600; the content goes to a temporary file that a rename replaces, so a
// reader sees one complete list.
async function writeSavedList(file, text) {
  const directory = path.dirname(file);
  await mkdir(directory, { recursive: true, mode: 0o700 });
  const info = await lstat(directory);
  if (!privateFolder(info)) {
    if (!info.isDirectory() || process.platform === 'win32' || info.uid !== process.getuid()) return false;
    await chmod(directory, 0o700);
  }
  const temporary = `${file}.${process.pid}.${randomBytes(8).toString('hex')}.tmp`;
  try {
    await writeFile(temporary, text, { mode: 0o600, flag: 'wx' });
    await rename(temporary, file);
    return true;
  } finally { await unlink(temporary).catch(() => {}); }
}

// Equal ordered JSON fields let a scan keep the text. A shared object can have changed in place, so it does not count as equal.
const sameListValue = (a, b) => {
  if (a === b) return !a || typeof a !== 'object';
  if (!a || !b || typeof a !== 'object' || typeof b !== 'object' || Array.isArray(a) !== Array.isArray(b)) return false;
  const keys = Object.keys(a), other = Object.keys(b);
  return keys.length === other.length && keys.every((key, index) => key === other[index] && sameListValue(a[key], b[key]));
};
const sameList = (a, b) => {
  if (!a || !b || a === b) return false;
  const fields = (value) => Object.keys(value).filter((key) => !['generatedAtMs', 'performance'].includes(key));
  const keys = fields(a), other = fields(b);
  return keys.length === other.length && keys.every((key, index) => key === other[index] && sameListValue(a[key], b[key]));
};

// An absolute POSIX path with no `.` or `..` part, no double separator, and no separator at the end: `path.resolve` keeps it as it is.
const NOT_NORMAL_POSIX = /\/\/|\/\.\.?(?:\/|$)|.\/$/;

// The reuse check of one trusted scan: true for a path that is inside no changed hint and is a watched folder, a file in one,
// or a path below a recursive watch root. The loaders build their paths with `path.join` from resolved roots, so on POSIX a normal
// absolute path is its own key; Windows keys are in lower case. Each path gets its answer once per scan.
export function reuseCheck({ platform = process.platform, changed = [], directories = [], recursive = [] } = {}) {
  const watchKey = platform === 'win32' ? (filePath) => path.resolve(filePath).toLowerCase()
    : (filePath) => filePath.startsWith('/') && !NOT_NORMAL_POSIX.test(filePath) ? filePath : path.resolve(filePath);
  const changedKeys = new Set(changed.map(watchKey));
  const changedPrefixes = [...changedKeys].map((hint) => `${hint}${path.sep}`);
  const directoryKeys = new Set(directories.map(watchKey));
  const recursivePrefixes = recursive.map((root) => `${watchKey(root)}${path.sep}`);
  const answers = new Map();
  return (filePath) => {
    let answer = answers.get(filePath);
    if (answer !== undefined) return answer;
    const target = watchKey(filePath);
    answer = !changedKeys.has(target) && !changedPrefixes.some((prefix) => target.startsWith(prefix))
      && (directoryKeys.has(target) || directoryKeys.has(path.dirname(target))
        || recursivePrefixes.some((prefix) => target.startsWith(prefix)));
    answers.set(filePath, answer);
    return answer;
  };
}

export class DashboardSnapshot {
  constructor({
    dashboardWatchPaths = [],
    dashboardSourceChanged = () => {},
    watchDashboardPath = watch,
    dashboardSetTimeout = setTimeout,
    dashboardClearTimeout = clearTimeout,
    dashboardPlatform = process.platform,
    dashboardWatchDebounceMs = positiveInteger(
      process.env.DASHBOARD_WATCH_DEBOUNCE_MS,
      DEFAULT_DASHBOARD_WATCH_DEBOUNCE_MS,
    ),
    now = Date.now,
    serviceMode = false,
    loadDashboard,
    openThread,
    savedListFile = '',
    savedListMachineId = () => '',
    readSourcesRevision = async () => null,
    // Extra fields of each `dashboard` event (the panel tag); the events keep their order.
    dashboardEventFields = null,
    // The counters of the reader position saves, or null; it is not part of the list.
    readerPositionStats = () => null,
  } = {}) {
    const getWatchPaths = async () => typeof dashboardWatchPaths === 'function' ? await dashboardWatchPaths() : dashboardWatchPaths || [];
    let dashboardLoadPromise = null;
    let dashboardForcedFollowUp = null;
    let dashboardCache = null;
    const dashboardEventClients = new Set();
    let dashboardEventVersion = 0;
    let dashboardInvalidationTimer = null;
    let dashboardInvalidationReason = 'file-change';
    let dashboardDirty = false;
    let dashboardGeneration = 0;
    // Moves with each scan that changed the list and with each invalidation. Each in-place change of a cached row ends in an invalidation, so the revision shows it.
    let dashboardRevision = 0;
    // The list content of the cached dashboard at one revision; an in-place change moves the revision, so the text is made again.
    let listState = null;
    let dashboardListReusable = true;
    let hasFreshList = false;
    const savedListPath = serviceMode ? savedListFile : '';
    let savedStartup = null;
    let startupList = null;
    let lastSavedHash = '';
    let lastWriteAtMs = -Infinity;
    let saving = false;
    const loadLastList = async () => {
      const value = await readSavedList(savedListPath);
      const revision = await readSourcesRevision();
      if (!value || value.machineId !== savedListMachineId() || (value.sourcesRevision ?? null) !== (revision ?? null)) return;
      const text = JSON.stringify(value.list);
      if (!hasFreshList && !dashboardClosed) startupList = { text, savedAtMs: value.savedAtMs };
      lastWriteAtMs = Math.min(now(), value.savedAtMs);
      lastSavedHash = listHash(text);
    };
    const saveLastList = (dashboard) => {
      if (!savedListPath || dashboardClosed || saving || now() - lastWriteAtMs < SAVED_LIST_WRITE_MS) return;
      const machineId = savedListMachineId();
      if (!machineId) return;
      saving = true;
      // Do the work after the scan and its clients can use the fresh list. Never make a scan wait on this file.
      setImmediate(async () => {
        try {
          await savedStartup;
          // The revision that the scan used; without one on the list, the revision now.
          const sourcesRevision = dashboard.sourcesRevision ?? (await readSourcesRevision()) ?? null;
          const savedAtMs = now();
          if (dashboardClosed || savedAtMs - lastWriteAtMs < SAVED_LIST_WRITE_MS) return;
          const text = savedListText(dashboard);
          if (Buffer.byteLength(text) > SAVED_LIST_MAX_BYTES) return;
          const hash = listHash(text);
          if (hash === lastSavedHash) return;
          const header = JSON.stringify({ version: SAVED_LIST_VERSION, machineId, sourcesRevision, savedAtMs });
          const record = `${header.slice(0, -1)},"list":${text}}`;
          if (Buffer.byteLength(record) > SAVED_LIST_MAX_BYTES) return;
          lastWriteAtMs = savedAtMs;
          if (await writeSavedList(savedListPath, record)) lastSavedHash = hash;
        } catch {} finally { saving = false; }
      });
    };
    const listText = (dashboard) => {
      if (listState?.dashboard === dashboard && listState.revision === dashboardRevision) return listState.text;
      const text = contentText(dashboard);
      if (dashboard === dashboardCache?.dashboard) listState = { dashboard, revision: dashboardRevision, text };
      return text;
    };
    let dashboardLastScanStartedAtMs = -Infinity;
    let dashboardRetryAfterMs = 0;
    let dashboardClosed = false;
    let dashboardWatchCoverage = false;
    let dashboardWatchRetryTimer = null;
    let dashboardWatchRetryDueMs = Infinity;
    let dashboardServiceTimer = null;
    let dashboardServiceDueAtMs = Infinity;
    let dashboardStatusTimer = null;
    let dashboardWatchReconcilePromise = null;
    let dashboardWatchWalkedAtMs = -Infinity;
    let dashboardWatchWalkedPaths = '';
    const dashboardWatchFailures = new Map();
    let dashboardWatchDesired = new Set();
    const dashboardWatchStructure = new Map();
    const adaptiveWatchers = new Map();
    const dashboardSourceHints = new Map();
    const dashboardFullScans = new Map();
    let dashboardWatchEpoch = 0;
    // The last scan decides between rest and work, so a change takes effect at the next scan.
    const fullScanIntervalMs = () => !serviceMode ? 5_000
      : dashboardWatchCoverage ? SERVICE_REST_SCAN_MS : SERVICE_SAFETY_SCAN_MS;
    const fullScanDue = () => ['codex', 'claude'].some((source) => {
      const age = now() - (dashboardFullScans.get(source)?.atMs ?? -Infinity);
      return age < 0 || age >= fullScanIntervalMs();
    });
    const dashboardSources = { codex: false, claude: false };
    const threadOpenPromises = new Map();
    let firstLoad = null;
    const finishFirstLoad = (startedAtMs) => {
      if (firstLoad) return;
      const codex = getCodexCacheStats();
      const claude = getClaudeCacheStats();
      const bytesRead = (stats) => Object.values(stats).filter((value) => value && typeof value === 'object')
        .reduce((sum, value) => sum + (Number(value.bytesRead) || 0), 0);
      firstLoad = {
        firstLoadMs: durationSince(startedAtMs),
        firstLoadDoneMs: Math.round(process.uptime() * 1000),
        // The Codex lifecycle scans count their bytes apart from the tail reads (`rolloutSignals.lifecycleBytesRead`).
        firstLoadBytes: { codex: bytesRead(codex) + (Number(codex.rolloutSignals.lifecycleBytesRead) || 0), claude: bytesRead(claude) },
        firstLoadDecompressions: codex.rolloutSignals.decompressions,
      };
    };
    const serverMetrics = {
      dashboardCacheHits: 0,
      dashboardCacheMisses: 0,
      dashboardCoalescedLoads: 0,
      dashboardLoadCount: 0,
      dashboardLoadErrors: 0,
      dashboardLastLoadMs: null,
      dashboardLastLoadedAtMs: null,
      dashboardSoftInvalidations: 0,
      dashboardHardInvalidations: 0,
      dashboardLastInvalidatedAtMs: null,
      dashboardWatchWalks: 0,
    };

    const performanceSnapshot = () => {
      const memory = process.memoryUsage();
      const dashboardCacheAgeMs = dashboardCache?.cachedAtMs ? Math.max(0, now() - dashboardCache.cachedAtMs) : null;
      const cacheTtlMs = !dashboardWatchCoverage ? scanIntervalMs(dashboardCache?.dashboard)
        : fullScanIntervalMs();

      return {
        generatedAtMs: now(),
        process: {
          pid: process.pid,
          uptimeSeconds: Math.round(process.uptime()),
          rssBytes: memory.rss,
          heapUsedBytes: memory.heapUsed,
          heapTotalBytes: memory.heapTotal,
          externalBytes: memory.external,
        },
        dashboard: {
          cacheTtlMs,
          cacheAgeMs: dashboardCacheAgeMs,
          cached: dashboardCacheAgeMs !== null && dashboardCacheAgeMs < cacheTtlMs,
          hits: serverMetrics.dashboardCacheHits,
          misses: serverMetrics.dashboardCacheMisses,
          hitRatePercent: hitRatePercent(
            serverMetrics.dashboardCacheHits,
            serverMetrics.dashboardCacheMisses,
          ),
          coalescedLoads: serverMetrics.dashboardCoalescedLoads,
          loadCount: serverMetrics.dashboardLoadCount,
          errorCount: serverMetrics.dashboardLoadErrors,
          lastLoadMs: serverMetrics.dashboardLastLoadMs,
          lastLoadedAtMs: serverMetrics.dashboardLastLoadedAtMs,
          dirty: dashboardDirty,
          watchCoverage: dashboardWatchCoverage,
          watchWalks: serverMetrics.dashboardWatchWalks,
          softInvalidations: serverMetrics.dashboardSoftInvalidations,
          hardInvalidations: serverMetrics.dashboardHardInvalidations,
          lastInvalidatedAtMs: serverMetrics.dashboardLastInvalidatedAtMs,
          firstLoadMs: firstLoad?.firstLoadMs ?? null,
          firstLoadDoneMs: firstLoad?.firstLoadDoneMs ?? null,
          firstLoadBytes: firstLoad?.firstLoadBytes ?? null,
          firstLoadDecompressions: firstLoad?.firstLoadDecompressions ?? null,
        },
        caches: {
          codex: getCodexCacheStats(),
          claude: getClaudeCacheStats(),
        },
        positions: readerPositionStats(),
      };
    };

    const loadSharedDashboard = ({ force = false } = {}) => {
      const cachedAtMs = Number(dashboardCache?.cachedAtMs || 0);
      const cacheAgeMs = now() - cachedAtMs;
      const refreshIntervalMs = scanIntervalMs(dashboardCache?.dashboard);
      const cacheTtlMs = !dashboardWatchCoverage ? refreshIntervalMs : fullScanIntervalMs();
      const clockExpired = now() >= Number(dashboardCache?.dashboard?.nextStatusCheckAtMs || Infinity);
      const busyThrottled = dashboardDirty && refreshIntervalMs === 2_000
        && now() - dashboardLastScanStartedAtMs < 2_000;
      const cacheValid = !fullScanDue() && !clockExpired && ((!dashboardDirty && cacheAgeMs < cacheTtlMs) || busyThrottled);
      if (!force && dashboardCache?.dashboard && cacheAgeMs >= 0
        && (cacheValid || now() < dashboardRetryAfterMs)) {
        serverMetrics.dashboardCacheHits += 1;
        return Promise.resolve(dashboardCache.dashboard);
      }
      if (force && dashboardLoadPromise) {
        // The scan in flight can predate the caller's change: forced callers share one scan that starts after it.
        serverMetrics.dashboardCoalescedLoads += 1;
        return dashboardForcedFollowUp ||= dashboardLoadPromise.catch(() => {}).then(() => {
          dashboardForcedFollowUp = null;
          return loadSharedDashboard({ force: true });
        });
      }

      if (!dashboardLoadPromise) {
        serverMetrics.dashboardCacheMisses += 1;
        const startedAtMs = Date.now();
        dashboardLastScanStartedAtMs = now();
        const generation = dashboardGeneration;
        const hints = [...dashboardSourceHints];
        let reason = 'status-check';
        dashboardSourceHints.clear();
        dashboardLoadPromise = Promise.resolve()
          .then(async () => {
            if (dashboardDirty) {
              await reconcileAdaptiveWatchers({ safetyWalk: true });
              // A reconcile in flight can predate the structure event that made this scan dirty.
              if (dashboardWatchStructure.size) await reconcileAdaptiveWatchers({ safetyWalk: true });
            }
            for (const [source, files] of hints) {
              for (const [filePath, index] of files) await dashboardSourceChanged(source, { filePath, index });
            }
            reason = dashboardDirty ? dashboardInvalidationReason : 'status-check';
            const scanEpoch = dashboardWatchEpoch;
            const scanAtMs = now();
            const sourceScans = {};
            for (const source of ['codex', 'claude']) {
              const previous = dashboardFullScans.get(source);
              const files = new Map(hints).get(source) || new Map();
              const age = scanAtMs - (previous?.atMs ?? -Infinity);
              const trusted = !force && dashboardWatchCoverage && previous?.epoch === scanEpoch
                && age >= 0 && age < fullScanIntervalMs() && !files.has('');
              const watched = [...adaptiveWatchers].filter(([, entry]) => entry.spec.source === source);
              // shortcut: a lost event on an inactive or new file waits for the 5 min safety scan; active source files are checked every 30 s, go back to full scans if watch events prove unreliable
              const canReuse = reuseCheck({ platform: dashboardPlatform, changed: [...files.keys()],
                directories: watched.map(([root]) => root),
                recursive: watched.filter(([, entry]) => entry.spec.recursive && !entry.spec.manualRecursive).map(([root]) => root) });
              sourceScans[source] = trusted ? { canReuse, unchanged: (root, ignore = () => false) =>
                (canReuse(root) || dashboardWatchFailures.get(root) === false)
                && ![...files].some(([file, index]) => (file === root || file.startsWith(`${root}${path.sep}`)) && !ignore(file, index)) } : null;
            }
            const dashboard = await loadDashboard({ sourceScans });
            for (const source of ['codex', 'claude']) if (!sourceScans[source]) {
              dashboardFullScans.set(source, { atMs: scanAtMs, epoch: dashboardWatchCoverage && scanEpoch === dashboardWatchEpoch ? scanEpoch : null });
            }
            return dashboard;
          })
          .then((dashboard) => {
            finishFirstLoad(startedAtMs);
            serverMetrics.dashboardLoadCount += 1;
            serverMetrics.dashboardLastLoadMs = durationSince(startedAtMs);
            serverMetrics.dashboardLastLoadedAtMs = now();
            // Only a scan that changed the list moves the revision and tells the clients, also a timer scan.
            const text = dashboardListReusable && sameList(dashboard, dashboardCache?.dashboard) ? listText(dashboardCache.dashboard) : contentText(dashboard);
            const changed = !dashboardCache || text !== listText(dashboardCache.dashboard);
            dashboardCache = {
              dashboard,
              cachedAtMs: now(),
            };
            if (changed) dashboardRevision += 1;
            listState = { dashboard, revision: dashboardRevision, text };
            dashboardListReusable = true;
            dashboardRetryAfterMs = 0;
            armStatusTimer(dashboard);
            if (generation === dashboardGeneration) dashboardDirty = false;
            if (changed) {
              serverMetrics.dashboardSoftInvalidations += 1;
              announceDashboard(reason);
            } else dashboardSources.codex = dashboardSources.claude = false;
            hasFreshList = true;
            startupList = null;
            saveLastList(dashboard);
            // A scan that starts the work brings a 5 min timer of the rest forward; the poll's own scan sets its timer itself.
            if (dashboardServiceTimer && !dashboardClosed && now() + serviceDelay(dashboard) < dashboardServiceDueAtMs) armServiceTimer(serviceDelay(dashboard));
            return dashboard;
          })
          .catch((error) => {
            finishFirstLoad(startedAtMs);
            dashboardDirty = true;
            dashboardWatchEpoch += 1;
            dashboardRetryAfterMs = now() + 5_000;
            serverMetrics.dashboardLoadErrors += 1;
            serverMetrics.dashboardLastLoadMs = durationSince(startedAtMs);
            throw error;
          })
          .finally(() => {
            dashboardLoadPromise = null;
            if (dashboardDirty && !dashboardClosed) scheduleDashboardInvalidation('file-change');
          });
      } else {
        serverMetrics.dashboardCoalescedLoads += 1;
      }
      return dashboardLoadPromise;
    };

    const sendDashboardEvent = (response, event, payload) => {
      response.write(`event: ${event}\n`);
      response.write(`data: ${JSON.stringify(payload)}\n\n`);
    };

    const broadcastDashboardEvent = (event, payload) => {
      for (const client of dashboardEventClients) {
        sendDashboardEvent(client, event, payload);
      }
    };

    let dashboardEvents = Promise.resolve();
    const announceDashboard = (reason) => {
      serverMetrics.dashboardLastInvalidatedAtMs = now();
      dashboardEventVersion += 1;
      const payload = { version: dashboardEventVersion, reason, sources: { ...dashboardSources } };
      dashboardSources.codex = false;
      dashboardSources.claude = false;
      if (!dashboardEventFields) { broadcastDashboardEvent('dashboard', payload); return; }
      dashboardEvents = dashboardEvents.then(dashboardEventFields).catch(() => ({}))
        .then((fields) => broadcastDashboardEvent('dashboard', { ...payload, ...fields }));
    };

    const invalidateDashboard = (reason = 'dashboard-change', { hard = true, dirty = true } = {}) => {
      dashboardListReusable = false;
      // A soft dirty change leaves the cached rows as they are (the next scan shows it), so their list text stays.
      const keepText = !hard && dirty && listState?.revision === dashboardRevision;
      // First, so a client that gets the event below reads the new revision.
      dashboardRevision += 1;
      if (keepText) listState.revision = dashboardRevision;
      if (dirty) dashboardDirty = true;
      // A scan in flight predates this change and must not clear the dirty mark.
      if (hard || dirty) dashboardGeneration += 1;
      if (hard) {
        dashboardWatchEpoch += 1;
        dashboardFullScans.clear();
        dashboardCache = listState = null;
        serverMetrics.dashboardHardInvalidations += 1;
      } else {
        serverMetrics.dashboardSoftInvalidations += 1;
      }
      // A service sends a soft dirty change after its follow-up scan, only when the list changed.
      if (!serviceMode || hard || !dirty) announceDashboard(reason);
      // No file event follows a peer change: the service gets the follow-up scan of a source event, also with no reader.
      if (serviceMode && dirty && !hard && !dashboardClosed) scheduleDashboardInvalidation(reason);
    };

    const scheduleDashboardInvalidation = (reason = 'dashboard-change') => {
      dashboardDirty = true;
      dashboardInvalidationReason = reason;
      if (dashboardInvalidationTimer) return;

      const busy = scanIntervalMs(dashboardCache?.dashboard) === 2_000;
      const delayMs = Math.max(dashboardWatchDebounceMs, dashboardRetryAfterMs - now(),
        busy ? 2_000 - (now() - dashboardLastScanStartedAtMs) : 0);
      dashboardInvalidationTimer = dashboardSetTimeout(() => {
        dashboardInvalidationTimer = null;
        if (dashboardClosed) return;
        if (dashboardLoadPromise) return;
        // One shared follow-up scan covers the burst before clients read the snapshot.
        // The scan sends the event itself, only when the list changed. A read that already scanned leaves no dirty mark.
        if (dashboardCache && dashboardDirty && (dashboardEventClients.size || serviceMode)) {
          loadSharedDashboard().catch(() => {
            if (!dashboardClosed) invalidateDashboard('source-unavailable', { hard: false });
          });
        } else if (!dashboardCache || dashboardDirty) invalidateDashboard(dashboardInvalidationReason, { hard: false, dirty: false });
      }, Math.max(0, delayMs));
      dashboardInvalidationTimer.unref?.();
    };

    const sourceChanged = (spec, event, rawFilename, targetPath = spec.path) => {
      if (dashboardClosed) return;
      const filename = rawFilename == null ? '' : String(rawFilename);
      if (spec.acceptEvent && !spec.acceptEvent(filename, event)) return;
      const filePath = filename ? path.resolve(targetPath, filename) : '';
      if (filename && (path.isAbsolute(filename) || path.relative(targetPath, filePath).startsWith('..'))) return;
      dashboardGeneration += 1;
      if (['codex', 'claude'].includes(spec.source)) {
        dashboardSources[spec.source] = true;
        let files = dashboardSourceHints.get(spec.source);
        if (!files) dashboardSourceHints.set(spec.source, files = new Map());
        if (!files.has('')) {
          // A large burst needs one provider index check, with no unbounded filename queue.
          if (!filePath || files.size >= 128) { files.clear(); files.set('', true); }
          else files.set(filePath, files.get(filePath) || event === 'rename');
        }
      }
      if (!spec.source) dashboardWatchEpoch += 1;
      scheduleDashboardInvalidation('file-change');
    };

    const structureChanged = (spec, event, rawFilename, targetPath) => {
      if (dashboardClosed || event !== 'rename' || rawFilename == null) return;
      const filePath = path.join(targetPath, String(rawFilename));
      // A removed or replaced watch root reports its own name; only a full walk can follow it, and a dirty scan starts that walk.
      if (targetPath === spec.path && String(rawFilename) === path.basename(targetPath)) {
        dashboardWatchWalkedAtMs = -Infinity;
        scheduleDashboardInvalidation('file-change');
      }
      if (!spec.manualRecursive || path.dirname(filePath) !== targetPath || dashboardWatchWalkedAtMs === -Infinity) return;
      // A large burst needs one full walk, with no unbounded structure queue.
      if (dashboardWatchStructure.size >= 64) { dashboardWatchStructure.clear(); dashboardWatchWalkedAtMs = -Infinity; }
      else dashboardWatchStructure.set(filePath, spec);
    };

    const attach = async (targetPath, spec, recursive) => {
      if (dashboardClosed) return false;
      const info = await stat(targetPath);
      if (dashboardClosed) return false;
      dashboardWatchDesired.add(targetPath);
      const signature = `${info.dev}:${info.ino}`;
      const previous = adaptiveWatchers.get(targetPath);
      if (previous?.signature === signature && previous?.spec?.source === spec.source) return true;
      if (previous) dashboardWatchEpoch += 1;
      previous?.watcher.close?.();
      adaptiveWatchers.delete(targetPath);
      const watcher = watchDashboardPath(targetPath, { recursive }, (event, filename) => {
        if (adaptiveWatchers.get(targetPath)?.watcher !== watcher) return;
        // The spec filter can drop a directory event, so structure work comes first.
        structureChanged(spec, event, filename, targetPath);
        sourceChanged(spec, event, filename, targetPath);
      });
      adaptiveWatchers.set(targetPath, { watcher, signature, spec });
      watcher.on?.('error', () => {
        if (adaptiveWatchers.get(targetPath)?.watcher !== watcher) return;
        watcher.close?.();
        adaptiveWatchers.delete(targetPath);
        dashboardWatchFailures.set(spec.path, true);
        dashboardWatchCoverage = false;
        dashboardWatchEpoch += 1;
        armWatchRetry();
        sourceChanged(spec, 'rename', null);
      });
      return true;
    };
    const attachDirectories = async (targetPath, spec) => {
      await attach(targetPath, spec, false);
      const entries = await readdir(targetPath, { withFileTypes: true });
      for (const entry of entries) if (entry.isDirectory()) await attachDirectories(path.join(targetPath, entry.name), spec);
    };

    // Returns false when only a full walk can restore coverage.
    const applyWatchStructure = async () => {
      try {
        for (const [targetPath, spec] of dashboardWatchStructure) {
          dashboardWatchStructure.delete(targetPath);
          const info = await stat(targetPath).catch((error) => {
            if (!['ENOENT', 'ENOTDIR'].includes(error.code)) throw error;
          });
          if (dashboardClosed) return true;
          if (info?.isDirectory()) await attachDirectories(targetPath, spec);
          else for (const [watchedPath, entry] of adaptiveWatchers) {
            if (watchedPath !== targetPath && !watchedPath.startsWith(`${targetPath}${path.sep}`)) continue;
            entry.watcher.close?.();
            adaptiveWatchers.delete(watchedPath);
          }
        }
        return dashboardWatchWalkedAtMs !== -Infinity;
      } catch { return false; }
    };

    const reconcileAdaptiveWatchers = ({ safetyWalk }) => {
      if (dashboardWatchReconcilePromise || dashboardClosed) return dashboardWatchReconcilePromise;
      dashboardWatchReconcilePromise = (async () => {
        const watchPaths = await getWatchPaths();
        const walkedPaths = JSON.stringify(watchPaths.map((entry) => typeof entry === 'string' ? [entry]
          : [entry?.path, entry?.source, entry?.recursive, entry?.optional]));
        if (dashboardWatchWalkedPaths && walkedPaths !== dashboardWatchWalkedPaths) dashboardWatchEpoch += 1;
        const walkAgeMs = now() - dashboardWatchWalkedAtMs;
        // The directory set almost never changes: events keep it current, and a full walk before a dirty scan is the 300 s safety net.
        const reuse = (dashboardWatchCoverage || dashboardWatchFailures.size > 0)
          && walkedPaths === dashboardWatchWalkedPaths && walkAgeMs >= 0 && (!safetyWalk || walkAgeMs < 300_000)
          && await applyWatchStructure();
        if (reuse && !dashboardWatchFailures.size) return;
        if (dashboardClosed) return;
        if (!reuse) {
          serverMetrics.dashboardWatchWalks += 1;
          dashboardWatchWalkedAtMs = now();
          dashboardWatchWalkedPaths = walkedPaths;
          dashboardWatchStructure.clear();
          dashboardWatchFailures.clear();
        }
        const failedPaths = new Set(dashboardWatchFailures.keys());
        const desired = dashboardWatchDesired = new Set(reuse ? [...adaptiveWatchers]
          .filter(([, entry]) => !failedPaths.has(entry.spec.path)).map(([targetPath]) => targetPath) : []);
        let recovered = false;
        for (const entry of watchPaths) {
          const spec = typeof entry === 'string' ? { path: entry } : entry;
          if (!spec?.path || (reuse && !failedPaths.has(spec.path))) continue;
          dashboardWatchFailures.delete(spec.path);
          // Linux recursive watches cost one inotify watch per file; directory watches still report file appends.
          if (spec.recursive && (dashboardPlatform === 'linux' || adaptiveWatchers.get(spec.path)?.spec?.manualRecursive)) spec.manualRecursive = true;
          try {
            if (spec.recursive && spec.manualRecursive) await attachDirectories(spec.path, spec);
            else {
              try { await attach(spec.path, spec, Boolean(spec.recursive)); }
              catch (error) {
                if (!spec.recursive || !['ERR_FEATURE_UNAVAILABLE_ON_PLATFORM', 'ERR_FEATURE_UNAVAILABLE', 'ERR_INVALID_ARG_VALUE'].includes(error.code)) throw error;
                spec.manualRecursive = true;
                await attachDirectories(spec.path, spec);
              }
            }
            // A new optional root had no events before its watch, so the next scan is full.
            if (reuse && failedPaths.has(spec.path)) dashboardWatchEpoch += 1;
            recovered = true;
          } catch (error) {
            dashboardWatchFailures.set(spec.path, !(spec.optional && error.code === 'ENOENT'));
          }
        }
        for (const [targetPath, entry] of adaptiveWatchers) {
          if (!desired.has(targetPath) || dashboardClosed) { entry.watcher.close?.(); adaptiveWatchers.delete(targetPath); }
        }
        if (reuse && recovered) serverMetrics.dashboardWatchWalks += 1;
        dashboardWatchCoverage = !dashboardClosed && Boolean(watchPaths.length)
          && ![...dashboardWatchFailures.values()].some(Boolean);
        if (!dashboardWatchCoverage) dashboardWatchEpoch += 1;
      })().catch((error) => { dashboardWatchCoverage = false; dashboardWatchEpoch += 1; throw error; })
        .finally(() => { dashboardWatchReconcilePromise = null; armWatchRetry(); });
      return dashboardWatchReconcilePromise;
    };

    // Real failures retry in 5 s, missing optional roots in 60 s; full coverage needs no timer.
    const armWatchRetry = () => {
      const failures = [...dashboardWatchFailures.values()];
      const delayMs = !dashboardWatchCoverage || failures.some(Boolean) ? 5_000 : failures.length ? 60_000 : 0;
      const dueMs = now() + delayMs;
      if (dashboardWatchRetryTimer && delayMs && !dashboardClosed && dashboardWatchRetryDueMs <= dueMs) return;
      if (dashboardWatchRetryTimer) dashboardClearTimeout(dashboardWatchRetryTimer);
      dashboardWatchRetryTimer = null;
      if (!delayMs || dashboardClosed) return;
      dashboardWatchRetryDueMs = dueMs;
      dashboardWatchRetryTimer = dashboardSetTimeout(retryAdaptiveWatchers, delayMs);
      dashboardWatchRetryTimer.unref?.();
    };

    const retryAdaptiveWatchers = async () => {
      dashboardWatchRetryTimer = null;
      try { await reconcileAdaptiveWatchers({ safetyWalk: false }); } catch {}
    };

    const armStatusTimer = (dashboard) => {
      const active = serviceMode && dashboard.threads?.some((row) => !row.remote && !row.archived && ['working', 'waiting'].includes(row.state));
      if (!active) {
        if (dashboardStatusTimer) dashboardClearTimeout(dashboardStatusTimer);
        dashboardStatusTimer = null;
        return;
      }
      if (dashboardStatusTimer || dashboardClosed) return;
      dashboardStatusTimer = dashboardSetTimeout(async () => {
        dashboardStatusTimer = null;
        if (dashboardClosed) return;
        try {
          const hints = await dashboardCache?.dashboard.checkSourceStatus?.() || [];
          for (const { source, filePath, index } of hints) {
            let files = dashboardSourceHints.get(source);
            if (!files) dashboardSourceHints.set(source, files = new Map());
            files.set(filePath, index);
            dashboardSources[source] = true;
          }
          if (hints.length) {
            dashboardDirty = true;
            dashboardGeneration += 1;
            await loadSharedDashboard();
          }
        } catch {
          invalidateDashboard('source-unavailable', { hard: false });
        }
        armStatusTimer(dashboardCache?.dashboard || {});
      }, SERVICE_SAFETY_SCAN_MS);
      dashboardStatusTimer.unref?.();
    };

    const serviceDelay = (dashboard) => !dashboardWatchCoverage ? scanIntervalMs(dashboard)
      : Math.max(0, dashboardRetryAfterMs - now(), Math.min(...[...dashboardFullScans.values()].map((scan) => scan.atMs + fullScanIntervalMs() - now()),
        Math.max(2_000, Number(dashboard.nextStatusCheckAtMs || Infinity) - now())));
    const armServiceTimer = (delay) => {
      if (dashboardServiceTimer) dashboardClearTimeout(dashboardServiceTimer);
      dashboardServiceDueAtMs = now() + delay;
      dashboardServiceTimer = dashboardSetTimeout(pollServiceDashboard, delay);
      dashboardServiceTimer.unref?.();
    };
    const pollServiceDashboard = async () => {
      if (dashboardClosed) return;
      dashboardServiceTimer = null;
      let delay = 5_000;
      try { delay = serviceDelay(await loadSharedDashboard()); } catch {}
      if (dashboardClosed) return;
      armServiceTimer(delay);
    };

    // The `asb-raise` event of one successful open (brief OR item 1): at most one per 2 s for the same target, so a second open of
    // the same row never drops a different target. A target stays in memory only for its 2 s; nothing is logged or written.
    const raiseLimit = new Map();
    const RAISE_GAP_MS = 2000;
    const raiseEvent = (raise, nowAtMs = now()) => {
      const window = raise.window;
      const key = raise.app !== undefined ? `app:${raise.app}`
        : `window:${window.pid}:${typeof window.title === 'string' ? window.title : ''}`;
      const last = raiseLimit.get(key);
      // The map holds a key only for 2 s, so a reused target after 60 s is not held back by an old time.
      if (last !== undefined && nowAtMs >= last && nowAtMs - last < RAISE_GAP_MS) return false;
      raiseLimit.set(key, nowAtMs);
      // A raise limit holds only the targets of the last 2 s.
      for (const [other, atMs] of raiseLimit) if (atMs < nowAtMs - RAISE_GAP_MS) raiseLimit.delete(other);
      broadcastDashboardEvent('asb-raise', raise);
      return true;
    };

    const dashboardForRequest = async (options = {}) => {
      const dashboard = await loadSharedDashboard(options);
      const result = {
        ...dashboard,
        summary: { ...(dashboard.summary || {}) },
      };
      for (const symbol of Object.getOwnPropertySymbols(dashboard)) Object.defineProperty(result, symbol, Object.getOwnPropertyDescriptor(dashboard, symbol));
      return result;
    };

    // A second open of the same row while the first runs shares its promise: its token is dropped (one token for one spawn).
    const openThreadOnce = (thread, activationToken) => {
      const threadKey = `${thread.provider || 'codex'}:${thread.id || thread.externalId || ''}`;
      if (!threadOpenPromises.has(threadKey)) {
        threadOpenPromises.set(
          threadKey,
          Promise.resolve()
            .then(() => openThread(thread, activationToken))
            .finally(() => {
              threadOpenPromises.delete(threadKey);
            }),
        );
      }

      return threadOpenPromises.get(threadKey);
    };

    Object.assign(this, {
      dashboardForRequest, loadSharedDashboard, invalidateDashboard, performanceSnapshot, openThreadOnce, raiseEvent,
      cachedDashboard: () => dashboardCache?.dashboard,
      // The startup list is separate from the fresh cache and never comes back after the first successful scan.
      staleList: async () => {
        if (hasFreshList || !savedStartup) return null;
        await savedStartup;
        if (!startupList || hasFreshList || dashboardClosed) return null;
        if (!dashboardLoadPromise) loadSharedDashboard().catch(() => {});
        return startupList;
      },
      listText,
      revision: () => dashboardRevision,
      broadcastEvent: (event, payload) => broadcastDashboardEvent(event, payload),
      raiseEvent,
      serveEvents: (request, response, connected = {}) => {
        response.writeHead(200, {
          'content-type': 'text/event-stream; charset=utf-8',
          'cache-control': 'no-cache, no-transform',
          connection: 'keep-alive',
        });
        response.write('\n');
        dashboardEventClients.add(response);
        sendDashboardEvent(response, 'connected', {
          version: dashboardEventVersion, reason: 'connected', sources: { codex: false, claude: false }, listEvents: serviceMode, ...connected,
        });
        request.on('close', () => {
          dashboardEventClients.delete(response);
        });
      },
      attach: (server) => {
        if (savedListPath) server.once('listening', () => { savedStartup = loadLastList().catch(() => {}); });
        if (serviceMode) server.once('listening', pollServiceDashboard);
        if (typeof dashboardWatchPaths === 'function' || dashboardWatchPaths?.length) server.once('listening', retryAdaptiveWatchers);

        const closeDashboardResources = () => {
          dashboardClosed = true;
          if (dashboardInvalidationTimer) dashboardClearTimeout(dashboardInvalidationTimer);
          if (dashboardWatchRetryTimer) dashboardClearTimeout(dashboardWatchRetryTimer);
          if (dashboardServiceTimer) dashboardClearTimeout(dashboardServiceTimer);
          if (dashboardStatusTimer) dashboardClearTimeout(dashboardStatusTimer);
          for (const entry of adaptiveWatchers.values()) entry.watcher.close?.();
          adaptiveWatchers.clear();
          for (const client of dashboardEventClients) client.end();
          dashboardEventClients.clear();
        };
        server.once('close', closeDashboardResources);
        const close = server.close.bind(server);
        server.close = (...args) => { closeDashboardResources(); return close(...args); };
      },
    });
  }
}
