export class DeliveryRefused extends Error {}

// The receipt text of a typed agy message whose paste check failed: the text sits unsent in the prompt box on the PC.
export const PASTE_UNVERIFIED = 'The text is in the session\'s prompt box on the PC, not sent. Clear or send it there.';

const plainName = /^[^,\[\]\p{C}\u2028\u2029]{1,64}$/u;

export const namedPeer = (name?: string): name is string => Boolean(name?.trim() && plainName.test(name));

// The one line before a peer message body. The name is peer data inside a line that the model trusts, so a comma, a bracket, or a line break could add a fake session ID or a second header.
export function peerHeader(sessionId: string, name?: string, inputId?: string) {
  const from = namedPeer(name) ? `${name}, sessionId ${sessionId}` : `sessionId ${sessionId}`;
  return `Peer message${inputId ? ` ${inputId}` : ''} from ${from}`;
}

// Only the start of the output counts, so a body can never name another input.
export const headerInputId = (output: string) => /^Peer message (\S+) from (?:[^,\[\]\r\n]+, )?sessionId \S+(?=\r?\n|$)/.exec(output)?.[1]
  ?? /^\[ASB Bridge peer message (\S+) from /.exec(output)?.[1];
