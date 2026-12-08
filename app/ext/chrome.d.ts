/** The few parts of the browser's extension interface this wallet uses */
declare namespace chrome {
  namespace runtime {
    /** Who sent a message: `tab` is there for the extension's file in a website's page */
    type Sender = { id?: string; url?: string; origin?: string; frameId?: number; tab?: { id?: number } };
    type Port = {
      name: string;
      sender?: Sender;
      postMessage(message: unknown): void;
      disconnect(): void;
      onMessage: { addListener(handler: (message: any) => void): void };
      onDisconnect: { addListener(handler: () => void): void };
    };
    type Context = { contextType: string; tabId: number; windowId: number; documentUrl?: string };
    const id: string;
    const lastError: { message?: string } | undefined;
    function getURL(path: string): string;
    function connect(info: { name: string }): Port;
    function sendMessage<T = unknown>(message: unknown): Promise<T>;
    function getContexts(filter: { contextTypes?: string[] }): Promise<Context[]>;
    const onConnect: { addListener(handler: (port: Port) => void): void };
    const onMessage: {
      addListener(handler: (message: any, sender: Sender, reply: (answer: unknown) => void) => boolean | void): void;
    };
    const onInstalled: { addListener(handler: (details: { reason: string }) => void): void };
    const onStartup: { addListener(handler: () => void): void };
  }
  namespace offscreen {
    function hasDocument(): Promise<boolean>;
    function createDocument(options: { url: string; reasons: string[]; justification: string }): Promise<void>;
  }
  namespace storage {
    type Area = {
      get(key: string): Promise<Record<string, unknown>>;
      set(items: Record<string, unknown>): Promise<void>;
    };
    const local: Area;
    /** Kept while the browser runs, and not on disk */
    const session: Area;
    const onChanged: { addListener(handler: (changes: Record<string, unknown>, area: string) => void): void; removeListener(handler: (changes: Record<string, unknown>, area: string) => void): void };
  }
  namespace action {
    function setPopup(details: { popup: string }): Promise<void>;
    function getPopup(details: object): Promise<string>;
    function openPopup(options?: { windowId?: number }): Promise<void>;
  }
  /** Missing in a browser that has no side panel for extensions */
  const sidePanel:
    | {
        setPanelBehavior(behavior: { openPanelOnActionClick: boolean }): Promise<void>;
        getPanelBehavior(): Promise<{ openPanelOnActionClick: boolean }>;
        open(options: { windowId: number }): Promise<void>;
      }
    | undefined;
  namespace tabs {
    function create(options: { url: string }): Promise<{ id?: number }>;
    function update(tabId: number, options: { active: boolean; url?: string }): Promise<unknown>;
    function sendMessage(tabId: number, message: unknown, options?: { frameId?: number }): Promise<unknown>;
  }
  namespace windows {
    function getCurrent(): Promise<{ id?: number }>;
    function update(windowId: number, options: { focused: boolean }): Promise<unknown>;
    function create(options: { url: string; type: "popup"; focused: boolean; width: number; height: number }): Promise<{ id?: number }>;
    function remove(windowId: number): Promise<void>;
    const onRemoved: { addListener(handler: (windowId: number) => void): void };
  }
}
