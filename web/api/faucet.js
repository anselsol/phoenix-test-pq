// Vercel function: one drip of SOL (fees) + tSOL + tUSDC per new wallet, signed with ML-DSA-44.
// Env: FAUCET_SEED (hex, 32 bytes; a dedicated key, never the market/mint authority),
//      DRIP_LAMPORTS (default 0.02 SOL), DRIP_TSOL (default 5 tSOL), DRIP_TUSDC (default 500 tUSDC).
import { readFileSync } from 'node:fs';
import { initSync, address as pqAddress, sign_tx, find_pda } from '../public/pkg/pq_wasm.js';
import { LABELS } from '../public/config.js';
import { rpc, blockhash, b58decode, ataAddress, createAtaIx, transferSolIx, tokenTransferIx, simulate, sendAndConfirm } from '../public/chain.js';

initSync({ module: readFileSync(new URL('../public/pkg/pq_wasm_bg.wasm', import.meta.url)) });
const pq = { find_pda };

const mintOf = name => Object.keys(LABELS).find(k => LABELS[k] === name);
const TSOL = mintOf('tSOL'), TUSDC = mintOf('tUSDC');
const DRIP_LAMPORTS = BigInt(process.env.DRIP_LAMPORTS || 20_000_000);
const DRIP_TSOL = BigInt(process.env.DRIP_TSOL || 5_000_000_000);   // 9 decimals
const DRIP_TUSDC = BigInt(process.env.DRIP_TUSDC || 500_000_000);   // 6 decimals

// Best effort: per warm instance only. The on-chain "already funded" check below is the real limit.
const IP_WINDOW_MS = 10 * 60 * 1000;
const lastByIp = new Map();

const reply = (res, code, body) => res.status(code).json(body);

export default async function handler(req, res) {
  if (req.method !== 'POST') return reply(res, 405, { ok: false, err: 'POST only' });
  const seed = process.env.FAUCET_SEED;
  if (!seed) return reply(res, 503, { ok: false, err: 'faucet not configured' });

  const ip = String(req.headers['x-forwarded-for'] || '').split(',')[0].trim() || 'unknown';
  const now = Date.now();
  if (now - (lastByIp.get(ip) || 0) < IP_WINDOW_MS) return reply(res, 429, { ok: false, err: 'The faucet is empty for now, try again later.' });

  const to = typeof req.body?.address === 'string' ? req.body.address.trim() : '';
  try { if (b58decode(to).length !== 32) throw 0; } catch { return reply(res, 400, { ok: false, err: 'invalid address' }); }

  try {
    const faucet = pqAddress(seed);
    const toTsol = ataAddress(pq, to, TSOL), toTusdc = ataAddress(pq, to, TUSDC);
    const existing = await rpc('getMultipleAccounts', [[toTsol, toTusdc], { encoding: 'base64', dataSlice: { offset: 0, length: 0 } }]);
    if (existing.value.some(Boolean)) return reply(res, 409, { ok: false, err: 'this wallet was already funded' });

    const ixs = [
      transferSolIx(faucet, to, DRIP_LAMPORTS),
      createAtaIx(faucet, toTsol, to, TSOL),
      createAtaIx(faucet, toTusdc, to, TUSDC),
      tokenTransferIx(ataAddress(pq, faucet, TSOL), toTsol, faucet, DRIP_TSOL),
      tokenTransferIx(ataAddress(pq, faucet, TUSDC), toTusdc, faucet, DRIP_TUSDC),
    ];
    const tx = JSON.parse(sign_tx(seed, JSON.stringify(ixs), await blockhash(), 200000)).tx;
    const sim = await simulate(tx);
    if (sim.err) {
      const empty = (sim.logs || []).some(l => l.includes('insufficient'));
      return reply(res, 503, { ok: false, err: empty ? 'faucet is empty' : 'simulation failed: ' + JSON.stringify(sim.err) });
    }
    lastByIp.set(ip, now);
    const { sig, slot } = await sendAndConfirm(tx);
    return reply(res, 200, { ok: true, sig, slot });
  } catch (e) {
    return reply(res, 500, { ok: false, err: e.message });
  }
}
