// Phone voice settings, recording and rate limits, and loopback requests. ASB keeps no audio or transcript.
import { randomBytes } from 'node:crypto';
import { promises as fs } from 'node:fs';
import http from 'node:http';
import path from 'node:path';
import { CLEANUP_PROMPT } from './voice-cleanup-prompt.mjs';

export const MAX_AUDIO_BYTES = 5 * 1024 * 1024;
export const UPLOAD_TIMEOUT_MS = 60_000;
export const UPSTREAM_TIMEOUT_MS = 60_000;
export const CLEANUP_TIMEOUT_MS = 20_000;
export const VOICE_PROXY_TIMEOUT_MS = 90_000;
export const REPLY_LIMIT_BYTES = 64 * 1024;
export const RATE_LIMIT = 6;
export const RATE_WINDOW_MS = 60_000;
export const RATE_MAP_LIMIT = 256;
export const REPLY_POINTS = 4000;

export const URL_ERROR = 'Use a loopback address: http://127.0.0.1:<port>/<path> or http://[::1]:<port>/<path>.';
export const KEY_ERROR = 'Use 1 to 512 printable ASCII characters for the key.';
export const CLEANUP_URL_ERROR = 'Use a loopback address for voice cleanup: http://127.0.0.1:<port>/<path> or http://[::1]:<port>/<path>.';
export const CLEANUP_MODEL_ERROR = 'Use 1 to 200 printable ASCII characters for the voice cleanup model.';
export const TOO_LONG = 'The recording is too long.';
export const INVALID = 'Invalid recording.';
export const UPLOAD_SLOW = 'The upload took too long.';
export const BUSY = 'Voice input is busy. Try again in a minute.';
export const CANNOT = 'Cannot turn the recording into text.';
export const TOO_MANY = 'Too many recordings. Try again in a minute.';
export const IN_FLIGHT = 'A recording is being transcribed.';

// The accepted recording types and the STT file name of each one.
export const VOICE_TYPES = { 'audio/mp4': 'voice.m4a', 'audio/ogg': 'voice.ogg' };
// The settings file, a sibling of phone.json; it is never a key of phone.json (an older ASB moves an unknown key to .bad).
export const voicePathNextTo = (phoneSettingsPath) => path.join(path.dirname(phoneSettingsPath), 'phone-voice.json');

// Exactly http://127.0.0.1:<port>/<path> or http://[::1]:<port>/<path>: literal addresses (a hosts file can point localhost away
// from loopback), port 1 to 65535, a non-empty printable ASCII path, no user info, no query, no fragment, and no backslash (URL
// parsing would turn it into a slash).
const VOICE_URL = /^http:\/\/(127\.0\.0\.1|\[::1\]):([1-9][0-9]{0,4})(\/[^?#\\]*)$/;
const VOICE_PATH = /^\/[\x21-\x7e]+$/;
export function parseVoiceUrl(value) {
  if (typeof value !== 'string' || value.length > 2048) return '';
  const match = VOICE_URL.exec(value);
  return match && Number(match[2]) <= 65535 && VOICE_PATH.test(match[3]) ? value : '';
}

export const validVoiceKey = (value) => typeof value === 'string' && /^[\x20-\x7e]{1,512}$/.test(value);

// The reply text: control characters removed except newline and tab, trimmed, cut to 4000 code points.
const transcriptText = (value) => String(value).replace(/[\x00-\x08\x0b\x0c\x0e-\x1f\x7f-\x9f]/g, '').trim();
export function cleanTranscript(value) {
  const text = transcriptText(value);
  const points = [...text];
  return points.length > REPLY_POINTS ? points.slice(0, REPLY_POINTS).join('') : text;
}

const validCleanupModel = (value) => typeof value === 'string' && /^[\x20-\x7e]{1,200}$/.test(value);
const cleanupFields = ['cleanupUrl', 'cleanupModel', 'cleanupKey'];
const emptyStt = { url: '', key: '' };
const emptyCleanup = { cleanupUrl: '', cleanupModel: '', cleanupKey: '' };

const reject = (statusCode, message) => Object.assign(new Error(message), { statusCode });

// The recording body of one route. The type and the declared length are checked before any read; the read counts too, so a missing
// or false length cannot pass. A slow upload ends at uploadMs.
export async function readTranscribeBody(request, { uploadMs = UPLOAD_TIMEOUT_MS } = {}) {
  const type = request.headers['content-type'];
  if (typeof type !== 'string' || !Object.hasOwn(VOICE_TYPES, type)) throw reject(400, INVALID);
  const length = request.headers['content-length'];
  if (length !== undefined && !(Number(length) <= MAX_AUDIO_BYTES)) throw reject(413, TOO_LONG);
  const chunks = [];
  let size = 0;
  await new Promise((resolve, fail) => {
    let done = false;
    const stop = (error) => { if (done) return; done = true; clearTimeout(timer); fail(error); };
    const timer = setTimeout(() => stop(reject(408, UPLOAD_SLOW)), uploadMs);
    timer.unref?.();
    request.on('data', (chunk) => {
      if (done) return;
      size += chunk.length;
      if (size > MAX_AUDIO_BYTES) stop(reject(413, TOO_LONG));
      else chunks.push(chunk);
    });
    request.on('end', () => {
      if (done) return;
      done = true;
      clearTimeout(timer);
      resolve();
    });
    request.on('error', () => stop(reject(400, INVALID)));
    request.on('aborted', () => stop(reject(400, INVALID)));
    request.on('close', () => { if (!done) stop(reject(400, INVALID)); });
  });
  if (!size) throw reject(400, INVALID);
  return { type, audio: Buffer.concat(chunks) };
}

// No redirect, keep-alive, or upstream error details. The deadline and size cap cover the entire reply.
function postVoice({ url, key, contentType, body, timeoutMs }) {
  const target = new URL(url);
  const headers = { 'content-type': contentType, 'content-length': String(body.length) };
  if (key) headers.authorization = `Bearer ${key}`;
  return new Promise((resolve) => {
    let settled = false;
    let timer;
    const settle = (value) => { if (settled) return; settled = true; clearTimeout(timer); resolve(value); };
    const failed = () => settle({});
    const request = http.request({ hostname: target.hostname.replace(/^\[|\]$/g, ''), port: Number(target.port), path: target.pathname,
      method: 'POST', headers, agent: false }, (reply) => {
      reply.on('error', failed);
      if (reply.statusCode !== 200) { settle({ status: reply.statusCode }); reply.destroy(); return; }
      const chunks = [];
      let size = 0;
      reply.on('data', (chunk) => {
        size += chunk.length;
        if (size > REPLY_LIMIT_BYTES) { reply.destroy(); failed(); return; }
        chunks.push(chunk);
      });
      reply.on('end', () => {
        try { settle({ status: 200, value: JSON.parse(Buffer.concat(chunks).toString('utf8')) }); }
        catch { failed(); }
      });
    });
    timer = setTimeout(() => { request.destroy(); failed(); }, timeoutMs);
    timer.unref?.();
    request.on('error', failed);
    request.end(body);
  });
}

async function callStt({ url, key, contentType, audio, timeoutMs }) {
  const boundary = `asbvoice${randomBytes(16).toString('hex')}`;
  const head = Buffer.from(`--${boundary}\r\nContent-Disposition: form-data; name="file"; filename="${VOICE_TYPES[contentType]}"\r\n`
    + `Content-Type: ${contentType}\r\n\r\n`);
  const tail = Buffer.from(`\r\n--${boundary}\r\nContent-Disposition: form-data; name="model"\r\n\r\nauto\r\n`
    + `--${boundary}\r\nContent-Disposition: form-data; name="response_format"\r\n\r\njson\r\n--${boundary}--\r\n`);
  const { status, value } = await postVoice({ url, key, contentType: `multipart/form-data; boundary=${boundary}`,
    body: Buffer.concat([head, audio, tail]), timeoutMs });
  if (status === 503) return { status: 503, body: { error: BUSY } };
  if (typeof value?.text !== 'string') return { status: 502, body: { error: CANNOT } };
  return { status: 200, body: { text: cleanTranscript(value.text), cleaned: false } };
}

async function callCleanup({ cleanupUrl, cleanupKey, cleanupModel }, text, timeoutMs) {
  const body = Buffer.from(JSON.stringify({ model: cleanupModel, messages: [
    { role: 'system', content: CLEANUP_PROMPT },
    { role: 'user', content: `<transcript>\n${text}\n</transcript>\n\nOutput only the cleaned transcript.` },
  ], temperature: 0, stream: false }));
  const { value } = await postVoice({ url: cleanupUrl, key: cleanupKey, contentType: 'application/json', body, timeoutMs });
  const content = value?.choices?.[0]?.message?.content;
  if (typeof content !== 'string') return null;
  const trimmed = content.trim();
  const result = transcriptText(/^<transcript>([\s\S]*)<\/transcript>$/.exec(trimmed)?.[1] ?? trimmed);
  if (!result) return null;
  const key = cleanupKey.trim();
  if ((key && result.includes(key)) || [...result].length > Math.min(REPLY_POINTS, 2 * [...text].length)) return null;
  return result;
}

export function createPhoneVoice({ settingsPath, now = Date.now, uploadMs = UPLOAD_TIMEOUT_MS, upstreamMs = UPSTREAM_TIMEOUT_MS,
  cleanupMs = CLEANUP_TIMEOUT_MS } = {}) {
  if (typeof settingsPath !== 'string' || !settingsPath) throw new Error('A voice settings path is needed.');
  const cleanupPath = path.join(path.dirname(settingsPath), 'phone-voice-cleanup.json');
  let settings = emptyStt;
  let cleanup = emptyCleanup;
  let loading;
  const rate = new Map();
  const inFlight = new Set();
  const status = async () => {
    await load();
    const { url, key } = settings;
    const { cleanupUrl, cleanupKey, cleanupModel } = cleanup;
    return { url, hasKey: key !== '', cleanupUrl, hasCleanupKey: cleanupKey !== '', cleanupModel };
  };

  const validFile = (value) => value?.schema === 1
    && ['schema,sttUrl', 'schema,sttKey,sttUrl'].includes(Object.keys(value).sort().join(','))
    && parseVoiceUrl(value.sttUrl) !== ''
    && (value.sttKey === undefined || validVoiceKey(value.sttKey));
  const validCleanupFile = (value) => value?.schema === 1
    && Object.keys(value).every((key) => key === 'schema' || cleanupFields.includes(key))
    && (value.cleanupUrl === undefined || (parseVoiceUrl(value.cleanupUrl) !== '' && value.cleanupModel !== undefined))
    && (value.cleanupKey === undefined || validVoiceKey(value.cleanupKey))
    && (value.cleanupModel === undefined || validCleanupModel(value.cleanupModel));

  async function readSettings() {
    let value;
    try { value = JSON.parse(await fs.readFile(settingsPath, 'utf8')); } catch { return; }
    if (!validFile(value)) return;
    settings = { url: value.sttUrl, key: value.sttKey ?? '' };
    // Invalid cleanup settings turn off cleanup, not transcription.
    try { value = JSON.parse(await fs.readFile(cleanupPath, 'utf8')); } catch { return; }
    if (validCleanupFile(value)) cleanup = { cleanupUrl: value.cleanupUrl ?? '', cleanupKey: value.cleanupKey ?? '',
      cleanupModel: value.cleanupModel ?? '' };
  }
  const load = () => loading ??= readSettings();

  async function saveFile(file, value) {
    const temporary = `${file}.tmp`;
    await fs.rm(temporary, { force: true });
    const dir = path.dirname(file);
    await fs.mkdir(dir, { recursive: true, mode: 0o700 });
    if (file === cleanupPath && process.platform !== 'win32') await fs.chmod(dir, 0o700);
    try {
      await fs.writeFile(temporary, JSON.stringify(value, null, 2) + '\n', { flag: 'wx', mode: 0o600 });
      await fs.rename(temporary, file);
    } finally { await fs.rm(temporary, { force: true }); }
  }

  // Keep the device in flight through both upstream calls.
  async function receive({ deviceId, contentType, audio }) {
    await load();
    const atMs = now();
    const times = (rate.get(deviceId) ?? []).filter((at) => at > atMs - RATE_WINDOW_MS);
    rate.set(deviceId, times);
    while (rate.size > RATE_MAP_LIMIT) rate.delete(rate.keys().next().value);
    if (times.length >= RATE_LIMIT) return { status: 429, body: { error: TOO_MANY } };
    if (inFlight.has(deviceId)) return { status: 409, body: { error: IN_FLIGHT } };
    inFlight.add(deviceId);
    times.push(atMs);
    try {
      const start = performance.now();
      const current = cleanup;
      const raw = await callStt({ ...settings, contentType, audio, timeoutMs: upstreamMs });
      if (!current.cleanupUrl || current !== cleanup || !raw.body.text) return raw;
      // After upload: STT 60 s + cleanup 20 s < proxy 90 s < phone 100 s; reserve at least 1 s for the raw reply.
      const remaining = Math.floor(VOICE_PROXY_TIMEOUT_MS - 1000 - (performance.now() - start));
      if (remaining <= 0) return raw;
      const text = await callCleanup(current, raw.body.text, Math.min(cleanupMs, remaining)).catch(() => null);
      return text === null ? raw : { status: 200, body: { text, cleaned: true } };
    } finally { inFlight.delete(deviceId); }
  }

  return {
    load,
    status,
    // The route exists only while the URL is set (the engine adds the message switch).
    available: () => settings.url !== '',
    // The body rules of both routes; the gateway and the loopback twin read their own request with it.
    readBody: (request) => readTranscribeBody(request, { uploadMs }),
    // An empty STT URL removes the file. Omitted optional values stay; empty strings remove them.
    async update(value) {
      await load();
      const body = value;
      if (body === null || typeof body !== 'object' || Array.isArray(body) || typeof body.url !== 'string'
        || ['key', ...cleanupFields].some((name) => body[name] !== undefined && typeof body[name] !== 'string')) {
        throw reject(400, 'Invalid phone action.');
      }
      const url = body.url === '' ? '' : parseVoiceUrl(body.url);
      if (!url && body.url !== '') throw reject(400, URL_ERROR);
      const key = body.key === undefined ? settings.key : body.key;
      if (key !== '' && !validVoiceKey(key)) throw reject(400, KEY_ERROR);
      if (!url) {
        if (cleanupFields.some((name) => body[name])) throw reject(400, 'Set a voice input URL before you set voice cleanup.');
        await fs.rm(cleanupPath, { force: true });
        cleanup = emptyCleanup;
        await fs.rm(settingsPath, { force: true });
        settings = emptyStt;
        return status();
      }
      const inputCleanupUrl = body.cleanupUrl ?? cleanup.cleanupUrl;
      const cleanupUrl = parseVoiceUrl(inputCleanupUrl);
      const cleanupKey = body.cleanupKey ?? cleanup.cleanupKey;
      const cleanupModel = body.cleanupModel ?? cleanup.cleanupModel;
      if (inputCleanupUrl && !cleanupUrl) throw reject(400, CLEANUP_URL_ERROR);
      if ((cleanupUrl || cleanupModel) && !validCleanupModel(cleanupModel)) throw reject(400, CLEANUP_MODEL_ERROR);
      if (cleanupKey && !validVoiceKey(cleanupKey)) throw reject(400, KEY_ERROR);
      if (url !== settings.url || key !== settings.key) {
        await saveFile(settingsPath, { schema: 1, sttUrl: url, ...(key ? { sttKey: key } : {}) });
        settings = { url, key };
      }
      if (cleanupFields.some((name) => body[name] !== undefined)) {
        const next = { cleanupUrl, cleanupKey, cleanupModel };
        const fields = cleanupFields.filter((name) => next[name]);
        if (fields.length) await saveFile(cleanupPath, { schema: 1, ...Object.fromEntries(fields.map((name) => [name, next[name]])) });
        else await fs.rm(cleanupPath, { force: true });
        cleanup = next;
      }
      return status();
    },
    receive,
  };
}
