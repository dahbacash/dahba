// Solana, as the flow of the money needs it. Dollars are USDC, an SPL token of 6 decimals.
//
// A deposit address is the address of a key of ours (the account's slot). What is sent to it
// lands in that address's token account for USDC, which the sender's wallet or exchange opens
// if it is not there. A sweep moves it to the treasury's token account: the deposit key signs
// for the dollars, the treasury pays the network fee, so a deposit address never needs SOL.
//
// "There" is the chain's `confirmed` by default: most of the stake has voted for the block, about
// a second after it is made, and the chain has never taken such a block back. `finalized` (some
// 13 seconds more) can be set in its place. That a transaction is gone is always judged by the
// finalized chain: a transaction names a recent block and can get on until the chain is a set
// number of blocks past it, and once the finalized chain is past that and has no trace of it, it
// never will.

import {
  createAssociatedTokenAccountIdempotentInstruction,
  createTransferCheckedInstruction,
  getAssociatedTokenAddressSync,
  TOKEN_PROGRAM_ID,
} from "@solana/spl-token";
import { ComputeBudgetProgram, Connection, PublicKey, TransactionMessage, VersionedTransaction, type Keypair, type TransactionInstruction } from "@solana/web3.js";
import bs58 from "bs58";
import type { Account } from "./db.ts";
import { TREASURY, type Keys } from "./keys.ts";
import type { Sent, Side, Standing } from "./side.ts";

const DECIMALS = 6;
/** Where a token account says how much it holds, and of what, and whose it is */
const [MINT_AT, OWNER_AT, AMOUNT_AT, ACCOUNT_SIZE] = [0, 32, 64, 165];
/** The most accounts one question to the node reads */
const ACCOUNTS_A_QUESTION = 100;

export interface SolanaSettings {
  rpc: string;
  /** The USDC mint: EPjFWdd5AufqSSqeM2qN1xzybapC8G4wEGGkZwyTDt1v on the main network */
  mint: string;
  /** What a payout costs whoever is paid, in millionths of a dollar */
  fee: bigint;
  /** What it costs on top when their token account has to be opened: the treasury pays its rent */
  accountFee: bigint;
  /** What a transaction offers on top of the base fee, in micro-lamports a compute unit */
  priority: number;
  /** From when dollars count as there, and a transaction as done */
  settled: "confirmed" | "finalized";
}

export class Solana implements Side {
  readonly chain = "solana" as const;
  readonly inOrder = false;
  readonly connection: Connection;
  private readonly keys: Keys;
  private readonly settings: SolanaSettings;
  private readonly mint: PublicKey;
  private readonly treasuryKey: Keypair;
  readonly treasuryAccount: PublicKey;

  constructor(keys: Keys, settings: SolanaSettings) {
    this.keys = keys;
    this.settings = settings;
    this.connection = new Connection(settings.rpc, { commitment: settings.settled, disableRetryOnRateLimit: false });
    this.mint = new PublicKey(settings.mint);
    this.treasuryKey = keys.solana(TREASURY);
    this.treasuryAccount = getAssociatedTokenAddressSync(this.mint, this.treasuryKey.publicKey);
  }

  /** The deposit address of a slot, and the token account dollars sent to it land in */
  addressesOf(slot: bigint): { owner: string; account: string } {
    const owner = this.keys.solana(slot).publicKey;
    return { owner: owner.toBase58(), account: getAssociatedTokenAddressSync(this.mint, owner).toBase58() };
  }

  /** What a token account of our mint holds, or nothing for any other account */
  private held(data: Buffer | undefined, programOwner: PublicKey | undefined): bigint {
    if (!data || !programOwner?.equals(TOKEN_PROGRAM_ID) || data.length < ACCOUNT_SIZE) return 0n;
    if (!new PublicKey(data.subarray(MINT_AT, MINT_AT + 32)).equals(this.mint)) return 0n;
    return data.readBigUInt64LE(AMOUNT_AT);
  }

  async balances(accounts: Account[]): Promise<Map<bigint, bigint>> {
    const balances = new Map<bigint, bigint>();
    for (let at = 0; at < accounts.length; at += ACCOUNTS_A_QUESTION) {
      const some = accounts.slice(at, at + ACCOUNTS_A_QUESTION);
      const infos = await this.connection.getMultipleAccountsInfo(some.map((account) => new PublicKey(account.solana_account)), this.settings.settled);
      some.forEach((account, i) => balances.set(account.slot, this.held(infos[i]?.data, infos[i]?.owner)));
    }
    return balances;
  }

  /** Signs a transaction the treasury pays for, on a block the chain will not take back */
  private async sign(instructions: TransactionInstruction[], signers: Keypair[]): Promise<Sent> {
    const { blockhash, lastValidBlockHeight } = await this.connection.getLatestBlockhash("finalized");
    const fees = [
      ComputeBudgetProgram.setComputeUnitLimit({ units: 80_000 }),
      ComputeBudgetProgram.setComputeUnitPrice({ microLamports: this.settings.priority }),
    ];
    const message = new TransactionMessage({ payerKey: this.treasuryKey.publicKey, recentBlockhash: blockhash, instructions: [...fees, ...instructions] });
    const transaction = new VersionedTransaction(message.compileToV0Message());
    transaction.sign([this.treasuryKey, ...signers]);
    return { id: bs58.encode(transaction.signatures[0]), raw: Buffer.from(transaction.serialize()).toString("base64"), expires: BigInt(lastValidBlockHeight) };
  }

  async sweep(account: Account, amount: bigint): Promise<Sent> {
    const owner = this.keys.solana(account.slot);
    const from = getAssociatedTokenAddressSync(this.mint, owner.publicKey);
    if (from.toBase58() !== account.solana_account) {
      throw new Error(`slot ${account.slot} is written down with another deposit address than its key has`);
    }
    const treasury = this.treasuryKey.publicKey;
    return this.sign(
      [
        createAssociatedTokenAccountIdempotentInstruction(treasury, this.treasuryAccount, treasury, this.mint),
        createTransferCheckedInstruction(from, this.mint, this.treasuryAccount, owner.publicKey, amount, DECIMALS),
      ],
      [owner],
    );
  }

  /** Where dollars for `to` go: `to` itself if it is a token account of USDC, else its token account, and whether that is there */
  private async accountOf(to: string): Promise<{ account: PublicKey; owner: PublicKey | null; open: boolean }> {
    const address = new PublicKey(to);
    const info = await this.connection.getAccountInfo(address, this.settings.settled);
    if (info?.owner.equals(TOKEN_PROGRAM_ID) && info.data.length >= ACCOUNT_SIZE && new PublicKey(info.data.subarray(MINT_AT, MINT_AT + 32)).equals(this.mint)) {
      return { account: address, owner: null, open: true };
    }
    const account = getAssociatedTokenAddressSync(this.mint, address, true);
    return { account, owner: address, open: (await this.connection.getAccountInfo(account, this.settings.settled)) !== null };
  }

  async payoutFee(to: string): Promise<bigint> {
    return this.settings.fee + ((await this.accountOf(to)).open ? 0n : this.settings.accountFee);
  }

  async payout(to: string, amount: bigint): Promise<Sent> {
    const { account, owner } = await this.accountOf(to);
    const treasury = this.treasuryKey.publicKey;
    const open = owner ? [createAssociatedTokenAccountIdempotentInstruction(treasury, account, owner, this.mint)] : [];
    return this.sign([...open, createTransferCheckedInstruction(this.treasuryAccount, this.mint, account, treasury, amount, DECIMALS)], []);
  }

  async send(raw: string): Promise<void> {
    // The node is not asked to try it out first: that would refuse the second sending of one that is already on
    await this.connection.sendRawTransaction(Buffer.from(raw, "base64"), { skipPreflight: true, maxRetries: 0 });
  }

  private async statusOf(id: string) {
    return (await this.connection.getSignatureStatuses([id], { searchTransactionHistory: true })).value[0];
  }

  async standing(sent: Sent): Promise<Standing> {
    const judge = (status: Awaited<ReturnType<Solana["statusOf"]>>): Standing | null => {
      if (!status) return null;
      const there = status.confirmationStatus === "finalized" || (this.settings.settled === "confirmed" && status.confirmationStatus === "confirmed");
      if (!there) return "pending";
      // It got on and failed: the fee is spent and nothing moved
      return status.err ? "gone" : "final";
    };
    const first = judge(await this.statusOf(sent.id));
    if (first) return first;
    if (BigInt(await this.connection.getBlockHeight("finalized")) <= sent.expires) return "pending";
    // Past its time by the chain that stays. One more look, for the one that got on at the last moment.
    return judge(await this.statusOf(sent.id)) ?? "gone";
  }

  isAddress(text: string): boolean {
    try {
      return bs58.decode(text).length === 32 && !new PublicKey(text).equals(this.mint);
    } catch {
      return false;
    }
  }

  async treasury(): Promise<{ address: string; dollars: bigint; gas: bigint }> {
    const [info, lamports] = await Promise.all([
      this.connection.getAccountInfo(this.treasuryAccount, this.settings.settled),
      this.connection.getBalance(this.treasuryKey.publicKey, this.settings.settled),
    ]);
    return { address: this.treasuryKey.publicKey.toBase58(), dollars: this.held(info?.data, info?.owner), gas: BigInt(lamports) };
  }
}
