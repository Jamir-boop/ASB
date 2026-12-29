// Makes http-certificates.json: what a client of Node.js does with certificates that no usual program makes.
// Use: node make-http-certificates.mjs > http-certificates.json
// Each server listens on a free port of 127.0.0.1. The certificates are made up, and new at each run.
import { execFile } from 'node:child_process';
import { constants, createCipheriv, createDecipheriv, createHash, createHmac, createPublicKey, diffieHellman, generateKeyPairSync, randomBytes, sign, X509Certificate } from 'node:crypto';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import https from 'node:https';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { promisify } from 'node:util';

// --- A TLS server that sends each certificate as it is: a server of Node.js loads only those that OpenSSL can read ---
const u16 = (n) => Buffer.from([n >> 8, n & 255]);
const u24 = (n) => Buffer.from([n >> 16, (n >> 8) & 255, n & 255]);
const cat = (...parts) => Buffer.concat(parts.map((part) => Buffer.isBuffer(part) ? part : Buffer.from(part)));
const message = (type, ...body) => { const all = cat(...body); return cat([type], u24(all.length), all); };
const hash = (...parts) => createHash('sha256').update(cat(...parts)).digest();
const hmac = (key, ...parts) => createHmac('sha256', key).update(cat(...parts)).digest();
const PREFIX = Buffer.from('302a300506032b656e032100', 'hex');
const expandLabel = (secret, label, context, length) => {
  const info = cat(u16(length), [label.length + 6], `tls13 ${label}`, [context.length], context);
  return hmac(secret, info, [1]).subarray(0, length);
};
const prf = (secret, label, seed, length) => {
  const all = cat(label, seed);
  let [a, out] = [all, Buffer.alloc(0)];
  while (out.length < length) { a = hmac(secret, a); out = cat(out, hmac(secret, a, all)); }
  return out.subarray(0, length);
};
// `ecdsa_secp256r1_sha256`, `ecdsa_secp384r1_sha384`, `ed25519`, and `rsa_pss_rsae_sha256`.
const signed = (key, data) => {
  const { asymmetricKeyType: type, asymmetricKeyDetails: details } = key;
  if (type === 'ec') return details.namedCurve === 'secp384r1' ? [0x0503, sign('sha384', data, key)] : [0x0403, sign('sha256', data, key)];
  if (type === 'ed25519') return [0x0807, sign(null, data, key)];
  return [0x0804, sign('sha256', data, { key, padding: constants.RSA_PKCS1_PSS_PADDING, saltLength: 32 })];
};

// Listens on a free port, and answers each request with 200 and `ok`.
function rawTlsServer({ chain, key, version }) {
  const server = net.createServer((socket) => {
    socket.on('error', () => {});
    let input = Buffer.alloc(0);
    let handshake = Buffer.alloc(0);
    const seen = [];
    let state = 'hello';
    let [readKey, writeKey] = [null, null];
    let finish = () => {};
    const record = (type, body) => {
      for (let at = 0; at < body.length || at === 0; at += 16_000) {
        const part = body.subarray(at, at + 16_000);
        socket.write(writeKey ? writeKey(type, part) : cat([type, 3, 3], u16(part.length), part));
      }
    };
    const say = (...messages) => { for (const item of messages) seen.push(item); record(22, cat(...messages)); };
    const pair = generateKeyPairSync('x25519');
    const own = pair.publicKey.export({ type: 'spki', format: 'der' }).subarray(-32);
    const shared = (peer) => diffieHellman({ privateKey: pair.privateKey, publicKey: createPublicKey({ key: cat(PREFIX, peer), format: 'der', type: 'spki' }) });
    const nonce = (iv, count) => { const copy = Buffer.from(iv); copy.writeUInt32BE((copy.readUInt32BE(8) ^ count) >>> 0, 8); return copy; };
    const codec13 = (secret, isWriter) => {
      const [aesKey, iv] = [expandLabel(secret, 'key', '', 16), expandLabel(secret, 'iv', '', 12)];
      let count = 0;
      return isWriter ? (type, body) => {
        const head = cat([23, 3, 3], u16(body.length + 17));
        const cipher = createCipheriv('aes-128-gcm', aesKey, nonce(iv, count++)).setAAD(head);
        return cat(head, cipher.update(cat(body, [type])), cipher.final(), cipher.getAuthTag());
      } : (type, body, head) => {
        if (type === 20) return null;
        const cipher = createDecipheriv('aes-128-gcm', aesKey, nonce(iv, count++)).setAAD(head).setAuthTag(body.subarray(-16));
        const text = cat(cipher.update(body.subarray(0, -16)), cipher.final());
        return [text.at(-1), text.subarray(0, -1)];
      };
    };
    const codec12 = (aesKey, salt, isWriter) => {
      let count = 0;
      const sequence = () => { const bytes = Buffer.alloc(8); bytes.writeUInt32BE(count++, 4); return bytes; };
      return isWriter ? (type, body) => {
        const number = sequence();
        const cipher = createCipheriv('aes-128-gcm', aesKey, cat(salt, number)).setAAD(cat(number, [type, 3, 3], u16(body.length)));
        const data = cat(number, cipher.update(body), cipher.final(), cipher.getAuthTag());
        return cat([type, 3, 3], u16(data.length), data);
      } : (type, body) => {
        const cipher = createDecipheriv('aes-128-gcm', aesKey, cat(salt, body.subarray(0, 8))).setAAD(cat(sequence(), [type, 3, 3], u16(body.length - 24))).setAuthTag(body.subarray(-16));
        return [type, cat(cipher.update(body.subarray(8, -16)), cipher.final())];
      };
    };
    const hello = (body) => {
      const clientRandom = body.subarray(2, 34);
      const session = body.subarray(35, 35 + body[34]);
      let at = 35 + body[34];
      at += 2 + body.readUInt16BE(at);
      at += 1 + body[at] + 2;
      const extensions = new Map();
      while (at < body.length) {
        const size = body.readUInt16BE(at + 2);
        extensions.set(body.readUInt16BE(at), body.subarray(at + 4, at + 4 + size));
        at += 4 + size;
      }
      const random = randomBytes(32);
      const start = (suite, more) => message(2, [3, 3], random, [session.length], session, u16(suite), [0], u16(more.length), more);
      if (version === 'TLSv1.3') {
        const shares = extensions.get(51);
        let peer = null;
        for (let place = 2; place < shares.length;) {
          const size = shares.readUInt16BE(place + 2);
          if (shares.readUInt16BE(place) === 29) peer = shares.subarray(place + 4, place + 4 + size);
          place += 4 + size;
        }
        say(start(0x1301, cat(u16(43), u16(2), [3, 4], u16(51), u16(36), u16(29), u16(32), own)));
        const empty = hash('');
        const early = hmac(Buffer.alloc(32), Buffer.alloc(32));
        const middle = hmac(expandLabel(early, 'derived', empty, 32), shared(peer));
        const secrets = (from, names) => names.map((name) => expandLabel(from, name, hash(...seen), 32));
        const [client, server] = secrets(middle, ['c hs traffic', 's hs traffic']);
        [readKey, writeKey] = [codec13(client, false), codec13(server, true)];
        const list = cat(...chain.map((der) => cat(u24(der.length), der, u16(0))));
        say(message(8, u16(0)), message(11, [0], u24(list.length), list));
        const [scheme, signature] = signed(key, cat(' '.repeat(64), 'TLS 1.3, server CertificateVerify\0', hash(...seen)));
        say(message(15, u16(scheme), u16(signature.length), signature));
        say(message(20, hmac(expandLabel(server, 'finished', '', 32), hash(...seen))));
        const [readNext, writeNext] = secrets(hmac(expandLabel(middle, 'derived', empty, 32), Buffer.alloc(32)), ['c ap traffic', 's ap traffic']);
        writeKey = codec13(writeNext, true);
        finish = () => { readKey = codec13(readNext, false); state = 'open'; };
        return;
      }
      const isEc = key.asymmetricKeyType !== 'rsa';
      const list = cat(...chain.map((der) => cat(u24(der.length), der)));
      const share = cat([3], u16(29), [32], own);
      const [scheme, signature] = signed(key, cat(clientRandom, random, share));
      say(start(isEc ? 0xc02b : 0xc02f, cat(u16(0xff01), u16(1), [0])), message(11, u24(list.length), list));
      say(message(12, share, u16(scheme), u16(signature.length), signature), message(14));
      finish = (type, content) => {
        if (type !== 16) return;
        const master = prf(shared(content.subarray(1)), 'master secret', cat(clientRandom, random), 48);
        const keys = prf(master, 'key expansion', cat(random, clientRandom), 40);
        const next = codec12(keys.subarray(0, 16), keys.subarray(32, 36), false);
        finish = () => {
          const last = message(20, prf(master, 'server finished', hash(...seen), 12));
          socket.write(cat([20, 3, 3, 0, 1, 1]));
          writeKey = codec12(keys.subarray(16, 32), keys.subarray(36, 40), true);
          say(last);
          state = 'open';
        };
        readKey = (type, body) => { if (type === 20) { readKey = next; return null; } return [type, body]; };
      };
    };
    socket.on('data', (chunk) => {
      input = cat(input, chunk);
      try {
        while (input.length >= 5 && input.length >= 5 + input.readUInt16BE(3)) {
          const head = input.subarray(0, 5);
          const size = 5 + input.readUInt16BE(3);
          const taken = readKey ? readKey(head[0], input.subarray(5, size), head) : [head[0], input.subarray(5, size)];
          input = input.subarray(size);
          if (!taken) continue;
          const [type, body] = taken;
          if (type === 21) { socket.end(); return; }
          if (type === 23) { record(23, Buffer.from('HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok')); continue; }
          if (type !== 22) continue;
          handshake = cat(handshake, body);
          while (handshake.length >= 4 && handshake.length >= 4 + handshake.readUIntBE(1, 3)) {
            const length = 4 + handshake.readUIntBE(1, 3);
            const item = handshake.subarray(0, length);
            handshake = handshake.subarray(length);
            seen.push(item);
            if (state === 'hello') { state = 'handshake'; hello(item.subarray(4)); } else finish(item[0], item.subarray(4));
          }
        }
      } catch { socket.destroy(); }
    });
  });
  return new Promise((resolve) => server.listen(0, '127.0.0.1', () => resolve(server)));
}

// --- Certificates, part for part ---
const tlv = (tag, ...parts) => {
  const body = cat(...parts.flat(9).map((part) => typeof part === 'number' ? [part] : part));
  const size = body.length;
  const length = size < 128 ? [size] : size < 256 ? [0x81, size] : size < 65536 ? [0x82, size >> 8, size & 255] : [0x83, size >> 16, (size >> 8) & 255, size & 255];
  return cat([tag, ...length], body);
};
const seq = (...parts) => tlv(0x30, ...parts);
const oid = (text) => {
  const [a, b, ...rest] = text.split('.').map(Number);
  return tlv(6, [a * 40 + b, ...rest].flatMap((n) => { const out = [n & 127]; while ((n = Math.floor(n / 128)) > 0) out.unshift((n & 127) | 128); return out; }));
};
const hex = (text) => Buffer.from(text.replaceAll(' ', ''), 'hex');
const rdn = (type, value, tag = 12) => tlv(0x31, seq(oid(type), tlv(tag, value)));
const cn = (text, tag = 12) => seq(rdn('2.5.4.3', text, tag));
const ext = (id, value, critical) => seq(oid(id), critical ? tlv(1, 255) : [], tlv(4, value));
const bits = (data, unused = 0) => tlv(3, unused, data);
const ecdsa = (last, ...more) => seq(oid(`1.2.840.10045.4.3.${last}`), ...more);
const spki = (key) => key.export({ type: 'spki', format: 'der' });
const [BEFORE, AFTER] = [tlv(23, '260101000000Z'), tlv(24, '20660101000000Z')];
function certificate({ version = tlv(0xa0, tlv(2, 2)), serial = tlv(2, 5), inner = ecdsa(2), outer = inner, issuer = cn('root'), before = BEFORE, after = AFTER, validity = seq(before, after), subject, key, ids = [], extensions = [], list = extensions.length ? tlv(0xa3, seq(extensions)) : [], signer, digest = 'sha256', options = {}, change = (tbs) => tbs, unused = 0, more = [] }) {
  const tbs = change(seq(version, serial, inner, issuer, validity, subject, Buffer.isBuffer(key) ? key : spki(key), ids, list));
  return seq(tbs, outer, bits(sign(digest, tbs, { key: signer, ...options }), unused), more);
}
const pem = (der, label = 'CERTIFICATE') => `-----BEGIN ${label}-----\n${der.toString('base64').replace(/.{64}(?=.)/g, '$&\n')}\n-----END ${label}-----\n`;
const ec = (curve = 'prime256v1') => generateKeyPairSync('ec', { namedCurve: curve });
const [ROOT, MIDDLE, LEAF] = [ec(), ec(), ec()];
const CA = ext('2.5.29.19', seq(tlv(1, 255)), true);
const HOST = tlv(0x82, 'localhost');
const NAME = ext('2.5.29.17', seq(HOST));
const rootOf = (more) => certificate({ subject: cn('root'), key: ROOT.publicKey, signer: ROOT.privateKey, extensions: [CA], ...more });
const middleOf = (more) => certificate({ subject: cn('middle'), key: MIDDLE.publicKey, signer: ROOT.privateKey, extensions: [CA], ...more });
const leafOf = (more) => certificate({ subject: cn('leaf'), key: LEAF.publicKey, signer: ROOT.privateKey, extensions: [NAME], ...more });
const deepOf = (more) => leafOf({ issuer: cn('middle'), signer: MIDDLE.privateKey, ...more });
const [root, middle, leaf, deep] = [rootOf(), middleOf(), leafOf(), deepOf()];

// `[name, certificates of the server, trusted certificates, private key of the server]`
const cases = [];
const add = (name, chain, trusted = [root], key = LEAF.privateKey) => cases.push([name, chain, trusted, key]);
// A change of each kind of certificate below or as a trusted root.
const each = (name, more) => {
  const with_ = (base) => more.extensions ? { ...more, extensions: [base, more.extensions].flat() } : more;
  add(`leaf ${name}`, [leafOf(with_(NAME))]);
  add(`middle ${name}`, [deep, middleOf(with_(CA))]);
  add(`root ${name}`, [leaf], [rootOf(with_(CA))]);
};
const n = (value) => tlv(2, value);
const [T, F] = [tlv(1, 255), tlv(1, 0)];
const dns = (text) => tlv(0x82, text);
const name = seq(rdn('2.5.4.10', 'o'));

// The ordinary faults, and what is never good.
const PAST = tlv(23, '260102000000Z');
const FUTURE = tlv(24, '20650101000000Z');
const wrong = (der) => cat(der.subarray(0, -1), [der.at(-1) ^ 1]);
const self = leafOf({ issuer: cn('leaf'), signer: LEAF.privateKey });
const FAULTS = {
  expired: { after: PAST }, 'not yet valid': { before: FUTURE }, 'with both dates wrong': { before: AFTER, after: BEFORE }, 'with an unknown critical extension': { extensions: [ext('1.2.3', 'x', true)] }, 'for clients': { extensions: [ext('2.5.29.37', seq(oid('1.3.6.1.5.5.7.3.2')))] },
};
add('good', [leaf]);
add('good with a middle', [deep, middle]);
add('good with a middle and the root', [deep, middle, root]);
for (const [title, more] of Object.entries(FAULTS)) each(title, more);
add('leaf with a wrong signature', [wrong(leaf)]);
add('middle with a wrong signature', [deep, wrong(middle)]);
add('root with a changed signature', [leaf], [wrong(root)]);
add('root with a changed signature, sent', [leaf, wrong(root)], []);
add('root with a changed signature, sent, and the good one', [leaf, wrong(root)]);
add('leaf of another host', [leafOf({ extensions: [ext('2.5.29.17', seq(dns('other.test')))] })]);
add('leaf with no name', [leafOf({ extensions: [] })]);
add('leaf with only a common name', [leafOf({ subject: cn('localhost'), extensions: [] })]);
add('leaf with a final dot in its name', [leafOf({ extensions: [ext('2.5.29.17', seq(dns('localhost.')))] })]);
add('no root', [leaf], []);
add('no middle', [deep]);
add('no root for a middle', [deep, middle], []);
add('root sent', [leaf, root], []);
add('another root', [leaf], [middle]);
add('root with the same name and another key', [leaf], [rootOf({ key: MIDDLE.publicKey, signer: MIDDLE.privateKey })]);
add('leaf that signed itself', [self], []);
add('leaf that signed itself, and another one', [self, root], []);
add('leaf that signed itself, and a root', [self]);
for (const [title, extensions] of Object.entries({ 'with no basicConstraints': [], 'with CA:FALSE': [ext('2.5.29.19', seq(), true)], 'with no use for certificates': [CA, ext('2.5.29.15', bits([0x80], 7), true)] })) {
  add(`middle ${title}`, [deep, middleOf({ extensions })]);
  add(`root ${title}`, [leaf], [rootOf({ extensions })]);
}
add('root with a path length of 0', [leaf], [rootOf({ extensions: [ext('2.5.29.19', seq(T, n(0)))] })]);
add('root with a path length of 0 and a middle', [deep, middle], [rootOf({ extensions: [ext('2.5.29.19', seq(T, n(0)))] })]);
// The hosts and addresses that an authority can sign for.
const limits = (tag, ...base) => ext('2.5.29.30', seq(tlv(tag, seq(...base))));
const [PERMITTED, EXCLUDED] = [0xa0, 0xa1];
const ADDRESS_NAME = ext('2.5.29.17', seq(HOST, tlv(0x87, 127, 0, 0, 1)));
const limited = (title, limit, names = NAME) => {
  add(`middle ${title}`, [deepOf({ extensions: [names] }), middleOf({ extensions: [CA, limit] })]);
  add(`root ${title}`, [leafOf({ extensions: [names] })], [rootOf({ extensions: [CA, limit] })]);
};
const TEN = tlv(0x87, 10, 0, 0, 0, 255, 0, 0, 0);
const OWN_NET = tlv(0x87, 127, 0, 0, 0, 255, 0, 0, 0);
for (const [title, tag, base] of [['only for this host', PERMITTED, HOST], ['only for another host', PERMITTED, dns('other.test')], ['not for this host', EXCLUDED, HOST], ['not for another host', EXCLUDED, dns('other.test')], ['only for this net', PERMITTED, OWN_NET], ['only for another net', PERMITTED, TEN], ['not for this net', EXCLUDED, OWN_NET], ['not for another net', EXCLUDED, TEN]]) limited(title, limits(tag, base), ADDRESS_NAME);

// The closed list: only the own check says that these are good, so it must find each fault.
const own = { issuer: cn('leaf'), signer: LEAF.privateKey };
add('a trusted server certificate', [leaf], [leaf]);
add('a trusted server certificate that signed itself', [self], [self]);
for (const [title, more] of Object.entries({ 'with CA:TRUE': {}, 'with CA:TRUE, expired': { after: PAST }, 'with CA:TRUE, of another host': { extensions: [CA, ext('2.5.29.17', seq(dns('other.test')))] }, 'with CA:TRUE, for clients': { extensions: [CA, NAME, ext('2.5.29.37', seq(oid('1.3.6.1.5.5.7.3.2')))] }, 'with CA:TRUE and an unknown critical extension': { extensions: [CA, NAME, ext('1.2.3', 'x', true)] } })) {
  const certificate = leafOf({ ...own, extensions: [CA, NAME], ...more });
  add(`a trusted server certificate ${title}`, [certificate], [certificate]);
}
add('a trusted server certificate with CA:TRUE, and another one sent', [wrong(leafOf({ ...own, extensions: [CA, NAME] }))], [leafOf({ ...own, extensions: [CA, NAME] })]);
const [authority, deepAuthority] = [leafOf({ extensions: [CA, NAME] }), deepOf({ extensions: [CA, NAME] })];
add('a trusted server certificate with CA:TRUE, and its root', [authority], [authority, root]);
add('a trusted server certificate with CA:TRUE, after its root', [authority], [root, authority]);
add('a trusted server certificate with CA:TRUE below a middle, and the root', [deepAuthority, middle], [deepAuthority, root]);
const POLICY = seq(seq(oid('1.2.3')));
const POLICIES = { certificatePolicies: ['2.5.29.32', POLICY], policyMappings: ['2.5.29.33', seq(seq(oid('1.2.3'), oid('1.2.4')))], policyConstraints: ['2.5.29.36', seq(tlv(0x80, 0))], inhibitAnyPolicy: ['2.5.29.54', n(0)], 'OCSP no-check': ['1.3.6.1.5.5.7.48.1.5', tlv(5)] };
for (const [title, [id, value]] of Object.entries(POLICIES)) each(`with critical ${title}`, { extensions: [ext(id, value, true)] });
const CRITICAL = ext('2.5.29.32', POLICY, true);
for (const [title, more] of Object.entries(FAULTS)) {
  add(`leaf ${title}, with critical policies`, [leafOf({ ...more, extensions: [NAME, CRITICAL, more.extensions ?? []] })]);
  add(`middle ${title}, with critical policies`, [deep, middleOf({ ...more, extensions: [CA, CRITICAL, more.extensions ?? []] })]);
  add(`root ${title}, with a leaf with critical policies`, [leafOf({ extensions: [NAME, CRITICAL] })], [rootOf({ ...more, extensions: [CA, more.extensions ?? []] })]);
}
const [policyLeaf, policyMiddle] = [leafOf({ extensions: [NAME, CRITICAL] }), middleOf({ extensions: [CA, CRITICAL] })];
add('leaf with a wrong signature and critical policies', [wrong(policyLeaf)]);
add('middle with a wrong signature and critical policies', [deep, wrong(policyMiddle)]);
add('leaf of another host with critical policies', [leafOf({ extensions: [ext('2.5.29.17', seq(dns('other.test'))), CRITICAL] })]);
add('leaf with critical policies and no root', [policyLeaf], []);
add('leaf with critical policies and the root sent', [policyLeaf, root], []);
add('leaf that signed itself with critical policies', [leafOf({ ...own, extensions: [NAME, CRITICAL] })], []);
add('middle that is no authority with critical policies', [deep, middleOf({ extensions: [CRITICAL] })]);
add('middle only for another host, with critical policies', [deep, middleOf({ extensions: [CA, CRITICAL, limits(PERMITTED, dns('other.test'))] })]);
add('middle only for another net, with critical policies', [deepOf({ extensions: [ADDRESS_NAME] }), middleOf({ extensions: [CA, CRITICAL, limits(PERMITTED, TEN)] })]);
add('root only for another host, with a leaf with critical policies', [policyLeaf], [rootOf({ extensions: [CA, limits(PERMITTED, dns('other.test'))] })]);
add('root only for another net, with a leaf with critical policies', [leafOf({ extensions: [ADDRESS_NAME, CRITICAL] })], [rootOf({ extensions: [CA, limits(PERMITTED, TEN)] })]);

// D-46, group 1: dates, the extensions that count, and the certificate itself in a form that is not right.
const TIMES = [[23, '260101000000+0100'], [24, '20260101000000.5Z'], [24, '20260230000000Z'], [23, '260101240000Z'], [23, '260001000000Z'], [23, '260101000000z'], [23, '20260101000000Z'], [23, '2601010000Z'], [23, '260101000000'], [23, 'abcdefghijklm'], [23, ''], [22, '260101000000Z']];
for (const [tag, text] of TIMES) {
  each(`starts at ${tag} ${text}`, { before: tlv(tag, text) });
  each(`ends at ${tag} ${text}`, { after: tlv(tag, text) });
}
each('with three dates', { validity: seq(BEFORE, AFTER, AFTER) });
each('with one date', { validity: seq(BEFORE) });
// The latest of two issuers, one with a date that is not right.
for (const list of [['250101000000Z', '250601000000Z'], ['250601000000Z', '250101000000Z'], ['25', '250101000000Z']]) add(`issuers that end at ${list}`, [leaf], list.map((text) => rootOf({ before: tlv(23, '200101000000Z'), after: tlv(23, text.padEnd(13, '0')) })));
const VALUES = {
  '2.5.29.19': { 'empty flag': seq(tlv(1)), 'long flag': seq(tlv(1, 255, 255)), 'two flags': seq(T, T), 'more fields': seq(T, n(5), n(5)), reordered: seq(n(0), T), 'length below 0': seq(T, n(255)), 'padded length': seq(T, tlv(2, 0, 5)), 'empty length': seq(T, tlv(2)), null: tlv(5), nothing: Buffer.alloc(0), set: tlv(0x31, T) },
  '2.5.29.15': { empty: hex('0300'), 'no bits': bits([]), zero: bits([0]), '9 unused': bits([0xa6], 9), octets: tlv(4, 0, 0xa6) },
  '2.5.29.37': { empty: seq(), null: seq(tlv(5)), 'a null after': seq(oid('1.3.6.1.5.5.7.3.1'), tlv(5)), 'bad ID': seq(tlv(6, 0x2a, 0x80)) },
  '2.5.29.17': { 'tag 9': seq(HOST, tlv(0x89, 'x')), 'empty ID': seq(HOST, tlv(0x88)), 'empty party': seq(HOST, tlv(0xa5)), 'other, no value': seq(HOST, tlv(0xa0, oid('1.2.3'))), 'directory with bad text': seq(HOST, tlv(0xa4, cn([0xff]))) },
  '2.5.29.30': { empty: seq(), 'wrong order': seq(tlv(0xa1), tlv(0xa0)), 'two lists': seq(tlv(0xa0), tlv(0xa0)), 'no base': seq(tlv(0xa0, seq())), 'empty minimum': seq(tlv(0xa0, seq(HOST, tlv(0x80)))), 'wrong limits': seq(tlv(0xa0, seq(HOST, tlv(0x81, 9), tlv(0x80, 0)))), 'tag 9': seq(tlv(0xa0, seq(tlv(0x89, 'x')))) },
  '2.5.29.14': { integer: n(1) },
  '2.5.29.35': { 'an ID': seq(tlv(0x80, 'id')), serial: seq(tlv(0x82, 5)), 'another serial': seq(tlv(0x82, 6)), issuer: seq(tlv(0xa1, tlv(0xa4, cn('root'))), tlv(0x82, 5)), 'another issuer': seq(tlv(0xa1, tlv(0xa4, cn('x'))), tlv(0x82, 5)), 'wrong order': seq(tlv(0x82, 5), tlv(0xa1, tlv(0xa4, cn('root')))) },
};
for (const [id, values] of Object.entries(VALUES)) {
  for (const [kind, value] of Object.entries(values)) {
    const title = `with ${id} ${kind}`;
    const instead = { '2.5.29.19': CA, '2.5.29.17': NAME }[id];
    // The one of the kind that is there already goes.
    const list = (base) => base === instead ? [ext(id, value)] : [base, ext(id, value)];
    add(`leaf ${title}`, [leafOf({ extensions: list(NAME) })]);
    add(`middle ${title}`, [deep, middleOf({ extensions: list(CA) })]);
    add(`root ${title}`, [leaf], [rootOf({ extensions: list(CA) })]);
  }
}
each('with two of 2.5.29.15', { extensions: Array(2).fill(ext('2.5.29.15', bits([0x86], 1))) });
const FORMS = {
  'an extension with no value': { extensions: [seq(oid('1.2.3'))] }, 'an extension with more parts': { extensions: [seq(oid('1.2.3'), tlv(4, 'x'), tlv(4, 'x'))] }, 'an extension with no ID': { extensions: [seq(tlv(4, 'x'))] }, 'a flag of 2 bytes': { extensions: [seq(oid('1.2.3'), tlv(1, 0, 0), tlv(4, 'x'))] }, 'an empty serial number': { serial: tlv(2) },
  'an empty version': { version: tlv(0xa0) }, 'two versions': { version: tlv(0xa0, n(2), n(2)) }, 'no list in the tag': { list: tlv(0xa3) }, 'two lists of extensions': { list: tlv(0xa3, seq(CA), seq()) }, 'a part after the extensions': { list: [tlv(0xa3, seq(NAME, CA)), tlv(5)] }, 'a part after the signature': { more: tlv(5) },
  'an unknown part': { ids: tlv(5) }, 'an algorithm with two parts': { inner: ecdsa(2, tlv(5), tlv(5)) }, 'an algorithm with no ID': { inner: seq() }, '8 unused bits in the signature': { unused: 8 },
};
for (const [title, more] of Object.entries(FORMS)) each(`with ${title}`, more);
for (const [title, change] of Object.entries({ 'a byte after it': (der) => cat(der, 'x'), 'no last byte': (der) => der.subarray(0, -1), 'only a head': (der) => der.subarray(0, 4), nothing: () => Buffer.alloc(0), 'a set': (der) => cat([0x31], der.subarray(1)) })) {
  add(`leaf as ${title}`, [change(leaf)]);
  add(`another one as ${title}`, [leaf, change(middle)]);
}
for (const depth of [20, 60]) each(`with lists in lists: ${depth}`, { extensions: [ext('2.5.29.99', Array(depth).fill().reduce((part) => seq(part), seq()))] });

// D-46, group 2: the port can take more.
const ADDRESSES = '1.3.6.1.5.5.7.1.7';
const net4 = (...net) => ext(ADDRESSES, seq(seq(tlv(4, 0, 1), seq(bits(net)))), false);
each('with a point for lists that is empty', { extensions: [ext('2.5.29.31', seq(seq()))] });
each('with a padded serial number', { serial: tlv(2, 0, 5) });
each('with a wrong unique ID', { ids: [tlv(0x81, 9, 1)] });
each('with another algorithm inside', { inner: ecdsa(3), outer: ecdsa(2) });
add('leaf with networks that its root does not have', [leafOf({ extensions: [NAME, net4(11)] })], [rootOf({ extensions: [CA, net4(10)] })]);
const mailbox = (text) => ext('2.5.29.17', seq(HOST, tlv(0xa0, oid('1.3.6.1.5.5.7.8.9'), tlv(0xa0, tlv(12, text)))));
limited('not for the domain of a mailbox', limits(EXCLUDED, tlv(0x81, 'corp.test')), mailbox('a@corp.test'));
for (const usage of [0x80, 0x08, 0x20, 0x04, 0x40]) add(`usage ${usage}`, [leafOf({ extensions: [NAME, ext('2.5.29.15', bits([usage]))] })]);

// D-46, group 3, and what only webpki refuses.
const attribute = (type, text) => seq(oid(type), tlv(12, text));
const [one, two] = [attribute('2.5.4.3', 'root'), attribute('2.5.4.10', 'o')];
add('two attributes of a name in another order', [leafOf({ issuer: seq(tlv(0x31, one, two)) })], [rootOf({ issuer: seq(tlv(0x31, two, one)), subject: seq(tlv(0x31, two, one)) })]);
each('with an endless body', { change: (tbs) => cat(hex('3080'), tbs.subarray(4), hex('0000')) });
each('with a usage in two parts', { extensions: [ext('2.5.29.15', tlv(0x23, bits([0xa6]), bits([1])))] });
const HUGE = ext('2.5.29.19', seq(T, tlv(2, 1, Buffer.alloc(8))));
add('middle with a path length of 2^64', [deep, middleOf({ extensions: [HUGE] })]);
add('root with a path length of 2^64', [leaf], [rootOf({ extensions: [HUGE] })]);
add('a message above 64 KiB', [leafOf({ extensions: [NAME, ext('1.2.3', Buffer.alloc(66_000))] })]);
add('leaf with CA:TRUE', [leafOf({ extensions: [CA, NAME] })]);
add('leaf of version 1', [leafOf({ subject: cn('localhost'), version: [], extensions: [] })]);
add('middle of version 1', [deep, middleOf({ version: [], extensions: [] })]);
add('root of version 1', [leaf], [rootOf({ version: [], extensions: [] })]);
const keyIds = (subject, issuer) => [ext('2.5.29.14', tlv(4, subject)), ext('2.5.29.35', seq(tlv(0x80, issuer)))];
add('a middle that issued itself, with key IDs', [leafOf({ signer: MIDDLE.privateKey, extensions: [NAME, keyIds('l', 'm')] }), middleOf({ subject: cn('root'), extensions: [CA, keyIds('m', 'r')] })], [rootOf({ extensions: [CA, keyIds('r', 'r')] })]);
const renewed = ec();
add('a middle that issued itself, with a path length', [deepOf({ signer: renewed.privateKey, extensions: [NAME, keyIds('l', 'n')] }), middleOf({ issuer: cn('middle'), signer: MIDDLE.privateKey, key: renewed.publicKey, extensions: [CA, keyIds('n', 'm')] }), middleOf({ extensions: [ext('2.5.29.19', seq(T, n(0))), keyIds('m', 'r')] })]);
for (const [title, text, tag] of [['letter case', 'ROOT', 12], ['spaces', ' root ', 12], ['string type', 'root', 19]]) add(`names that are equal without their ${title}`, [leafOf({ issuer: cn(text, tag) })]);
// OpenSSL cannot compare these kinds. Kind 3 has a wrong first byte here: with a right one, Node.js 24.20.0 crashes when it takes the chain.
for (const tag of [3, 22, 23, 25, 26, 27]) add(`names of kind ${tag}`, [leafOf({ issuer: cn('root', tag) })], [rootOf({ issuer: cn('root', tag), subject: cn('root', tag) })]);
limited('only for a directory', limits(PERMITTED, tlv(0xa4, seq(rdn('2.5.4.3', 'x')))));
limited('not for a directory', limits(EXCLUDED, tlv(0xa4, name)));
limited('not for a host with a final dot', limits(EXCLUDED, dns('other.test.')));
limited('not for a dot', limits(EXCLUDED, dns('.')));
limited('not for a star', limits(EXCLUDED, dns('*.x')));
limited('only for a mask with holes', limits(PERMITTED, tlv(0x87, 127, 0, 0, 0, 255, 0, 255, 0)), ADDRESS_NAME);
limited('not for another name', limits(EXCLUDED, tlv(0xa0, oid('1.2.3'), tlv(0xa0, tlv(12, 'x')))), ext('2.5.29.17', seq(HOST, tlv(0xa0, oid('1.2.4'), tlv(0xa0, tlv(12, 'x'))))));
add('leaf with an odd other name below constraints', [deepOf({ extensions: [ext('2.5.29.17', seq(HOST, dns('a b')))] }), middleOf({ extensions: [CA, limits(EXCLUDED, dns('other.test'))] })]);
each('of version 2', { version: tlv(0xa0, n(1)) });
each('with unique IDs', { ids: [tlv(0x81, 0, 1), tlv(0x82, 0, 1)] });
add('leaf only for msSGC', [leafOf({ extensions: [NAME, ext('2.5.29.37', seq(oid('1.3.6.1.4.1.311.10.3.3')))] })]);
add('leaf with a critical nsCertType', [leafOf({ extensions: [NAME, ext('2.16.840.1.113730.1.1', bits([0x40], 6), true)] })]);

// Authorities that signed each other: m by r and by q, and r by m.
const [M, R] = [ec(), ec()];
const by = (subject, key, issuer, signer, serial) => certificate({ subject: cn(subject), key: key.publicKey, issuer: cn(issuer), signer: signer.privateKey, extensions: [CA], serial: tlv(2, serial) });
const [mr, rm, mq, rq] = [by('m', M, 'r', R, 1), by('r', R, 'm', M, 2), by('m', M, 'root', ROOT, 3), by('r', R, 'root', ROOT, 4)];
const underM = leafOf({ issuer: cn('m'), signer: M.privateKey });
const orders = (list) => list.length < 2 ? [list] : list.flatMap((item, at) => orders(list.toSpliced(at, 1)).map((rest) => [item, ...rest]));
for (const [title, list] of [['m<r r<m m<q', [mr, rm, mq]], ['m<r r<m', [mr, rm]], ['m<r r<m r<q', [mr, rm, rq]]]) for (const [index, order] of orders(list).entries()) add(`${title}, order ${index}`, [underM, ...order]);
add('m<r r<m, no root', [underM, mr, rm], []);
add('trusted ones that signed each other', [underM], [mr, rm]);
add('trusted ones that signed each other, and a root', [underM], [mr, rm, rq, root]);
// Certificates with the name of the middle one and another key ID, from authorities that signed each other: `webpki` would try all paths.
const TANGLE = Array.from({ length: 8 }, () => ec());
const tangled = (subject, own, issuer, signer, serial) => certificate({ subject: cn(subject), key: TANGLE[own].publicKey, issuer: cn(issuer), signer: TANGLE[signer].privateKey, extensions: [CA, subject === 'middle' ? ext('2.5.29.14', tlv(4, 'other')) : []], serial: tlv(2, serial) });
const tangle = TANGLE.flatMap((_, one) => [tangled('middle', one, `x${one}`, one, one + 1), ...TANGLE.keys().filter((two) => two !== one).map((two) => tangled(`x${one}`, one, `x${two}`, two, 10 + 8 * one + two))]);
add('64 certificates of others before the middle', [deepOf({ extensions: [NAME, ext('2.5.29.35', seq(tlv(0x80, 'good')))] }), ...tangle, middleOf({ extensions: [CA, ext('2.5.29.14', tlv(4, 'good'))] })]);
// Long chains.
const STEPS = Array.from({ length: 100 }, () => ec());
const steps = STEPS.map((key, index) => certificate({ subject: cn(`s${index}`), key: key.publicKey, issuer: cn(index ? `s${index - 1}` : 'root'), signer: (index ? STEPS[index - 1] : ROOT).privateKey, extensions: [CA] }));
for (const size of [6, 7, 99, 100]) {
  const chain = [leafOf({ issuer: cn(`s${size - 1}`), signer: STEPS[size - 1].privateKey }), ...steps.slice(0, size).reverse()];
  add(`${size} middle certificates`, chain);
  add(`${size} middle certificates, no root`, chain, []);
}
add('20 certificates that the chain does not need', [leaf, ...steps.slice(0, 20)]);

// Keys and signatures.
const rsa = generateKeyPairSync('rsa', { modulusLength: 2048 });
const rsaId = (last, ...more) => seq(oid(`1.2.840.113549.1.1.${last}`), ...more);
const HASHES = { sha1: '1.3.14.3.2.26', sha256: '2.16.840.1.101.3.4.2.1', sha384: '2.16.840.1.101.3.4.2.2', sha512: '2.16.840.1.101.3.4.2.3' };
const hashId = (name) => seq(oid(HASHES[name]), tlv(5));
const pss = (digest, salt, trailer = []) => rsaId(10, seq(tlv(0xa0, hashId(digest)), tlv(0xa1, rsaId(8, hashId(digest))), tlv(0xa2, tlv(2, salt)), trailer));
const salted = (saltLength) => ({ padding: constants.RSA_PKCS1_PSS_PADDING, saltLength });
const signedBy = (title, authority, inner, digest, options = {}, key = authority.publicKey) => {
  const more = { inner, digest, options, signer: authority.privateKey };
  const own = rootOf({ ...more, key });
  add(`signature ${title}`, [leafOf(more)], [own]);
  add(`signature ${title}, root sent`, [leafOf(more), own], []);
  add(`bad signature ${title}`, [wrong(leafOf(more))], [own]);
};
const [p384, small, odd] = [ec('secp384r1'), ...[1024, 2047].map((modulusLength) => generateKeyPairSync('rsa', { modulusLength }))];
for (const [index, digest] of [[2, 'sha256'], [3, 'sha384'], [4, 'sha512']]) {
  signedBy(`P-256 ${digest}`, ROOT, ecdsa(index), digest);
  signedBy(`P-384 ${digest}`, p384, ecdsa(index), digest);
}
signedBy('P-256 sha224', ROOT, ecdsa(1), 'sha224');
signedBy('P-256 with a null', ROOT, ecdsa(2, tlv(5)), 'sha256');
signedBy('P-256 sha1', ROOT, seq(oid('1.2.840.10045.4.1')), 'sha1');
for (const [last, digest] of [[5, 'sha1'], [14, 'sha224'], [11, 'sha256'], [12, 'sha384'], [13, 'sha512']]) signedBy(`RSA ${digest}`, rsa, rsaId(last, tlv(5)), digest);
signedBy('RSA with nothing', rsa, rsaId(11), 'sha256');
signedBy('RSA with an integer', rsa, rsaId(11, n(1)), 'sha256');
signedBy('RSA of 1024 bits', small, rsaId(11, tlv(5)), 'sha256');
signedBy('RSA of 2047 bits', odd, rsaId(11, tlv(5)), 'sha256');
for (const [digest, salt] of [['sha256', 32], ['sha384', 48], ['sha512', 64]]) signedBy(`RSA-PSS ${digest}`, rsa, pss(digest, salt), digest, salted(salt));
signedBy('RSA-PSS with a salt of 20', rsa, pss('sha256', 20), 'sha256', salted(20));
signedBy('RSA-PSS with its usual trailer', rsa, pss('sha256', 32, tlv(0xa3, n(1))), 'sha256', salted(32));
const pssKey = generateKeyPairSync('rsa-pss', { modulusLength: 2048, hashAlgorithm: 'sha256', mgf1HashAlgorithm: 'sha256', saltLength: 32 });
signedBy('a key for RSA-PSS', pssKey, pss('sha256', 32), 'sha256', salted(32));
signedBy('Ed25519', generateKeyPairSync('ed25519'), seq(oid('1.3.101.112')), null);
const edwards = generateKeyPairSync('ed25519');
const ofEdwards = { inner: seq(oid('1.3.101.112')), digest: null, signer: edwards.privateKey };
const edwardsRoot = rootOf({ ...ofEdwards, key: edwards.publicKey });
add('signature Ed25519, a P-256 root with the same name first', [leafOf(ofEdwards)], [root, edwardsRoot]);
add('signature Ed25519, an RSA root with the same name first', [leafOf(ofEdwards)], [rootOf({ inner: rsaId(11, tlv(5)), key: rsa.publicKey, signer: rsa.privateKey }), edwardsRoot]);
add('signature Ed25519, only a P-256 root with the same name', [leafOf(ofEdwards)]);
add('signature P-256, an Ed25519 root with the same name first', [leaf], [edwardsRoot, root]);
signedBy('an unknown algorithm', ROOT, seq(oid('1.2.3')), 'sha256');
// The keys that ring does not have (D-41). Node.js 24.20.0 crashes with a trusted root of the last four.
const ecdsaKind = (curve) => [ec(curve), ecdsa(2), 'sha256'];
const KINDS = { 'P-521': ecdsaKind('secp521r1'), 'P-224': ecdsaKind('secp224r1'), sect283r1: ecdsaKind('sect283r1'), sect233k1: ecdsaKind('sect233k1'), Ed448: [generateKeyPairSync('ed448'), seq(oid('1.3.101.113')), null], DSA: [generateKeyPairSync('dsa', { modulusLength: 2048, divisorLength: 256 }), seq(oid('2.16.840.1.101.3.4.3.2')), 'sha256'], secp256k1: ecdsaKind('secp256k1'), brainpoolP256r1: ecdsaKind('brainpoolP256r1'), brainpoolP384r1: ecdsaKind('brainpoolP384r1'), brainpoolP512r1: ecdsaKind('brainpoolP512r1') };
const CRASHES = /^(bad )?signature (secp256k1|brainpool\w+)$/;
for (const [kind, [key, algorithm, digest]] of Object.entries(KINDS)) signedBy(kind, key, algorithm, digest);
add('middle with a key on P-521', [deepOf({ signer: KINDS['P-521'][0].privateKey }), middleOf({ key: KINDS['P-521'][0].publicKey })]);
const ID_OF_EC = oid('1.2.840.10045.2.1');
const P256 = oid('1.2.840.10045.3.1.7');
const pointKey = (point, ...curve) => seq(seq(ID_OF_EC, curve), bits(point));
const formsOf = (key) => {
  const point = spki(key.publicKey).subarray(-65);
  const last = point.at(-1) & 1;
  return { whole: point, compressed: cat([2 + last], point.subarray(1, 33)), 'both forms': cat([6 + last], point.subarray(1)), 'a wrong point': cat(point.subarray(0, -1), [point.at(-1) ^ 1]), nothing: Buffer.alloc(0) };
};
for (const [form, point] of Object.entries(formsOf(ROOT))) signedBy(`P-256 key as ${form}`, ROOT, ecdsa(2), 'sha256', {}, pointKey(point, P256));
for (const [form, point] of Object.entries(formsOf(LEAF))) add(`server key as ${form}`, [leafOf({ key: pointKey(point, P256) })]);
const explicit = spki(generateKeyPairSync('ec', { namedCurve: 'prime256v1', paramEncoding: 'explicit' }).publicKey);
for (const [title, algorithm] of [['no curve', seq(ID_OF_EC)], ['an unknown curve', seq(ID_OF_EC, oid('1.2.3'))], ['its curve written out', explicit.subarray(4, -68)]]) add(`a server key with ${title}`, [leafOf({ key: seq(algorithm, bits(formsOf(LEAF).whole)) })]);

// --- The differences of the port ---
// `[rows, entry of allowed-differences.md, result in the port, result there in TLS 1.2 if it is another one]`. The result is `EPROTO` when it is not here.
const [TWO_REFUSE, UNKNOWN, NO_ISSUER, BAD_SIGNATURE] = ['D-46 (d): both refuse', ['EPROTO', 'EPROTO'], ['UNABLE_TO_VERIFY_LEAF_SIGNATURE', 'unable to verify the first certificate'], ['CERT_SIGNATURE_FAILURE', 'certificate signature failure']];
const PORT = [
  // Group 1. In TLS 1.2, Node.js looks at the use of the key first.
  [/^leaf with (two of )?2\.5\.29\.(?!35 an|35 is|35 s|37 empty|30 empty$)/, TWO_REFUSE, NO_ISSUER], [/^(leaf|another one) as a byte after it$/, TWO_REFUSE],
  [/^usage (8|32)$/, TWO_REFUSE, 200, UNKNOWN], [/^usage (4|64)$/, TWO_REFUSE, ['INVALID_PURPOSE', 'unsuitable certificate purpose'], UNKNOWN],
  // Group 2
  [/ with a point for lists that is empty$/, 'D-46, group 2: another extension that cannot be read', 200], [/ with networks that its root does not have$/, 'D-46, group 2: address blocks', 200], [/ not for the domain of a mailbox$/, 'D-46, group 2: a mailbox name against a constraint', 200],
  [/ with unique IDs$/, 'D-46, group 2: unique IDs'], [/^root with another algorithm inside$/, 'D-46, group 2: another algorithm inside'],
  // Group 3
  [/^two attributes of a name in another order$/, 'D-46, group 3: the order of attributes in a set', NO_ISSUER], [/ with a usage in two parts$/, 'D-46, group 3: a constructed form', NO_ISSUER], [/^middle with a path length of 2\^64$/, 'D-46, group 3: a path length of 2^64'], [/^(7|99|100) middle certificates$/, 'D-46, group 3: more than 6 middle certificates'], [/^a message above 64 KiB$/, 'D-46, group 3: a message above 64 KiB'],
  // What only webpki refuses
  [/^leaf with CA:TRUE$/, 'D-46, webpki: a server certificate with CA:TRUE that is not itself trusted'], [/^leaf of version 1$/, 'D-46, webpki: version 1 below the root'], [/^a middle that issued itself, with a path length$/, 'D-46, webpki: a middle certificate that issued itself'], [/^names that are equal without /, 'D-46, webpki: names that are equal only without case, spaces, or string type', NO_ISSUER],
  [/ (only|not) for a directory$/, 'D-46, webpki: a constraint for a directory name'], [/ not for (a host with a final dot|a dot|a star)$/, 'D-46, webpki: a constraint text with a final dot, a star, or only a dot'], [/ only for a mask with holes$/, 'D-46, webpki: an address mask with holes'], [/ not for another name$| with an odd other name below constraints$/, 'D-46, webpki: an odd other name below constraints'],
  // Signatures and keys
  [/^bad signature (P-256|RSA) sha1$/, TWO_REFUSE, ['UNSPECIFIED', 'CA signature digest algorithm too weak']], [/^bad signature RSA of 1024 bits$/, TWO_REFUSE, ['UNSPECIFIED', 'CA certificate key too weak']], [/^(bad )?signature P-256 key as a wrong point/, TWO_REFUSE, BAD_SIGNATURE], [/^signature (P-256 key as nothing|an unknown algorithm), root sent$/, TWO_REFUSE, ['SELF_SIGNED_CERT_IN_CHAIN', 'self-signed certificate in certificate chain']],
  [/^(bad )?signature (P-256 key as nothing|an unknown algorithm)$|^a server key with its curve written out$/, TWO_REFUSE], [/^((bad )?signature P-256|server) key as (compressed|both forms)$/, 'D-41: an EC key as a compressed point'], [/^(bad )?signature P-384 sha512$/, 'D-41: P-384 with SHA-512'], [/^(bad )?signature (P-256 with a null|RSA with an integer)$/, 'D-41: a signature with parameters that do not belong there'], [/^(bad )?signature RSA-PSS with [^,]*$/, 'D-41: RSA-PSS with another salt or with its default parts written out'],
  [/^(bad )?signature (P-256 sha224|P-256 sha512|RSA sha224|a key for RSA-PSS|P-521|P-224|sect283r1|sect233k1|Ed448|DSA|secp256k1|brainpoolP...r1)$|^middle with a key on P-521$/, 'D-41 (3): a key or a signature that ring does not have'],
  [/^(leaf|middle|root) of version 2$/, 'D-46, group 3: version 2'], [/^leaf only for msSGC$/, 'D-46, group 3: only msSGC or nsSGC in extendedKeyUsage'], [/^leaf with a critical nsCertType$/, 'D-46, group 3: a critical nsCertType'],
  // Files: `key.pem` and `cert.pem`, and then `NODE_EXTRA_CA_CERTS`
  [/^(key|certificate): (both forms|compressed|the old form, compressed|the point in both forms)$/, 'D-41: an EC key as a compressed point', false], [/^certificate: an endless form$/, 'D-46, group 3: an indefinite form', false], [/^certificate: (254|508) letters before it$/, 'D-51 (2): a long text on the line before the start', false],
  [/^(key|certificate): (a blank line inside|a blank line last|two blank lines first|one line after a blank one|lines of 50 after a blank one|no line end .*|an end and more|a bad part after it|junk in it)$/, 'D-51 (1): a form of the file that Node.js refuses', true],
  [/^(a blank line inside|no line end after the root|a line with a zero (first|after another one))$/, 'D-06: a form of the file that Node.js refuses', '200'], [/^a bad other part first$/, 'D-06: a part of another kind that is not right, before the root', '200'],
];
const used = new Set();
// The result in the port for each one of Node.js, and the entry, for a row with another result there.
const differs = (title, ...outcomes) => {
  const found = PORT.find(([rows]) => rows.test(title));
  if (!found) return [];
  const [, entry, first = UNKNOWN, second = first] = found;
  const inPort = [first, second].slice(0, outcomes.length);
  if (JSON.stringify(outcomes) === JSON.stringify(inPort)) throw new Error(`No difference: ${title}`);
  used.add(found);
  return [...inPort, entry];
};

// --- The client ---
// Its result: 200, or the code and the text without the names that Node.js adds and its hint about its own options. An error of the protocol has
// only the reason of OpenSSL, and one that is not from TLS has none (T-05).
const get = (options) => new Promise((resolve) => {
  const fail = ({ code, message }) => resolve(code === 'EPROTO' ? [code, message.match(/SSL routines:[^:]*:([^:]+):/)?.[1] ?? code] : [code, message.split(/;|: Host/)[0]]);
  try {
    https.request({ host: '127.0.0.1', path: '/', agent: false, servername: 'localhost', headers: { host: 'localhost' }, ...options }, (response) => { response.resume(); response.on('error', fail); response.on('end', () => resolve(response.statusCode)); }).on('error', fail).end();
  } catch (error) { resolve(['throws', error.code ?? '']); }
});
const ders = [];
const places = new Map();
const place = (der) => {
  const text = der.toString('base64');
  if (!places.has(text)) places.set(text, ders.push(text) - 1);
  return places.get(text);
};
const certificates = new Array(cases.length);
let next = 0;
await Promise.all(Array.from({ length: 6 }, async () => {
  while (next < cases.length) {
    const index = next++;
    const [title, chain, trusted, key] = cases[index];
    const outcomes = [];
    for (const version of ['TLSv1.3', 'TLSv1.2']) {
      if (CRASHES.test(title)) { outcomes.push(null); continue; }
      const server = await rawTlsServer({ chain, key, version });
      outcomes.push(await get({ port: server.address().port, ca: trusted.map((der) => pem(der)) }));
      server.close();
    }
    certificates[index] = [title, chain, trusted, key, ...outcomes];
  }
}));
// Node.js throws for a `ca` that it cannot read, and ignores such a certificate in a file.
const rows = certificates.filter(([, , , , outcome]) => outcome?.[0] !== 'throws').map(([title, chain, trusted, key, ...outcomes]) => [title, chain.map(place), trusted.map(place), place(key.export({ type: 'pkcs8', format: 'der' })), ...outcomes, ...differs(title, ...outcomes)]);

// --- Files with a key or with certificates ---
// `[name, key.pem, cert.pem, if the listener starts and a client gets a reply, if X509Certificate reads cert.pem]`, both in base64
const text = (value) => Buffer.from(value).toString('base64');
const key8 = LEAF.privateKey.export({ type: 'pkcs8', format: 'der' });
const sec1 = LEAF.privateKey.export({ type: 'sec1', format: 'der' });
const [K8, K1, C, OTHER] = [pem(key8, 'PRIVATE KEY'), pem(sec1, 'EC PRIVATE KEY'), pem(leaf), pem(root)];
const point = formsOf(LEAF);
const number = sec1.subarray(sec1.indexOf(hex('0420')) + 2).subarray(0, 32);
const old = (curve, own) => seq(n(1), tlv(4, number), curve ? tlv(0xa0, curve) : [], own ? tlv(0xa1, bits(own)) : []);
const packed = (inner) => seq(n(0), seq(ID_OF_EC, P256), tlv(4, inner));
const KEYS = {
  good: K8, 'the old form': K1, 'a mark of the byte order': `\uFEFF${K8}`, 'tabs at the ends': K8.replaceAll('\n', '\t\n'), 'only carriage returns': K8.replaceAll('\n', '\r'), 'windows lines': K8.replaceAll('\n', '\r\n'), 'the curve first': pem(P256, 'EC PARAMETERS') + K1, 'the curve first, and a mark': `${pem(P256, 'EC PARAMETERS')}\uFEFF${K1}`, 'a certificate first': C + K8, 'words first': `hi\n${K8}`, 'the old form with no curve': pem(old(null, point.whole), 'EC PRIVATE KEY'), 'the old form, compressed': pem(old(P256, point.compressed), 'EC PRIVATE KEY'), 'both forms': pem(old(P256, point['both forms']), 'EC PRIVATE KEY'), compressed: pem(packed(old(null, point.compressed)), 'PRIVATE KEY'), 'the curve two times': pem(packed(old(P256, point.whole)), 'PRIVATE KEY'),
  'the old form with the new label': pem(sec1, 'PRIVATE KEY'), 'the new form with the old label': pem(key8, 'EC PRIVATE KEY'), 'the label of RSA': pem(key8, 'RSA PRIVATE KEY'), 'a blank line first': K8.replace('\n', '\n\n'), 'a blank line inside': K8.replace(/\n(.{64})\n/, '\n$1\n\n'), 'junk first': pem(Buffer.alloc(3), 'PRIVATE KEY') + K8, 'another key first': pem(ec().privateKey.export({ type: 'pkcs8', format: 'der' }), 'PRIVATE KEY') + K8, 'bad base64 first': `-----BEGIN X-----\n!!!!\n-----END X-----\n${K8}`, 'no last line end': K8.trimEnd(), 'bytes after it': pem(cat(key8, 'junk'), 'PRIVATE KEY'), 'another point': pem(packed(old(null, formsOf(ROOT).whole)), 'PRIVATE KEY'), 'a zero first': `\0${K8}`, 'a line with a zero first': `\0\n${K8}`, 'an unknown label': pem(key8, 'ANY PRIVATE KEY'), 'no PEM': key8,
  RSA: pem(rsa.privateKey.export({ type: 'pkcs8', format: 'der' }), 'PRIVATE KEY'),
};
const lines = C.trimEnd().split('\n');
const inside = lines.slice(1, -1).join('');
const shaped = (more) => pem(leafOf(more));
const SHA1 = { inner: seq(oid('1.2.840.10045.4.1')), digest: 'sha1' };
const FILES = {
  good: C, 'a mark of the byte order': `\uFEFF${C}`, 'a mark and a second one': `\uFEFF${C}\uFEFF${OTHER}`, 'tabs at the ends': C.replaceAll('\n', '\t\n'), 'vertical tabs at the ends': C.replaceAll('\n', '\v\n'), 'other bytes at the ends': Buffer.from(C.replaceAll('\n', '\xe9\n'), 'latin1'), 'spaces at the start': C.replaceAll('\n', '\n ').trimEnd(), 'spaces in the text': C.replace(/\n(.{9})/, '\n $1 \t'), 'the old label': C.replaceAll('CERTIFICATE', 'X509 CERTIFICATE'), 'the label with trust': C.replaceAll('CERTIFICATE', 'TRUSTED CERTIFICATE'), 'the label with trust second': C + OTHER.replaceAll('CERTIFICATE', 'TRUSTED CERTIFICATE'), 'another label first': pem(leaf, 'X') + C, 'another label': pem(leaf, 'PKCS7'),
  'only carriage returns': C.replaceAll('\n', '\r'), 'windows lines': C.replaceAll('\n', '\r\n'), 'a blank line inside': C.replace(/\n(.{64})\n/, '\n$1\n\n'), 'a blank line first': C.replace('\n', '\n\n'), 'two blank lines first': C.replace('\n', '\n\n\n'), 'a blank line last': C.replace('\n-----END', '\n\n-----END'), 'no line end between two': C.trimEnd() + OTHER, 'no line end before the third': C + OTHER.trimEnd() + C, 'one line': `${lines[0]}\n${inside}\n${lines.at(-1)}\n`, 'one line after a blank one': `${lines[0]}\n\n${inside}\n${lines.at(-1)}\n`, 'lines of 50': `${lines[0]}\n${inside.replace(/.{50}(?=.)/g, '$&\n')}\n${lines.at(-1)}\n`, 'lines of 50 after a blank one': `${lines[0]}\n\n${inside.replace(/.{50}(?=.)/g, '$&\n')}\n${lines.at(-1)}\n`, 'a line of 254': `${lines[0]}\n${inside.replace(/.{254}(?=.)/g, '$&\n')}\n${lines.at(-1)}\n`,
  'a head': C.replace('\n', '\nA: b\n\n'), 'a head with no blank line': C.replace('\n', '\nA: b\n'), 'another end': C.replace('END CERT', 'END XCERT'), 'a longer end': C.replace('END CERTIFICATE', 'END CERTIFICATE X'), 'no end': C.replace(/-----END.*\n/, ''), 'half an end': C.replace(/-----END.*\n/, '-----END CERTIFICATE\n'), 'an end and more': `${C.trimEnd()}xx\n`, 'a start and more': C.replace('-----\n', '-----x\n'), 'a letter before the start': `x${C}`, 'padding inside': C.replace(/\n(.{62})..\n/, '\n$1==\n'), 'a hyphen inside': C.replace(/\n(.{40})/, '\n$1-'), 'a bad letter': C.replace(/\n(.{40})./, '\n$1!'), 'a line with a zero first': `\0\n${C}`, 'a zero first': `\0${C}`, 'a zero inside': C.replace(/\n(.{40})/, '\n$1\0'), 'a zero at an end': C.replace(/\n(.{64})/, '\n$1\0'), 'a zero between two': `${C}\0\n${OTHER}`,
  'a long line first': `${'y'.repeat(300)}\n${C}`, '253 letters before it': 'y'.repeat(253) + C, '254 letters before it': 'y'.repeat(254) + C, '508 letters before it': 'y'.repeat(508) + C, 'a bad part after it': `${C}-----BEGIN X-----\n!!\n-----END X-----\n`, 'half a part after it': C + OTHER.slice(0, 200), 'words after it': `${C}words\n`, 'junk in it': pem(cat(leaf, 'junk')), 'a list after it': pem(cat(leaf, seq())), 'junk in the second': C + pem(cat(root, 'junk')), 'two': C + OTHER,
  'letters in a date': shaped({ before: tlv(23, 'abcdefghijklm') }), 'an extension that is not right': shaped({ extensions: [NAME, ext('2.5.29.19', tlv(5))] }), 'version 1': shaped({ version: [], extensions: [] }), compressed: shaped({ key: pointKey(point.compressed, P256) }), 'the point in both forms': shaped({ key: pointKey(point['both forms'], P256) }), 'another key': OTHER, 'a key that is not right': shaped({ key: pointKey(point.whole, tlv(5)) }), 'an old one': shaped({ after: BEFORE }), 'signed with SHA-1': shaped(SHA1), 'signed by itself with SHA-1': shaped({ ...SHA1, issuer: cn('leaf'), signer: LEAF.privateKey }), 'a second one with SHA-1': C + pem(rootOf({ ...SHA1, issuer: cn('q') })), 'an endless form': pem(cat(hex('3080'), leaf.subarray(4), hex('0000'))), 'no certificate': pem(seq()), 'only words': 'words\n',
};
const files = [];
for (const [title, key, cert] of [...Object.entries(KEYS).map(([title, key]) => [`key: ${title}`, key, C]), ...Object.entries(FILES).map(([title, cert]) => [`certificate: ${title}`, K8, cert])]) {
  let starts = false;
  try {
    const server = https.createServer({ key, cert, minVersion: 'TLSv1.3' }, (request, response) => response.end('ok'));
    await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
    starts = await get({ port: server.address().port, rejectUnauthorized: false }) === 200;
    server.close();
  } catch {}
  let reads = true;
  try { new X509Certificate(cert); } catch { reads = false; }
  files.push([title, text(key), text(cert), starts, reads, ...differs(title, starts)]);
}
// Files of `NODE_EXTRA_CA_CERTS` with the root, and what a client gets from a server with the certificate `leaf`: `[name, file, result]`. Other variables
// come last: `[name, file, result, variables]`; the file goes in the place of `<file>`.
const directory = mkdtempSync(path.join(os.tmpdir(), 'asb-make-http-'));
const server = await rawTlsServer({ chain: [leaf], key: LEAF.privateKey, version: 'TLSv1.3' });
const CLIENT = `require('node:https').get({ host: '127.0.0.1', port: ${server.address().port}, servername: 'localhost', headers: { host: 'localhost' }, agent: false }, ({ statusCode }) => { console.log(statusCode); process.exit(); }).on('error', ({ code }) => console.log(code))`;
const extras = [];
const rootLines = OTHER.trimEnd().split('\n');
const rootInside = rootLines.slice(1, -1).join('');
const EXTRAS = {
  good: OTHER, 'a mark of the byte order': `\uFEFF${OTHER}`, 'tabs at the ends': OTHER.replaceAll('\n', '\t\n'), 'vertical tabs at the ends': OTHER.replaceAll('\n', '\v\n'), 'other bytes at the ends': Buffer.from(OTHER.replaceAll('\n', '\xe9\n'), 'latin1'), 'a blank line inside': OTHER.replace(/\n(.{64})\n/, '\n$1\n\n'), 'a blank line first': OTHER.replace('\n', '\n\n'), 'only carriage returns': OTHER.replaceAll('\n', '\r'), 'no line end between two': C.trimEnd() + OTHER, 'no line end after the root': OTHER.trimEnd() + C, 'the root and two with no line end': `${OTHER}${C.trimEnd()}${C}`, 'a zero first': `\0${OTHER}`, 'a line with a zero first': `\0\n${OTHER}`, 'a line with a zero after another one': `${C}\0\n${OTHER}`, 'words with a zero first': `a\0b\n${OTHER}`, 'a zero inside': OTHER.replace(/\n(.{40})/, '\n$1\0'), 'a zero at an end': OTHER.replace(/\n(.{64})/, '\n$1\0'),
  'the old label': OTHER.replaceAll('CERTIFICATE', 'X509 CERTIFICATE'), 'the label with trust': OTHER.replaceAll('CERTIFICATE', 'TRUSTED CERTIFICATE'), 'a key first': K8 + OTHER, 'a bad other part first': `-----BEGIN X-----\n!!!!\n-----END X-----\n${OTHER}`, 'a part with a head first': `-----BEGIN X-----\nA: b\n\nAAAA\n-----END X-----\n${OTHER}`, 'a head': OTHER.replace('\n', '\nA: b\n\n'), 'one line': `${rootLines[0]}\n${rootInside}\n${rootLines.at(-1)}\n`, 'junk in it': pem(cat(root, 'junk')), 'words before the start': `x${OTHER}`, 'a certificate that is not right first': pem(seq()) + OTHER, 'one with an unknown key first': pem(leafOf({ key: seq(seq(oid('1.2.3')), bits([1])) })) + OTHER,
};
for (const [kind, [key, inner, digest]] of Object.entries(KINDS)) EXTRAS[`a root with the key ${kind} first`] = pem(rootOf({ issuer: cn(kind), subject: cn(kind), key: key.publicKey, signer: key.privateKey, inner, digest })) + OTHER;
EXTRAS['a root with the same name and a key for DSA first'] = pem(rootOf({ key: KINDS.DSA[0].publicKey, signer: KINDS.DSA[0].privateKey, inner: KINDS.DSA[1] })) + OTHER;
for (const [tag, text] of TIMES) EXTRAS[`a root that starts at ${tag} ${text} first`] = pem(rootOf({ before: tlv(tag, text) })) + OTHER;
EXTRAS['a mark before the second one'] = `${C}\uFEFF${OTHER}`;
EXTRAS['a mark after a blank line'] = `${C}\n\uFEFF${OTHER}`;
const [bitName, plainRoot] = [seq(rdn('2.5.4.3', 'q'), rdn('2.5.4.45', [0, 1, 2], 3)), rootOf({ issuer: cn('q'), subject: cn('q') })];
EXTRAS['a root with bits in its name first'] = pem(rootOf({ issuer: bitName, subject: bitName })) + OTHER;
EXTRAS['a root with a long form of its length first'] = pem(cat([0x30, 0x83, 0], plainRoot.subarray(2))) + OTHER;
EXTRAS['a root of version 1'] = pem(rootOf({ version: [], extensions: [] }));
for (const [title, value] of Object.entries(EXTRAS)) extras.push([title, text(value), { NODE_EXTRA_CA_CERTS: '<file>' }]);
for (const [title, value, variables] of [['the store of the system', OTHER, { NODE_USE_SYSTEM_CA: '1', SSL_CERT_FILE: '<file>', SSL_CERT_DIR: '/nowhere' }], ['no check', '', { NODE_TLS_REJECT_UNAUTHORIZED: '0' }], ['an empty name of a file', '', { NODE_EXTRA_CA_CERTS: '' }]]) extras.push([title, text(value), variables]);
for (const row of extras) {
  writeFileSync(path.join(directory, 'extra.pem'), Buffer.from(row[1], 'base64'));
  const env = Object.fromEntries(Object.entries(row[2]).map(([name, value]) => [name, value.replace('<file>', path.join(directory, 'extra.pem'))]));
  const { stdout } = await promisify(execFile)(process.execPath, ['-e', CLIENT], { env });
  row.push(stdout.trim(), ...differs(row[0], stdout.trim()));
}
server.close();
rmSync(directory, { recursive: true });
for (const item of PORT) if (!used.has(item)) throw new Error(`Not used: ${item[0]}`);

const table = (list) => `[\n${list.map((row) => JSON.stringify(row)).join(',\n')}\n]`;
process.stdout.write(`{\n"ders": ${table(ders)},\n"checks": ${table(rows)},\n"files": ${table(files)},\n"extras": ${table(extras)}\n}\n`);
