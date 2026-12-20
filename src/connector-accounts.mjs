export const CONNECTOR_APPS = { 'claude-duet': 'Claude Duet', chatgpt: 'ChatGPT', other: 'AI account' };
const BAD_CHAR = /[\p{Cc}\p{Cf}\u2028\u2029]/u;

export function checkConnectorTitle(value) {
  if (typeof value !== 'string' || BAD_CHAR.test(value)) return null;
  const trimmed = value.replace(/\s+/g, ' ').trim();
  return trimmed && [...trimmed].length <= 40 ? trimmed : null;
}

export const validConnectorApp = (app) => typeof app === 'string' && Object.hasOwn(CONNECTOR_APPS, app);

export function connectorIdentity(label, { app, title }) {
  return { app: validConnectorApp(app) ? app : 'claude-duet',
    title: checkConnectorTitle(title) ?? label };
}

export function accountOf(label, entry) {
  const { app, title } = connectorIdentity(label, entry);
  return { label, app, appName: CONNECTOR_APPS[app], title };
}
