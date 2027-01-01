// Creates the bridge config and wTT mint after `anchor deploy`. Run once per deployment,
// with the wallet that deployed the program (its upgrade authority).
//
//   ANCHOR_PROVIDER_URL  RPC endpoint, e.g. https://api.devnet.solana.com
//   ANCHOR_WALLET        path to the deployer keypair
//   RELAYER_PUBKEY       public key allowed to mint
//   MIN_TRANSFER / MAX_TRANSFER  whole wTT, default 1 / 10000; must match the Sepolia vault
import { readFileSync } from 'node:fs';
import * as anchor from '@anchor-lang/core';

const { AnchorProvider, BN, Program, web3 } = anchor.default ?? anchor;
const { PublicKey } = web3;

if (!process.env.RELAYER_PUBKEY) throw new Error('RELAYER_PUBKEY is not set');

const UNITS = new BN(1_000_000_000);
const limit = (name, fallback) => {
  const value = process.env[name] ?? fallback;
  if (!/^[1-9]\d*$/.test(value)) throw new Error(`${name} must be a positive whole number`);
  return new BN(value).mul(UNITS);
};

const idl = JSON.parse(readFileSync(new URL('../target/idl/axon_bridge.json', import.meta.url)));
const provider = AnchorProvider.env();
const program = new Program(idl, provider);
const pda = (seeds, owner = program.programId) => PublicKey.findProgramAddressSync(seeds, owner)[0];

const signature = await program.methods
  .initialize(
    new PublicKey(process.env.RELAYER_PUBKEY),
    limit('MIN_TRANSFER', '1'),
    limit('MAX_TRANSFER', '10000'),
  )
  .accountsPartial({
    admin: provider.wallet.publicKey,
    programData: pda(
      [program.programId.toBuffer()],
      new PublicKey('BPFLoaderUpgradeab1e11111111111111111111111'),
    ),
  })
  .rpc({ commitment: 'confirmed' });

console.log('program:  ', program.programId.toBase58());
console.log('config:   ', pda([Buffer.from('config')]).toBase58());
console.log('wTT mint: ', pda([Buffer.from('mint')]).toBase58());
console.log('signature:', signature);
