export async function until<T>(
  read: () => T | undefined | null | false | Promise<T | undefined | null | false>,
  timeoutOrLabel: number | string = 15_000,
  ms?: number,
): Promise<T> {
  const label = typeof timeoutOrLabel === 'string' ? timeoutOrLabel : undefined;
  const timeoutMs = typeof timeoutOrLabel === 'number' ? timeoutOrLabel : (ms ?? 2000);
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    const value = await read();
    if (value) return value;
    if (Date.now() > deadline) throw new Error(label ? `timeout: ${label}` : 'Timed out');
    await Bun.sleep(10);
  }
}
