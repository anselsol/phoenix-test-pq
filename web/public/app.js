import init, * as pq from './pkg/pq_wasm.js';
import { RPC, MARKETS, LABELS } from './config.js';
import { inventory } from './inventory.js';
import { rpc, blockhash, b64decode, tokenAmount, ataAddress, createAtaIx, parseMarket, phoenixSwapIx, simulate, sendAndConfirm } from './chain.js';

const $ = id => document.getElementById(id);
const SEED_KEY = 'pq-swap-seed';
let seed, me, markets = [], mkt = null, side = 'sell', bal = null, lastQuote = null, quoteSeq = 0, timer = null;

// ---------------------------------------------------------------- wallet
function newSeed() {
  const b = crypto.getRandomValues(new Uint8Array(32));
  return [...b].map(x => x.toString(16).padStart(2, '0')).join('');
}
function loadWallet() {
  seed = localStorage.getItem(SEED_KEY);
  if (!seed) { seed = newSeed(); localStorage.setItem(SEED_KEY, seed); }
  me = pq.address(seed);
  $('addr').textContent = me;
}
$('export').onclick = () => prompt('Your ML-DSA-44 seed (hex). Anyone with it controls this wallet:', seed);
$('import').onclick = () => {
  const s = prompt('Paste a 32-byte ML-DSA seed (64 hex chars). This replaces the current wallet.');
  if (!s) return;
  try { pq.address(s.trim()); } catch (e) { return setMsg('Invalid seed: ' + e.message, 'bad'); }
  localStorage.setItem(SEED_KEY, s.trim()); loadWallet(); bal = null; refresh().then(() => loadInventory());
};
$('faucet').onclick = async () => {
  setMsg('Requesting test tokens…');
  try {
    const r = await (await fetch('/api/faucet', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ address: me }) })).json();
    if (!r.ok) return setMsg(r.err, 'bad');
    setMsg(link('Faucet sent tokens: ', r.sig), 'ok');
    refresh().then(() => loadInventory());
  } catch (e) { setMsg('Faucet unavailable: ' + e.message, 'bad'); }
};

// ---------------------------------------------------------------- amounts
function toAtoms(str, dec) {
  str = (str || '').trim();
  if (!/^\d*\.?\d*$/.test(str) || str === '' || str === '.') return null;
  const [i, f = ''] = str.split('.');
  if (f.length > dec) return null;
  return BigInt(i || '0') * 10n ** BigInt(dec) + BigInt((f + '0'.repeat(dec)).slice(0, dec) || '0');
}
function fromAtoms(a, dec) {
  a = BigInt(a); const p = 10n ** BigInt(dec);
  const f = (a % p).toString().padStart(dec, '0').replace(/0+$/, '');
  return (a / p).toString() + (f ? '.' + f : '');
}
const sym = mint => LABELS[mint] || mint.slice(0, 4) + '…';
const inDec  = () => side === 'sell' ? mkt.baseDecimals : mkt.quoteDecimals;
const outDec = () => side === 'sell' ? mkt.quoteDecimals : mkt.baseDecimals;
const inSym  = () => sym(side === 'sell' ? mkt.baseMint : mkt.quoteMint);
const outSym = () => sym(side === 'sell' ? mkt.quoteMint : mkt.baseMint);

function link(prefix, sig) {
  const span = document.createElement('span');
  const a = document.createElement('a');
  a.href = `https://explorer.solana.com/tx/${sig}?cluster=custom&customUrl=${encodeURIComponent(RPC)}`;
  a.target = '_blank'; a.rel = 'noopener'; a.textContent = sig.slice(0, 20) + '…';
  span.append(prefix, a); return span;
}
function setMsg(content, cls = '', logs) {
  const el = $('msg'); el.className = 'msg ' + cls; el.innerHTML = ''; el.append(content);
  if (logs && logs.length) {
    const d = document.createElement('details'); d.innerHTML = '<summary>program logs</summary>';
    const pre = document.createElement('pre'); pre.textContent = logs.slice(-40).join('\n'); d.append(pre); el.append(d);
  }
}

// ---------------------------------------------------------------- chain state
async function loadMarkets() {
  const r = await rpc('getMultipleAccounts', [MARKETS, { encoding: 'base64' }]);
  markets = r.value.map((a, i) => a && parseMarket(MARKETS[i], b64decode(a.data[0]))).filter(Boolean);
  const sel = $('market'); sel.innerHTML = '';
  for (const m of markets) {
    const o = document.createElement('option'); o.value = m.address;
    o.textContent = `${sym(m.baseMint)}/${sym(m.quoteMint)} · ${m.address.slice(0, 8)}… (${m.status})`; sel.append(o);
  }
  if (!markets.length) sel.innerHTML = '<option>Market not found on edgenet</option>';
  mkt = markets[0] || null;
}
const atas = () => [ataAddress(pq, me, mkt.baseMint), ataAddress(pq, me, mkt.quoteMint)];

async function refresh() {
  if (!mkt) return;
  const [baseAta, quoteAta] = atas();
  const [sol, accts] = await Promise.all([rpc('getBalance', [me]), rpc('getMultipleAccounts', [[baseAta, quoteAta], { encoding: 'base64' }])]);
  bal = { sol: BigInt(sol.value), base: tokenAmount(accts.value[0]), quote: tokenAmount(accts.value[1]) };
  render();
}
function render() {
  $('sol').textContent = bal ? fromAtoms(bal.sol, 9) : '–';
  if (!mkt) return;
  $('tokIn').textContent = inSym(); $('tokOut').textContent = outSym(); $('status').textContent = mkt.status;
  if (bal) {
    $('balIn').textContent = fromAtoms(side === 'sell' ? bal.base : bal.quote, inDec());
    $('balOut').textContent = fromAtoms(side === 'sell' ? bal.quote : bal.base, outDec());
  }
  if (bal && bal.sol === 0n) setMsg('New wallet: click “get test tokens” to receive SOL for fees plus tSOL and tUSDC.');
}

// ---------------------------------------------------------------- quote & swap
async function buildTx(amountIn, minOut) {
  const [baseAta, quoteAta] = atas();
  const ixs = [
    createAtaIx(me, baseAta, me, mkt.baseMint),
    createAtaIx(me, quoteAta, me, mkt.quoteMint),
    phoenixSwapIx(mkt, me, baseAta, quoteAta, side, amountIn, minOut),
  ];
  return { ...JSON.parse(pq.sign_tx(seed, JSON.stringify(ixs), await blockhash(), 400000)), baseAta, quoteAta };
}

function resetQuote(label) {
  lastQuote = null; $('out').value = ''; $('price').textContent = '–'; $('minOut').textContent = '–';
  $('go').disabled = true; $('go').textContent = label;
}
function scheduleQuote() {
  clearTimeout(timer);
  if (!mkt) return;
  const atoms = toAtoms($('amount').value, inDec());
  if (!atoms) return resetQuote('Enter an amount');
  resetQuote('Quoting…');
  timer = setTimeout(() => runQuote(atoms).catch(e => { resetQuote('Error'); setMsg(e.message, 'bad'); }), 350);
}
async function runQuote(atoms) {
  const seq = ++quoteSeq;
  if (!bal) await refresh();
  if (bal.sol === 0n) return resetQuote('Get test tokens first');
  const tx = await buildTx(atoms, 0);
  const sim = await simulate(tx.tx, [tx.baseAta, tx.quoteAta]);
  if (seq !== quoteSeq) return;
  if (sim.err) {
    const poor = (sim.logs || []).some(l => l.includes('insufficient funds'));
    resetQuote(poor ? `Insufficient ${inSym()}` : 'No route');
    return setMsg(poor ? `Not enough ${inSym()} in your wallet.` : 'Quote failed: ' + JSON.stringify(sim.err), poor ? '' : 'bad', sim.logs);
  }
  setMsg('');
  const post = sim.accounts.map(tokenAmount);
  const pre = [bal.base, bal.quote];
  const [inI, outI] = side === 'buy' ? [1, 0] : [0, 1];
  const spent = pre[inI] - post[inI], received = post[outI] - pre[outI];
  if (received <= 0n) return resetQuote('No liquidity');
  lastQuote = { atoms, out: received };
  $('out').value = fromAtoms(received, outDec());
  const inU = Number(spent) / 10 ** inDec(), outU = Number(received) / 10 ** outDec();
  const px = side === 'sell' ? outU / inU : inU / outU;
  $('price').textContent = `${px.toPrecision(6)} ${sym(mkt.quoteMint)} / ${sym(mkt.baseMint)}`;
  if (spent < atoms) setMsg(`Only ${fromAtoms(spent, inDec())} ${inSym()} fills at current depth.`);
  updateMin();
  $('go').disabled = false; $('go').textContent = side === 'sell' ? `Sell ${inSym()}` : `Buy ${outSym()}`;
}
function minOutAtoms() {
  const s = Math.min(Math.max(parseFloat($('slip').value) || 0, 0), 50);
  return lastQuote.out * BigInt(Math.round((100 - s) * 100)) / 10000n;
}
function updateMin() { if (lastQuote) $('minOut').textContent = `${fromAtoms(minOutAtoms(), outDec())} ${outSym()}`; }

async function doSwap() {
  if (!lastQuote) return;
  $('go').disabled = true; $('go').textContent = 'Signing (ML-DSA) & sending…'; setMsg('');
  try {
    const tx = await buildTx(lastQuote.atoms, minOutAtoms());
    const sim = await simulate(tx.tx);
    if (sim.err) throw Object.assign(new Error('simulation failed: ' + JSON.stringify(sim.err)), { logs: sim.logs });
    const r = await sendAndConfirm(tx.tx);
    setMsg(link(`Confirmed in slot ${r.slot}: `, r.sig), 'ok');
    $('amount').value = ''; resetQuote('Enter an amount');
  } catch (e) {
    setMsg('Swap failed: ' + e.message, 'bad', e.logs);
    scheduleQuote();
  }
  refresh().then(() => loadInventory());
}

// ---------------------------------------------------------------- inventory (side panel)
let invSeq = 0;
async function loadInventory(rescan = true) {
  const seq = ++invSeq;
  $('invNote').textContent = rescan ? 'Scanning wallet history…' : '';
  try {
    const list = await inventory(pq, me, { rescan });
    if (seq !== invSeq) return;
    renderInventory(list);
    $('invNote').textContent = `${list.length + 1} item${list.length ? 's' : ''} · found from on-chain history`;
  } catch (e) { if (seq === invSeq) $('invNote').textContent = 'Inventory unavailable: ' + e.message; }
}
function slot({ icon, iconCls, symbol, sub, qty, title, onClick }) {
  const li = document.createElement('li');
  const b = document.createElement('button'); b.className = 'slot'; b.type = 'button'; b.title = title || '';
  const ico = document.createElement('span'); ico.className = 'ico ' + (iconCls || ''); ico.textContent = icon;
  const mid = document.createElement('span'); mid.className = 'nm';
  const sy = document.createElement('b'); sy.textContent = symbol;
  const sm = document.createElement('small'); sm.textContent = sub;
  mid.append(sy, sm);
  const q = document.createElement('span'); q.className = 'qty'; q.textContent = qty;
  b.append(ico, mid, q); if (onClick) b.onclick = onClick; li.append(b); return li;
}
function renderInventory(list) {
  const ul = $('inv'); ul.innerHTML = '';
  ul.append(slot({ icon: 'SOL', iconCls: 'sol', symbol: 'SOL', sub: 'native · pays fees', qty: bal ? fromAtoms(bal.sol, 9) : '–' }));
  for (const t of list) {
    ul.append(slot({
      icon: t.nft ? 'NFT' : t.symbol.replace(/[^A-Za-z0-9]/g, '').slice(0, 4) || '?',
      iconCls: t.nft ? 'nft' : t.known ? '' : 'other',
      symbol: t.symbol, sub: `${t.name} · ${t.mint.slice(0, 4)}…${t.mint.slice(-4)}`, qty: t.amount,
      title: `Mint ${t.mint} (click to copy)`,
      onClick: async () => {
        try { await navigator.clipboard.writeText(t.mint); setMsg(`Copied ${t.symbol} mint: ${t.mint}`, 'ok'); }
        catch { setMsg(`${t.symbol} mint: ${t.mint}`); }
      },
    }));
  }
}
$('invRefresh').onclick = () => refresh().then(() => loadInventory());

$('market').onchange = e => { mkt = markets.find(m => m.address === e.target.value); bal = null; refresh(); scheduleQuote(); };
$('flip').onclick = () => { side = side === 'sell' ? 'buy' : 'sell'; $('amount').value = $('out').value; render(); scheduleQuote(); };
$('amount').oninput = scheduleQuote;
$('slip').oninput = updateMin;
$('max').onclick = () => { if (mkt && bal) { $('amount').value = fromAtoms(side === 'sell' ? bal.base : bal.quote, inDec()); scheduleQuote(); } };
$('go').onclick = doSwap;

// Reduced motion: keep the still poster and don't fetch the background video at all.
const bgVideo = document.querySelector('.scene video');
if (bgVideo && matchMedia('(prefers-reduced-motion: reduce)').matches) {
  bgVideo.removeAttribute('autoplay'); bgVideo.pause(); bgVideo.removeAttribute('src');
  bgVideo.querySelector('source')?.remove(); bgVideo.load();
}

await init();
loadWallet();
try { await loadMarkets(); await refresh(); resetQuote('Enter an amount'); loadInventory(); }
catch (e) { setMsg('Could not reach edgenet: ' + e.message, 'bad'); }
