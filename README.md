# Phoenix on a post-quantum Solana cluster (edgenet)

Phoenix v1 CLOB deployed on edgenet (SIMD-0759 V2 transactions, ML-DSA-44 signatures), with a
tSOL/tUSDC market, an ML-DSA market maker and a swap UI.

| Path | What |
| --- | --- |
| `web/` | **Swap UI for Vercel** (set the Vercel project's Root Directory to `web`). Browser-held ML-DSA wallets, WASM signer, faucet function. See `web/README.md`. |
| `src/` | `pq-degod` CLI: ML-DSA keys, PQ-signed txs, `clob-*` market setup, `mm` market maker, `swap-ui` local server-signed UI |
| `phoenix/` | Phoenix v1 program source as deployed (program `Ew8wdBjVctCHTZLZ5GCQKMV2L86ikjNS1Nr9QMWuf2r6`) |
| `Dockerfile`, `compose.yaml` | Market maker container |

Keys live in `keys/` (git-ignored) and are never committed.
