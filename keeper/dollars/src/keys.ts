// The keys of the dollars: one seed phrase, and under it the treasury (place 0) and one deposit
// address a Dahba address on each chain (place 1 and up, the account's slot).

import { mnemonicToSeedSync, validateMnemonic } from "@scure/bip39";
import { wordlist } from "@scure/bip39/wordlists/english";
import { Keypair } from "@solana/web3.js";
import { HDKey as Slip10 } from "micro-key-producer/slip10.js";
import { HDKey, hdKeyToAccount, type HDAccount } from "viem/accounts";

export const TREASURY = 0n;

export class Keys {
  private readonly seed: Uint8Array;

  constructor(phrase: string) {
    const words = phrase.trim().split(/\s+/).join(" ");
    if (!validateMnemonic(words, wordlist)) {
      throw new Error("DOLLARS_PHRASE is not a seed phrase.");
    }
    this.seed = mnemonicToSeedSync(words);
  }

  /** The Solana key at a place: m/44'/501'/place'/0', as wallets derive it */
  solana(place: bigint): Keypair {
    const child = Slip10.fromMasterSeed(this.seed).derive(`m/44'/501'/${place}'/0'`);
    return Keypair.fromSeed(child.privateKey);
  }

  /** The EVM key at a place: m/44'/60'/0'/0/place */
  evm(place: bigint): HDAccount {
    return hdKeyToAccount(HDKey.fromMasterSeed(this.seed), { addressIndex: Number(place) });
  }
}
