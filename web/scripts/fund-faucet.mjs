// One-off: create keys/faucet-seed.json (if missing) and fund it from the market/mint authority
// (keys/ml-dsa-seed.json): SOL for drips + ATA rent, and freshly minted tSOL/tUSDC.
// Usage: node scripts/fund-faucet.mjs [--send]   (dry run = simulate only)
import { readFileSync, writeFileSync, existsSync } from 'node:fs';
import { randomBytes } from 'node:crypto';
import { initSync, address, sign_tx, find_pda } from '../public/pkg/pq_wasm.js';
import { LABELS } from '../public/config.js';
import { ataAddress, createAtaIx, transferSolIx, mintToIx, blockhash, simulate, sendAndConfirm, rpc } from '../public/chain.js';

initSync({ module: readFileSync(new URL('../public/pkg/pq_wasm_bg.wasm', import.meta.url)) });
const keys = new URL('../../keys/', import.meta.url).pathname;
const faucetPath = keys + 'faucet-seed.json';
if (!existsSync(faucetPath)) {
  writeFileSync(faucetPath, JSON.stringify([...randomBytes(32)]), { mode: 0o600 });
  console.log('wrote', faucetPath);
}
const hex = p => Buffer.from(JSON.parse(readFileSync(p))).toString('hex');
const auth = hex(keys + 'ml-dsa-seed.json'), faucetSeed = hex(faucetPath);
const authAddr = address(auth), faucet = address(faucetSeed);
const pq = { find_pda };
const mint = n => Object.keys(LABELS).find(k => LABELS[k] === n);
const [TSOL, TUSDC] = [mint('tSOL'), mint('tUSDC')];
const fA = ataAddress(pq, faucet, TSOL), fB = ataAddress(pq, faucet, TUSDC);

const ixs = [
  transferSolIx(authAddr, faucet, 4_000_000_000n),             // 4 SOL: ~200 drips at 0.02
  createAtaIx(authAddr, fA, faucet, TSOL),
  createAtaIx(authAddr, fB, faucet, TUSDC),
  mintToIx(TSOL, fA, authAddr, 1_000n * 10n ** 9n),             // 1,000 tSOL
  mintToIx(TUSDC, fB, authAddr, 100_000n * 10n ** 6n),          // 100,000 tUSDC
];
console.log('authority', authAddr, 'balance', (await rpc('getBalance', [authAddr])).value);
console.log('faucet   ', faucet);
const { tx, size } = JSON.parse(sign_tx(auth, JSON.stringify(ixs), await blockhash(), 200000));
const sim = await simulate(tx);
console.log('tx bytes', size, 'simulation err', JSON.stringify(sim.err));
if (sim.err) { console.log(sim.logs.join('\n')); process.exit(1); }
if (!process.argv.includes('--send')) { console.log('(dry run; add --send)'); process.exit(0); }
console.log('confirmed', await sendAndConfirm(tx));
console.log('\nSet this in Vercel as FAUCET_SEED (secret):\n  node -e "console.log(Buffer.from(JSON.parse(require(\'fs\').readFileSync(\'keys/faucet-seed.json\'))).toString(\'hex\'))"');
