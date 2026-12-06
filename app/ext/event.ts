/** The extension's stand-in for the desktop shell's `listen` */
import { on } from "./bridge";

export function listen<T>(event: string, handler: (event: { payload: T }) => void): Promise<() => void> {
  return Promise.resolve(on(event, (payload) => handler({ payload: payload as T })));
}
