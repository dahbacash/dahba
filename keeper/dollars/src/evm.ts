// Base (or any chain of its kind), as the flow of the money needs it. Dollars are USDC, a
// token of 6 decimals.
//
// A deposit address is the address of a key of ours (the account's slot). A sweep moves what is
// there to the treasury without the deposit address ever holding the chain's coin: the deposit
// key signs a permission for exactly that move (EIP-3009, `receiveWithAuthorization`, which only
// the treasury itself can use), and the treasury sends it and pays for it.
//
// The treasury's transactions go in a fixed order (a nonce), so one is on its way at a time,
// and it offers enough for the fee to get on whatever the chain's fee does meanwhile. "For
// good" is the chain's `safe` block, or a set number of blocks under the newest.

import {
  createPublicClient,
  encodeFunctionData,
  http,
  isAddress,
  keccak256,
  parseAbi,
  parseSignature,
  toHex,
  zeroAddress,
  type Address,
  type Hex,
  type PublicClient,
} from "viem";
import type { HDAccount } from "viem/accounts";
import type { Account, Chain } from "./db.ts";
import { TREASURY, type Keys } from "./keys.ts";
import type { Sent, Side, Standing } from "./side.ts";

const USDC = parseAbi([
  "function balanceOf(address) view returns (uint256)",
  "function name() view returns (string)",
  "function version() view returns (string)",
  "function transfer(address to, uint256 value) returns (bool)",
  "function receiveWithAuthorization(address from, address to, uint256 value, uint256 validAfter, uint256 validBefore, bytes32 nonce, uint8 v, bytes32 r, bytes32 s)",
]);
const PERMISSION = {
  ReceiveWithAuthorization: [
    { name: "from", type: "address" },
    { name: "to", type: "address" },
    { name: "value", type: "uint256" },
    { name: "validAfter", type: "uint256" },
    { name: "validBefore", type: "uint256" },
    { name: "nonce", type: "bytes32" },
  ],
} as const;
/** How long a permission to sweep holds, in seconds: far longer than a sweep is ever on its way */
const PERMISSION_HOLDS = 30n * 24n * 3600n;
/** The most addresses one question to the node reads */
const ADDRESSES_A_QUESTION = 300;

export interface EvmSettings {
  rpc: string;
  chainId: number;
  /** The USDC contract: 0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913 on Base */
  usdc: string;
  /** What a payout costs whoever is paid, in millionths of a dollar */
  fee: bigint;
  /** What is for good: the chain's `safe` block, or this many blocks under the newest */
  depth: "safe" | number;
}

export class Evm implements Side {
  readonly chain: Chain = "base";
  readonly inOrder = true;
  readonly client: PublicClient;
  private readonly keys: Keys;
  private readonly settings: EvmSettings;
  private readonly usdc: Address;
  private readonly treasuryKey: HDAccount;
  private domain: { name: string; version: string; chainId: number; verifyingContract: Address } | undefined;

  constructor(keys: Keys, settings: EvmSettings) {
    this.keys = keys;
    this.settings = settings;
    this.client = createPublicClient({ transport: http(settings.rpc, { retryCount: 2 }) });
    if (!isAddress(settings.usdc)) throw new Error("The USDC contract is not an address.");
    this.usdc = settings.usdc;
    this.treasuryKey = keys.evm(TREASURY);
  }

  /** The deposit address of a slot */
  addressOf(slot: bigint): string {
    return this.keys.evm(slot).address;
  }

  /** The newest block that is there for good */
  private async finalBlock(): Promise<bigint> {
    if (this.settings.depth === "safe") {
      return (await this.client.getBlock({ blockTag: "safe" })).number;
    }
    const newest = await this.client.getBlockNumber({ cacheTime: 0 });
    return newest > BigInt(this.settings.depth) ? newest - BigInt(this.settings.depth) : 0n;
  }

  async balances(accounts: Account[]): Promise<Map<bigint, bigint>> {
    const balances = new Map<bigint, bigint>();
    const blockNumber = await this.finalBlock();
    for (let at = 0; at < accounts.length; at += ADDRESSES_A_QUESTION) {
      const some = accounts.slice(at, at + ADDRESSES_A_QUESTION);
      const held = await Promise.all(
        some.map((account) => this.client.readContract({ address: this.usdc, abi: USDC, functionName: "balanceOf", args: [account.evm_address as Address], blockNumber })),
      );
      some.forEach((account, i) => balances.set(account.slot, held[i]));
    }
    return balances;
  }

  /** Signs a call of the USDC contract by the treasury, in the next place of its order */
  private async sign(data: Hex): Promise<Sent> {
    const treasury = this.treasuryKey.address;
    const [nonce, gas, block, tip] = await Promise.all([
      this.client.getTransactionCount({ address: treasury, blockTag: "pending" }),
      this.client.estimateGas({ account: treasury, to: this.usdc, data }),
      this.client.getBlock({ blockTag: "latest" }),
      this.client.estimateMaxPriorityFeePerGas().catch(() => 1_000_000n),
    ]);
    // Enough for the fee to get on though the chain's fee goes up several times over while it waits
    const maxFeePerGas = (block.baseFeePerGas ?? 0n) * 4n + tip;
    const raw = await this.treasuryKey.signTransaction({
      type: "eip1559", chainId: this.settings.chainId, to: this.usdc, data, nonce,
      gas: (gas * 13n) / 10n, maxFeePerGas, maxPriorityFeePerGas: tip,
    });
    return { id: keccak256(raw), raw, expires: BigInt(nonce) };
  }

  async sweep(account: Account, amount: bigint): Promise<Sent> {
    const owner = this.keys.evm(account.slot);
    if (owner.address.toLowerCase() !== account.evm_address.toLowerCase()) {
      throw new Error(`slot ${account.slot} is written down with another deposit address than its key has`);
    }
    this.domain ??= {
      name: await this.client.readContract({ address: this.usdc, abi: USDC, functionName: "name" }),
      version: await this.client.readContract({ address: this.usdc, abi: USDC, functionName: "version" }),
      chainId: this.settings.chainId,
      verifyingContract: this.usdc,
    };
    const to = this.treasuryKey.address;
    const validBefore = BigInt(Math.floor(Date.now() / 1000)) + PERMISSION_HOLDS;
    const nonce = toHex(crypto.getRandomValues(new Uint8Array(32)));
    const message = { from: owner.address, to, value: amount, validAfter: 0n, validBefore, nonce };
    const signed = parseSignature(await owner.signTypedData({ domain: this.domain, types: PERMISSION, primaryType: "ReceiveWithAuthorization", message }));
    const v = signed.v ?? BigInt(27 + (signed.yParity ?? 0));
    return this.sign(
      encodeFunctionData({ abi: USDC, functionName: "receiveWithAuthorization", args: [owner.address, to, amount, 0n, validBefore, nonce, Number(v), signed.r, signed.s] }),
    );
  }

  async payout(to: string, amount: bigint): Promise<Sent> {
    if (!this.isAddress(to)) throw new Error("not an address");
    return this.sign(encodeFunctionData({ abi: USDC, functionName: "transfer", args: [to as Address, amount] }));
  }

  async payoutFee(): Promise<bigint> {
    return this.settings.fee;
  }

  async send(raw: string): Promise<void> {
    try {
      await this.client.sendRawTransaction({ serializedTransaction: raw as Hex });
    } catch (why) {
      // The node has it, or the chain does: what sending it again is for
      if (!/already known|already imported|nonce too low|already exists/i.test((why as Error).message)) throw why;
    }
  }

  private async receiptOf(id: string) {
    return this.client.getTransactionReceipt({ hash: id as Hex }).catch(() => undefined);
  }

  async standing(sent: Sent): Promise<Standing> {
    const final = await this.finalBlock();
    const judge = (receipt: Awaited<ReturnType<Evm["receiptOf"]>>): Standing | null => {
      if (!receipt) return null;
      if (receipt.blockNumber > final) return "pending";
      // It got on and was turned back: the fee is spent and nothing moved
      return receipt.status === "success" ? "final" : "gone";
    };
    const first = judge(await this.receiptOf(sent.id));
    if (first) return first;
    const used = await this.client.getTransactionCount({ address: this.treasuryKey.address, blockNumber: final });
    if (BigInt(used) <= sent.expires) return "pending";
    // Its place was taken for good. One more look, for the one that took it being this one.
    return judge(await this.receiptOf(sent.id)) ?? "gone";
  }

  isAddress(text: string): boolean {
    return isAddress(text) && text.toLowerCase() !== this.usdc.toLowerCase() && text !== zeroAddress;
  }

  async treasury(): Promise<{ address: string; dollars: bigint; gas: bigint }> {
    const address = this.treasuryKey.address;
    const blockNumber = await this.finalBlock();
    const [dollars, gas] = await Promise.all([
      this.client.readContract({ address: this.usdc, abi: USDC, functionName: "balanceOf", args: [address], blockNumber }),
      this.client.getBalance({ address, blockNumber }),
    ]);
    return { address, dollars, gas };
  }
}
