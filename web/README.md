# Phoenix Swap (edgenet, post-quantum)

Static site + one Vercel function. Each visitor gets an ML-DSA-44 wallet generated and kept in
their browser (localStorage); swaps are signed in the browser by `public/pkg` (Rust → WASM, same
blueshift-gg/solana-sdk fork as the `pq-degod` CLI) and sent straight to https://edgenet.solana.com.

- `public/`: the app (`index.html`, `app.js`, `chain.js`, `config.js` = market/mint addresses)
- `api/faucet.js`: one drip (0.02 SOL, 5 tSOL, 500 tUSDC) per new wallet, signed with `FAUCET_SEED`
- `wasm/`: the signer crate; `./wasm/build.sh` rebuilds `public/pkg` (committed, so Vercel needs no Rust)
- `scripts/fund-faucet.mjs [--send]`: tops up the faucet key from the market/mint authority
- `scripts/dev.mjs`: local preview incl. the faucet: `FAUCET_SEED=<hex> npm run dev`

## Deploy

    cd web
    npx vercel login
    npx vercel link                       # project root = this web/ directory
    npx vercel env add FAUCET_SEED production   # paste the hex seed (see below)
    npx vercel --prod

Faucet seed as hex: `node -e "console.log(Buffer.from(JSON.parse(require('fs').readFileSync('../keys/faucet-seed.json'))).toString('hex'))"`

Faucet limits: once per wallet (refused if the wallet already has the tSOL/tUSDC token accounts)
and best-effort once per IP per 10 min (per warm instance, not global). No CAPTCHA, so a
determined script can drain it; refill with `scripts/fund-faucet.mjs --send`.
