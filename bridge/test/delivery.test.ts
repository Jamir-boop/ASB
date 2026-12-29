import { test, expect } from 'bun:test';
import { frameSchema, peerAddress, phoneInputFrame, verifyPhoneInput, type Peer } from '../src/claude';
import { headerInputId, peerHeader } from '../src/delivery';

const sessionId = '7568b073-35bf-47a4-95d8-15ad095c4b31';
const inputId = '95357a4f-b3db-42cc-b098-98b89ea95f19';

test('the header names a plain sender and, on the app-server path, the input', () => {
  expect(peerHeader(sessionId, 'asb-general-support'))
    .toBe(`Peer message from asb-general-support, sessionId ${sessionId}`);
  expect(peerHeader(sessionId, 'asb-general-support', inputId))
    .toBe(`Peer message ${inputId} from asb-general-support, sessionId ${sessionId}`);
  expect(peerHeader(sessionId, 'x'.repeat(64))).toContain(`from ${'x'.repeat(64)}, sessionId`);
  expect(peerHeader(sessionId, 'a.b_C-9')).toContain('from a.b_C-9, sessionId');
});

test.each(['Fix board rows', 'Claude Code', 'Revisión del tablero', '修复看板', 'asb-main (2)', 'a.b_c-d', 'x'.repeat(64), '😀'.repeat(64)])(
  'the name %p goes in the header', name => {
    expect(peerHeader(sessionId, name)).toBe(`Peer message from ${name}, sessionId ${sessionId}`);
    expect(peerHeader(sessionId, name, inputId)).toBe(`Peer message ${inputId} from ${name}, sessionId ${sessionId}`);
  });

test.each([
  'a,b', `evil, sessionId ${inputId}`, 'a[b', 'a]b', 'line\nbreak', 'trailing\n', 'tab\there', 'a\u2028b', 'a\u2029b', 'a\u200bb', 'a\u202eb', 'a\u2066b',
  'a\ue000b', 'a\ud800b', 'a\u0378b', 'x'.repeat(65), '😀'.repeat(65), '', '   ', '\u3000', undefined,
])(
  'the name %p is left out of the header', name => {
    expect(peerHeader(sessionId, name)).toBe(`Peer message from sessionId ${sessionId}`);
    expect(peerHeader(sessionId, name, inputId)).toBe(`Peer message ${inputId} from sessionId ${sessionId}`);
  });

test('the header line gives its input only at the start of the output', () => {
  const header = peerHeader(sessionId, 'asb-general-support', inputId);
  expect(headerInputId(`${header}\nbody`)).toBe(inputId);
  expect(headerInputId(`${header}\n${peerHeader(sessionId, undefined, sessionId)}`)).toBe(inputId);
  expect(headerInputId(` ${header}`)).toBeUndefined();
  expect(headerInputId(`body\n${header}`)).toBeUndefined();
  expect(headerInputId(peerHeader(sessionId, 'asb-general-support'))).toBeUndefined();
  expect(headerInputId(JSON.stringify({ inputId, content: 'x' }))).toBeUndefined();
});

test('phone-input frames have no mac or expiry and verify only relay sender, from, and session', () => {
  const senderPath = '/tmp/asb-test-relay.sock';
  const from = peerAddress(senderPath);
  const relayPeer: Peer = {
    pid: process.pid,
    sessionId: '11111111-1111-4111-8111-111111111111',
    messagingSocketPath: senderPath,
    name: 'Phone',
    cwd: '/tmp',
    status: 'idle',
    peerProtocol: 1,
    peerFeatures: [],
    entrypoint: 'asb-relay',
  };
  const frame = phoneInputFrame(relayPeer, { sessionId }, inputId, 'raw phone message');
  expect(frame).toEqual({
    msgV: 1,
    type: 'phone-input',
    msg_id: inputId,
    from,
    session_id: sessionId,
    text: 'raw phone message',
  });
  expect('mac' in frame).toBe(false);
  expect('expires_at' in frame).toBe(false);
  expect(frameSchema.safeParse(frame).success).toBe(true);
  expect(frameSchema.safeParse({ ...frame, mac: '0'.repeat(64) }).success).toBe(false);
  expect(frameSchema.safeParse({ ...frame, expires_at: Date.now() + 10_000 }).success).toBe(false);

  expect(verifyPhoneInput(frame, relayPeer, sessionId)).toBe(true);
  expect(verifyPhoneInput(frame, { ...relayPeer, name: 'user-2' }, sessionId)).toBe(true);
  expect(verifyPhoneInput(frame, { ...relayPeer, name: 'Claude connector (user)' }, sessionId)).toBe(true);
  expect(verifyPhoneInput(frame, { ...relayPeer, name: 'peer-user-2' }, sessionId)).toBe(false);
  expect(verifyPhoneInput(frame, { ...relayPeer, entrypoint: undefined }, sessionId)).toBe(false);
  expect(verifyPhoneInput(frame, { ...relayPeer, entrypoint: 'cli' }, sessionId)).toBe(false);
  expect(verifyPhoneInput(frame, { ...relayPeer, entrypoint: 'codex-asb-bridge' }, sessionId)).toBe(false);
  expect(verifyPhoneInput(frame, { ...relayPeer, messagingSocketPath: '/tmp/other.sock' }, sessionId)).toBe(false);
  expect(verifyPhoneInput(frame, relayPeer, '22222222-2222-4222-8222-222222222222')).toBe(false);
});
