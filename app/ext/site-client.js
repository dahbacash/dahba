// The site's side of the Dahba wallet (the browser extension). The extension puts a small file
// into this site's pages that passes messages; this talks to it.
//   Dahba.available()   whether the wallet is installed          -> true / false
//   Dahba.account()     the connected address, without asking    -> { address } or null
//   Dahba.connect()     asks the person in the wallet's window   -> { address }, or throws "Cancelled"
//   Dahba.disconnect()
// A connected site can also read, without the person being asked. Amounts are texts: "12.5".
//   Dahba.tokens()                         -> { on, coins, private_coins, tokens: [{ id, name, ticker, price, market_cap,
//                                             held, public, private, ... }] }
//                                          coins: the public balance; private_coins: the private one
//   Dahba.tradeQuote({ token, side, amount })   side "buy": amount in DAH; "sell": amount in tokens. A trade
//                                          the public balance does not hold is paid out of the private one
//                                          where that holds it, and what it brings goes into the private
//                                          balance: the quote's `private` says so.
//   Dahba.launchQuote({ name, ticker, creator_fee, amount, extra, market_cap })
//                                          amount: the creator's own first buy; market_cap: what the
//                                          whole supply starts at, in coins (1,000 where left out)
//   Dahba.payoutQuote(token)
// And ask the person to send, in the wallet's window, with what it costs. Throws "Cancelled".
//   Dahba.trade({ token, side, amount, least })   -> { id, tokens, coins }
//   Dahba.launch({ name, ticker, creator_fee, amount, extra, market_cap })   -> { token, id }
//   Dahba.payout(token)                           -> the transaction's id
// A locked wallet answers the reads with "The wallet is locked."; unlock() asks for the password.
//   Dahba.on("changed", handler)   something in the wallet or on the chain changed: read again.
//                                  Returns a function that stops it.
const Dahba = (() => {
  const waiting = new Map();
  const hearing = new Map();
  let next = 1;
  let here = false;
  let found;
  const said = new Promise((resolve) => (found = resolve));
  addEventListener("message", (event) => {
    if (event.source !== window || event.origin !== location.origin || !event.data) return;
    const { dahba, id, ok, value } = event.data;
    if (dahba === "hello") {
      here = true;
      found();
    } else if (dahba === "answer" && waiting.has(id)) {
      const asked = waiting.get(id);
      waiting.delete(id);
      (ok ? asked.resolve : asked.reject)(value);
    } else if (dahba === "event") {
      for (const handler of hearing.get(event.data.event) ?? []) handler();
    }
  });
  const available = async (wait = 400) => {
    if (here) return true;
    postMessage({ dahba: "ping" }, location.origin);
    await Promise.race([said, new Promise((done) => setTimeout(done, wait))]);
    return here;
  };
  const ask = async (method, params) => {
    if (!(await available())) throw "The Dahba wallet is not installed.";
    return new Promise((resolve, reject) => {
      const id = next++;
      waiting.set(id, { resolve, reject });
      postMessage({ dahba: "ask", id, method, params }, location.origin);
    });
  };
  const on = (event, handler) => {
    if (!hearing.has(event)) hearing.set(event, new Set());
    hearing.get(event).add(handler);
    return () => hearing.get(event).delete(handler);
  };
  return {
    available,
    account: () => ask("account"),
    connect: () => ask("connect"),
    disconnect: () => ask("disconnect"),
    unlock: () => ask("unlock"),
    tokens: () => ask("tokens"),
    tradeQuote: (trade) => ask("trade_quote", trade),
    trade: (trade) => ask("trade", trade),
    launchQuote: (launch) => ask("launch_quote", launch),
    launch: (launch) => ask("launch", launch),
    payoutQuote: (token) => ask("payout_quote", { token }),
    payout: (token) => ask("payout", { token }),
    on,
  };
})();
