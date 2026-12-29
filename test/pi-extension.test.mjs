// The shipped bundle of the ASB Pi extension in Node.js, with a stand-in Pi API. bridge/test/pi.test.ts tests its source.
import test from 'node:test';
import assert from 'node:assert/strict';

test('the built extension loads in Node, registers the three Bridge tools, and starts nothing without a session', async () => {
  const { default: extension } = await import('../bridge/dist/pi.js');
  assert.equal(typeof extension, 'function');
  const tools = [];
  const events = [];
  extension({ on: (name) => events.push(name), registerTool: (tool) => tools.push(tool), sendUserMessage: () => assert.fail('no delivery') });
  assert.deepEqual(tools.map((tool) => tool.name), ['list_sessions', 'send_message', 'status']);
  assert.deepEqual(events, ['session_start', 'agent_start', 'agent_settled', 'session_shutdown']);
  const send = tools[1];
  assert.deepEqual(send.parameters.properties.notify_when_idle, { default: false, type: 'boolean' });
  assert.equal(send.parameters.required, undefined);
  assert.match(send.description, /enters the current Pi turn/);
  // No session: the tool answers with the reason and never throws into Pi.
  const result = await tools[2].execute('call-1', {});
  assert.deepEqual(result, { content: [{ type: 'text', text: 'ASB Bridge is not available: The Pi session has not started.' }], details: {}, isError: true });
  // A Pi API that throws at load never reaches Pi.
  assert.doesNotThrow(() => extension({ on() { throw new Error('boom'); }, registerTool() {}, sendUserMessage() {} }));
});
