/**
 * The extension's stand-in for the desktop shell's `invoke`: the same commands, answered by the
 * wallet engine in the extension's engine page.
 */
import { call } from "./bridge";

export function invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  return call<T>(command, args);
}
