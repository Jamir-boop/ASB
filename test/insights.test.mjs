import test from 'node:test';
import assert from 'node:assert/strict';
import { normalizeClaudeDesktopCodeSession } from '../src/claude-data.mjs';
import {
  normalizeDashboardThreads,
  normalizeThread,
} from '../src/insights.mjs';

test('normalizes Windows verbatim drive folders for display', () => {
  assert.equal(normalizeThread({ cwd: String.raw`\\?\C:\Users\example\project` }).cwd,
    String.raw`C:\Users\example\project`);
});

test('normalizes Windows verbatim UNC folders for display', () => {
  assert.equal(normalizeThread({ cwd: String.raw`\\?\UNC\server\share\project` }).cwd,
    String.raw`\\server\share\project`);
});

test('keeps other folders unchanged for display', () => {
  for (const cwd of ['/home/example/project', '', String.raw`\\?\Volume{example}\project`, String.raw`\\?\relative`]) {
    assert.equal(normalizeThread({ cwd }).cwd, cwd);
  }
});

test('normalizes sqlite thread rows into dashboard thread objects', () => {
  const id = '123e4567-e89b-12d3-a456-426614174000';
  const thread = normalizeThread({
    id,
    title: 'Build report',
    cwd: '/Users/example/Documents/bilibili toy',
    source: 'vscode',
    model: 'gpt-5.5',
    reasoning_effort: 'medium',
    tokens_used: 1200,
    has_unread_turn: 1,
    archived: 0,
    created_at: 1777420000,
    updated_at: 1777423600,
    rollout_path: '/tmp/rollout.jsonl',
    git_branch: 'main',
  });

  assert.equal(thread.id, id);
  assert.equal(thread.externalId, id);
  assert.equal(thread.provider, 'codex');
  assert.equal(thread.providerLabel, 'Codex');
  assert.equal(thread.projectName, 'bilibili toy');
  // The row model is the Codex `model` column only: `model_provider` (the provider) is not a model ID.
  assert.equal(thread.model, 'gpt-5.5');
  assert.equal(thread.reasoningEffort, 'medium');
  assert.equal(normalizeThread({ id, model_provider: 'openai', reasoning_effort: '' }).model, '');
  assert.equal(thread.tokensUsed, 1200);
  assert.equal(thread.archived, false);
  assert.equal(thread.createdAtMs, 1777420000000);
  assert.equal(thread.updatedAtMs, 1777423600000);
  assert.equal(thread.appDeepLink, `codex://threads/${id}`);
  assert.equal(thread.canOpen, true);
  // No code reads these fields, so the Codex and Claude rows do not have them.
  const claude = normalizeClaudeDesktopCodeSession({ sessionId: 'local_fields', cliSessionId: id }, {}, 1777427200000);
  for (const row of [thread, claude]) assert.deepEqual(['inCodexSidebar', 'defaultOpenMode', 'desktopName', 'hasUnreadTurn', 'openLabel', 'awaitingReview'].filter((name) => Object.hasOwn(row, name)), []);
});

test('uses the desktop deep link for a Codex thread that the sidebar index does not have', () => {
  const id = '123e4567-e89b-12d3-a456-426614174000';
  const thread = normalizeThread({
    id,
    title: 'Old hidden thread',
    cwd: '/Users/example/Documents/work',
    source: 'vscode',
    archived: 0,
    created_at: 1777420000,
    updated_at: 1777423600,
  });

  assert.equal(thread.provider, 'codex');
  assert.equal(thread.appDeepLink, `codex://threads/${id}`);
});

test('prefers Codex sidebar thread names over stale sqlite titles', () => {
  const thread = normalizeThread({
    id: '123e4567-e89b-12d3-a456-426614174000',
    title: 'OK，上述信息生成html并发布toy',
    thread_name: '调研 /goal 新命令',
    cwd: '/Users/example/Documents/work',
    archived: 0,
    created_at: 1777420000,
    updated_at: 1777423600,
  });

  assert.equal(thread.title, '调研 /goal 新命令');
});

test('normalizes Codex sub-agent spawn metadata', () => {
  const thread = normalizeThread({
    id: '223e4567-e89b-12d3-a456-426614174000',
    title: 'Review strategy',
    cwd: '/Users/example/Documents/work',
    source: '{"subagent":{"thread_spawn":{"parent_thread_id":"123e4567-e89b-12d3-a456-426614174000","depth":1,"agent_nickname":"Dirac","agent_role":"explorer"}}}',
    archived: 0,
    created_at: 1777420000,
    updated_at: 1777423600,
  });

  assert.equal(thread.isSubagent, true);
  assert.equal(thread.parentThreadId, '123e4567-e89b-12d3-a456-426614174000');
  assert.equal(thread.subagentDepth, 1);
  assert.equal(thread.agentNickname, 'Dirac');
  assert.equal(thread.agentRole, 'explorer');
});

test('uses active Codex goals as an explicit running signal', () => {
  const now = 1777427200000;
  const thread = normalizeThread({
    id: '123e4567-e89b-12d3-a456-426614174000',
    title: 'Goal loop',
    cwd: '/Users/example/Documents/work',
    source: 'cli',
    archived: 0,
    created_at_ms: now - 4 * 60 * 60 * 1000,
    updated_at_ms: now - 60_000,
    goal_id: 'goal-1',
    goal_status: 'active',
    goal_created_at_ms: now - 2 * 60 * 60 * 1000,
    goal_updated_at_ms: now - 30_000,
    goal_tokens_used: 1000,
    goal_time_used_seconds: 7200,
  });

  assert.equal(thread.provider, 'codex-cli');
  assert.equal(thread.activeGoal, true);
  assert.deepEqual([thread.agentRunning, thread.agentStartedAtMs], [true, now - 2 * 60 * 60 * 1000]);
});

test('attaches sub-agent threads to their host thread metadata', () => {
  const now = 1777427200000;
  const threads = normalizeDashboardThreads([
    {
      id: 'host-thread',
      title: 'Host task',
      cwd: '/a',
      projectName: 'a',
      tokensUsed: 100,
      archived: false,
      updatedAtMs: now - 120_000,
    },
    {
      id: 'subagent-thread',
      title: 'Worker task',
      cwd: '/a',
      projectName: 'a',
      source: '{"subagent":{"thread_spawn":{"parent_thread_id":"host-thread","agent_nickname":"Dirac","agent_role":"explorer"}}}',
      isSubagent: true,
      parentThreadId: 'host-thread',
      tokensUsed: 10,
      archived: false,
      updatedAtMs: now - 30_000,
    },
  ]);

  const host = threads.find((thread) => thread.id === 'host-thread');
  const subagent = threads.find((thread) => thread.id === 'subagent-thread');

  assert.equal(host.subagentCount, 1);
  assert.deepEqual(host.childThreadIds, ['subagent-thread']);
  assert.equal(host.groupUpdatedAtMs, now - 30_000);
  assert.equal(subagent.parentThreadTitle, 'Host task');
  assert.equal(subagent.parentThreadProjectName, 'a');
});

test('rolls embedded and nested sub-agent activity up to the root host', () => {
  const now = 1777427200000;
  const threads = normalizeDashboardThreads([
    {
      id: 'host-thread',
      title: 'Host task',
      cwd: '/a',
      projectName: 'a',
      archived: false,
      updatedAtMs: now - 180_000,
      embeddedSubagentCount: 2,
      embeddedSubagentUpdatedAtMs: now - 40_000,
    },
    {
      id: 'subagent-a',
      title: 'Nested host',
      cwd: '/a',
      projectName: 'a',
      archived: false,
      isSubagent: true,
      parentThreadId: 'host-thread',
      updatedAtMs: now - 120_000,
      embeddedSubagentCount: 1,
      embeddedSubagentUpdatedAtMs: now - 20_000,
    },
    {
      id: 'subagent-b',
      title: 'Nested worker',
      cwd: '/a',
      projectName: 'a',
      archived: false,
      isSubagent: true,
      parentThreadId: 'subagent-a',
      updatedAtMs: now - 10_000,
      latestUserMessageAtMs: now - 10_000,
      latestAgentFinalAtMs: now - 30_000,
    },
  ]);

  const host = threads.find((thread) => thread.id === 'host-thread');
  const nested = threads.find((thread) => thread.id === 'subagent-b');

  assert.equal(host.subagentCount, 5);
  assert.deepEqual(host.childThreadIds, ['subagent-a']);
  assert.deepEqual(host.descendantThreadIds, ['subagent-a', 'subagent-b']);
  assert.equal(host.groupUpdatedAtMs, now - 10_000);
  assert.equal(nested.hostThreadId, 'host-thread');
});
