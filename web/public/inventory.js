// Wallet inventory: every token the wallet holds or has held.
// Edgenet's RPC has no getTokenAccountsByOwner, so mints are discovered from the wallet's own
// transaction history (pre/post token balances), cached per wallet in localStorage, then
// priced up with getMultipleAccounts(jsonParsed) on the derived associated token accounts.
import { rpc, b58decode, b64encode } from './chain.js';
import { LABELS, TOKEN, ATA_PROGRAM } from './config.js';

const TOKEN_2022 = 'TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb';
const HISTORY_LIMIT = 100;   // newest signatures scanned per pass
const PARALLEL = 4;

const cacheKey = owner => 'pq-inv-v1-' + owner;
function loadCache(owner) {
  try { return JSON.parse(localStorage.getItem(cacheKey(owner))) || { mints: {}, lastSig: null }; }
  catch { return { mints: {}, lastSig: null }; }
}
const saveCache = (owner, c) => { try { localStorage.setItem(cacheKey(owner), JSON.stringify(c)); } catch {} };

const ata = (wasm, owner, mint, program) =>
  wasm.find_pda(JSON.stringify([owner, program, mint].map(a => b64encode(b58decode(a)))), ATA_PROGRAM);

async function pool(items, n, fn) {
  const out = []; let i = 0;
  await Promise.all(Array.from({ length: Math.min(n, items.length) }, async () => {
    while (i < items.length) { const k = i++; out[k] = await fn(items[k]).catch(() => null); }
  }));
  return out;
}

/** Pull new signatures since the last scan and record every mint this wallet's token accounts touched. */
async function discover(owner, cache) {
  const opts = { limit: HISTORY_LIMIT, ...(cache.lastSig ? { until: cache.lastSig } : {}) };
  const sigs = (await rpc('getSignaturesForAddress', [owner, opts])) || [];
  if (!sigs.length) return;
  const txs = await pool(sigs, PARALLEL, s =>
    rpc('getTransaction', [s.signature, { encoding: 'json', maxSupportedTransactionVersion: 2, commitment: 'confirmed' }]));
  for (const tx of txs) {
    const m = tx?.meta;
    for (const b of [...(m?.preTokenBalances || []), ...(m?.postTokenBalances || [])]) {
      if (b.owner === owner && b.mint) cache.mints[b.mint] = b.programId || TOKEN;
    }
  }
  cache.lastSig = sigs[0].signature;
}

function metadataOf(mintInfo) {
  const ext = mintInfo?.extensions || [];
  const md = ext.find(e => e.extension === 'tokenMetadata')?.state;
  return md ? { name: md.name?.trim(), symbol: md.symbol?.trim() } : {};
}

/**
 * Returns [{ mint, program, symbol, name, amount (string, ui), raw (bigint), decimals, known }]
 * sorted: known market tokens first, then by balance. `rescan` reads new history first.
 */
export async function inventory(wasm, owner, { rescan = true } = {}) {
  const cache = loadCache(owner);
  for (const mint of Object.keys(LABELS)) cache.mints[mint] ??= TOKEN;
  if (rescan) { await discover(owner, cache).catch(() => {}); saveCache(owner, cache); }

  const entries = Object.entries(cache.mints).map(([mint, program]) => ({ mint, program, account: ata(wasm, owner, mint, program) }));
  if (!entries.length) return [];
  const keys = [...entries.map(e => e.account), ...entries.map(e => e.mint)];
  const accts = [];
  for (let i = 0; i < keys.length; i += 100) {
    accts.push(...(await rpc('getMultipleAccounts', [keys.slice(i, i + 100), { encoding: 'jsonParsed' }])).value);
  }
  const n = entries.length;
  return entries.map((e, i) => {
    const tok = accts[i]?.data?.parsed?.info?.tokenAmount;
    const mintInfo = accts[n + i]?.data?.parsed?.info;
    const md = metadataOf(mintInfo);
    const decimals = tok?.decimals ?? mintInfo?.decimals ?? 0;
    return {
      ...e,
      known: e.mint in LABELS,
      symbol: LABELS[e.mint] || md.symbol || e.mint.slice(0, 4) + '…',
      name: md.name || (e.mint in LABELS ? 'edgenet test token' : e.program === TOKEN_2022 ? 'Token-2022' : 'SPL token'),
      raw: BigInt(tok?.amount ?? 0),
      amount: tok?.uiAmountString ?? '0',
      decimals,
      nft: decimals === 0 && mintInfo?.supply === '1',
    };
  })
  .filter(t => t.known || t.raw > 0n)
  .sort((a, b) => (b.known - a.known) || Number(b.raw * 1000n / 10n ** BigInt(b.decimals) - a.raw * 1000n / 10n ** BigInt(a.decimals)));
}
