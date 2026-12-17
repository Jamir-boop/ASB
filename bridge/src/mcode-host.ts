import { createAgyHost, type AgyHostParts } from './agy-host';

export const createMcodeHost = (parts: Omit<AgyHostParts, 'provider' | 'kittyDelivery'>) =>
  createAgyHost({ ...parts, provider: 'mcode', kittyDelivery: false });
