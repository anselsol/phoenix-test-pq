// Shared by the browser app and the faucet function: RPC, base58, Phoenix/SPL instruction builders.
import { RPC, PHOENIX, LOG_AUTHORITY, TOKEN, ATA_PROGRAM, SYSTEM } from './config.js';

const B58 = '123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz';
export function b58encode(bytes) {
  let n = 0n;
  for (const b of bytes) n = (n << 8n) | BigInt(b);
  let s = '';
  while (n > 0n) { s = B58[Number(n % 58n)] + s; n /= 58n; }
  for (const b of bytes) { if (b === 0) s = '1' + s; else break; }
  return s;
}
export function b58decode(s) {
  let n = 0n;
  for (const c of s) { const i = B58.indexOf(c); if (i < 0) throw new Error('bad base58'); n = n * 58n + BigInt(i); }
  const out = [];
  while (n > 0n) { out.unshift(Number(n & 255n)); n >>= 8n; }
  for (const c of s) { if (c === '1') out.unshift(0); else break; }
  return Uint8Array.from(out);
}
export const b64encode = u8 => { let s = ''; for (const b of u8) s += String.fromCharCode(b); return btoa(s); };
export const b64decode = s => Uint8Array.from(atob(s), c => c.charCodeAt(0));

export async function rpc(method, params) {
  const r = await fetch(RPC, { method: 'POST', headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ jsonrpc: '2.0', id: 1, method, params }) });
  const j = await r.json();
  if (j.error) throw new Error(`${method}: ${j.error.message}`);
  return j.result;
}
export const blockhash = async () => (await rpc('getLatestBlockhash', [{ commitment: 'confirmed' }])).value.blockhash;

const u64le = v => { const b = new Uint8Array(8); new DataView(b.buffer).setBigUint64(0, BigInt(v), true); return b; };
const cat = (...parts) => { const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0)); let o = 0; for (const p of parts) { out.set(p, o); o += p.length; } return out; };
const meta = (pubkey, isSigner, isWritable) => ({ pubkey, isSigner, isWritable });
const ix = (programId, accounts, data) => ({ programId, accounts, data: b64encode(data) });

export function tokenAmount(acct) {
  if (!acct) return 0n;
  const d = b64decode(acct.data[0]);
  return d.length >= 72 ? new DataView(d.buffer).getBigUint64(64, true) : 0n;
}

export function ataAddress(wasm, owner, mint) {
  return wasm.find_pda(JSON.stringify([owner, TOKEN, mint].map(a => b64encode(b58decode(a)))), ATA_PROGRAM);
}

export const createAtaIx = (payer, ata, owner, mint) => ix(ATA_PROGRAM, [
  meta(payer, true, true), meta(ata, false, true), meta(owner, false, false),
  meta(mint, false, false), meta(SYSTEM, false, false), meta(TOKEN, false, false)], Uint8Array.of(1));

export const transferSolIx = (from, to, lamports) =>
  ix(SYSTEM, [meta(from, true, true), meta(to, false, true)], cat(Uint8Array.of(2, 0, 0, 0), u64le(lamports)));

export const tokenTransferIx = (src, dst, owner, amount) =>
  ix(TOKEN, [meta(src, false, true), meta(dst, false, true), meta(owner, true, false)], cat(Uint8Array.of(3), u64le(amount)));

export const mintToIx = (mint, dst, authority, amount) =>
  ix(TOKEN, [meta(mint, false, true), meta(dst, false, true), meta(authority, true, false)], cat(Uint8Array.of(7), u64le(amount)));

/** Parse the fixed 576-byte Phoenix MarketHeader (phoenix/src/program/accounts.rs). */
export function parseMarket(address, d) {
  const v = new DataView(d.buffer, d.byteOffset);
  const key = o => b58encode(d.slice(o, o + 32));
  const STATUS = ['Uninitialized', 'Active', 'PostOnly', 'Paused', 'Closed', 'Tombstoned'];
  return {
    address, status: STATUS[Number(v.getBigUint64(8, true))] || 'Unknown',
    baseDecimals: v.getUint32(40, true), baseMint: key(48), baseVault: key(80), baseLotSize: v.getBigUint64(112, true),
    quoteDecimals: v.getUint32(120, true), quoteMint: key(128), quoteVault: key(160), quoteLotSize: v.getBigUint64(192, true),
  };
}

/** Phoenix Swap with an ImmediateOrCancel market order (no limit price). side: 'buy' pays quote, 'sell' pays base. */
export function phoenixSwapIx(m, trader, baseAta, quoteAta, side, amountIn, minOut) {
  amountIn = BigInt(amountIn); minOut = BigInt(minOut);
  let baseLots = 0n, quoteLots = 0n, minBase = 0n, minQuote = 0n;
  if (side === 'buy') { quoteLots = amountIn / m.quoteLotSize; minBase = minOut / m.baseLotSize; }
  else { baseLots = amountIn / m.baseLotSize; minQuote = minOut / m.quoteLotSize; }
  if (baseLots === 0n && quoteLots === 0n) throw new Error('amount is below one lot');
  const packet = cat(
    Uint8Array.of(0, 2, side === 'buy' ? 0 : 1, 0), // Swap, IOC, side, price_in_ticks: None
    u64le(baseLots), u64le(quoteLots), u64le(minBase), u64le(minQuote),
    Uint8Array.of(1, 0), new Uint8Array(16), // CancelProvide, match_limit None, client_order_id
    Uint8Array.of(0, 0, 0));                 // use_only_deposited_funds, last_valid_slot, last_valid_ts
  return ix(PHOENIX, [
    meta(PHOENIX, false, false), meta(LOG_AUTHORITY, false, false), meta(m.address, false, true),
    meta(trader, true, false), meta(baseAta, false, true), meta(quoteAta, false, true),
    meta(m.baseVault, false, true), meta(m.quoteVault, false, true), meta(TOKEN, false, false)], packet);
}

export async function simulate(tx, watch = []) {
  const r = await rpc('simulateTransaction', [tx, { encoding: 'base64', sigVerify: true, commitment: 'confirmed',
    ...(watch.length ? { accounts: { addresses: watch, encoding: 'base64' } } : {}) }]);
  return r.value;
}

/** Send, then poll until confirmed (30s). Returns { sig, slot }. */
export async function sendAndConfirm(tx) {
  const sig = await rpc('sendTransaction', [tx, { encoding: 'base64' }]);
  for (let i = 0; i < 60; i++) {
    await new Promise(r => setTimeout(r, 500));
    const s = (await rpc('getSignatureStatuses', [[sig], { searchTransactionHistory: true }])).value[0];
    if (s?.err) throw Object.assign(new Error('transaction failed: ' + JSON.stringify(s.err)), { sig });
    if (s && ['confirmed', 'finalized'].includes(s.confirmationStatus)) return { sig, slot: s.slot };
  }
  throw Object.assign(new Error('not confirmed after 30s'), { sig });
}
