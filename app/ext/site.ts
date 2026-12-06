/**
 * The wallet's door to a website. The browser runs this file in the pages of the sites the
 * manifest names (the launchpad), and nowhere else. It reads nothing of the page and changes
 * nothing in it: it passes what the page asks on to the extension, and the answer back.
 *
 * The page asks with `window.postMessage({ dahba: "ask", id, method, params })` and hears
 * `{ dahba: "answer", id, ok, value }`. `{ dahba: "ping" }` is answered with `{ dahba: "hello" }`,
 * which is also said once when the page loads: that is how a page knows the wallet is there.
 * A connected page also hears `{ dahba: "event", event: "changed" }` when the wallet changed.
 * What a site may ask, and what the person is asked first, is the background worker's to say.
 */
const post = (message: Record<string, unknown>) => window.postMessage(message, window.location.origin);
const GONE = "The wallet did not answer. Reload the page.";

window.addEventListener("message", (event: MessageEvent) => {
  if (event.source !== window || event.origin !== window.location.origin) return;
  const data = event.data as { dahba?: unknown; id?: unknown; method?: unknown; params?: unknown } | null;
  if (!data || typeof data !== "object") return;
  if (data.dahba === "ping") return post({ dahba: "hello" });
  if (data.dahba !== "ask" || typeof data.id !== "number" || typeof data.method !== "string") return;
  const id = data.id;
  let asked: Promise<{ pending?: boolean; ok?: boolean; value?: unknown } | undefined>;
  try {
    asked = chrome.runtime.sendMessage({ type: "site-ask", id, method: data.method, params: data.params });
  } catch {
    // The extension was updated or removed under this page
    return post({ dahba: "answer", id, ok: false, value: GONE });
  }
  asked.then(
    (answer) => {
      // The person is being asked: the answer comes later, by `site-answer`
      if (answer?.pending) return;
      post({ dahba: "answer", id, ok: answer?.ok === true, value: answer ? answer.value : GONE });
    },
    () => post({ dahba: "answer", id, ok: false, value: GONE }),
  );
});

chrome.runtime.onMessage.addListener((message) => {
  if (message?.type === "site-answer") post({ dahba: "answer", id: message.id, ok: message.ok === true, value: message.value });
  // Something changed in the wallet. It says nothing of what: the page asks again for what it shows.
  if (message?.type === "site-event" && message.origin === window.location.origin) post({ dahba: "event", event: String(message.event) });
});

post({ dahba: "hello" });
