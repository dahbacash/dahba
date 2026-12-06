/// <reference types="vite/client" />

interface ImportMetaEnv {
  /** The browser wallet and the extension: the network they are built for, and its node */
  readonly VITE_DAHBA_NETWORK?: string;
  readonly VITE_DAHBA_NODE?: string;
  /** The public test network's node. With it, Settings has the switch to the test network. */
  readonly VITE_DAHBA_TEST_NODE?: string;
}

/** The app's version, from package.json */
declare const __APP_VERSION__: string;

/** Whether this is the wallet for browsers, and not the desktop app */
declare const __WEB__: boolean;
