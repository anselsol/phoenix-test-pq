//! Minimal local swap UI for Phoenix markets on edgenet.
//!
//! Browser wallets cannot sign ML-DSA-44 V2 transactions, so this serves a page on
//! 127.0.0.1 and signs IOC swaps server-side with `keys/ml-dsa-seed.json`.
//! Env: SWAP_BIND, SWAP_ALLOWED_HOSTS (comma list of Host values), SWAP_KEY_PATH,
//! MARKET_AUTHORITY (base58; default market/mints derive from it), PHOENIX_MARKETS, PHOENIX_PROGRAM.
//! Quotes are exact: the swap is simulated and the trader's token balances diffed.

use {
    crate::{latest_blockhash, load_keypair_from, rpc, ATA_PROGRAM, EDGENET, SYSTEM},
    anyhow::{anyhow, bail, Context, Result},
    base64::{prelude::BASE64_STANDARD, Engine},
    serde_json::{json, Value},
    solana_address::Address,
    solana_instruction::{AccountMeta, Instruction},
    solana_message::{v1, VersionedMessage},
    solana_ml_dsa_keypair::MlDsa44Keypair,
    solana_transaction::versioned::VersionedTransaction,
    std::{io::Read, str::FromStr},
    tiny_http::{Header, Method, Request, Response, Server},
};

const PAGE: &str = include_str!("../ui/swap.html");
const TOKEN: Address = Address::from_str_const("TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA");
const WSOL: Address = Address::from_str_const("So11111111111111111111111111111111111111112");
const DEFAULT_PHOENIX: &str = "Ew8wdBjVctCHTZLZ5GCQKMV2L86ikjNS1Nr9QMWuf2r6";

struct Ctx {
    kp: MlDsa44Keypair,
    program: Address,
    log_authority: Address,
    market_discriminant: [u8; 8],
    labels: Vec<(Address, &'static str)>,
    markets: Vec<Address>,
}

#[derive(Clone)]
struct Market {
    address: Address,
    base_mint: Address,
    quote_mint: Address,
    base_vault: Address,
    quote_vault: Address,
    base_decimals: u32,
    quote_decimals: u32,
    base_lot_size: u64,
    quote_lot_size: u64,
    status: u64,
}

fn addr_at(d: &[u8], off: usize) -> Address {
    Address::new_from_array(d[off..off + 32].try_into().unwrap())
}
fn u64_at(d: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(d[off..off + 8].try_into().unwrap())
}
fn u32_at(d: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(d[off..off + 4].try_into().unwrap())
}

impl Market {
    /// Parse the fixed 576-byte `MarketHeader` (repr(C), see phoenix/src/program/accounts.rs).
    fn parse(address: Address, d: &[u8]) -> Result<Self> {
        if d.len() < 576 {
            bail!("account too small for a Phoenix market");
        }
        Ok(Market {
            address,
            status: u64_at(d, 8),
            base_decimals: u32_at(d, 40),
            base_mint: addr_at(d, 48),
            base_vault: addr_at(d, 80),
            base_lot_size: u64_at(d, 112),
            quote_decimals: u32_at(d, 120),
            quote_mint: addr_at(d, 128),
            quote_vault: addr_at(d, 160),
            quote_lot_size: u64_at(d, 192),
        })
    }

    fn to_json(&self) -> Value {
        json!({
            "address": self.address.to_string(),
            "baseMint": self.base_mint.to_string(), "quoteMint": self.quote_mint.to_string(),
            "baseDecimals": self.base_decimals, "quoteDecimals": self.quote_decimals,
            "baseLotSize": self.base_lot_size, "quoteLotSize": self.quote_lot_size,
            "status": status_name(self.status),
        })
    }

    fn to_json_labeled(&self, ctx: &Ctx) -> Value {
        let mut v = self.to_json();
        v["baseSymbol"] = symbol(ctx, &self.base_mint).into();
        v["quoteSymbol"] = symbol(ctx, &self.quote_mint).into();
        v
    }
}

fn status_name(s: u64) -> &'static str {
    match s {
        0 => "Uninitialized",
        1 => "Active",
        2 => "PostOnly",
        3 => "Paused",
        4 => "Closed",
        5 => "Tombstoned",
        _ => "Unknown",
    }
}

fn symbol(ctx: &Ctx, mint: &Address) -> String {
    if let Some((_, l)) = ctx.labels.iter().find(|(a, _)| a == mint) {
        (*l).into()
    } else if *mint == WSOL {
        "SOL".into()
    } else {
        let s = mint.to_string();
        format!("{}…", &s[..4])
    }
}

fn ata(owner: &Address, mint: &Address) -> Address {
    Address::find_program_address(&[owner.as_ref(), TOKEN.as_ref(), mint.as_ref()], &ATA_PROGRAM).0
}

// ---------------------------------------------------------------- rpc helpers

fn get_market(ctx: &Ctx, address: &Address) -> Result<Market> {
    let r = rpc(EDGENET, "getAccountInfo", json!([address.to_string(), {"encoding":"base64"}]))?;
    let v = &r["value"];
    if v.is_null() {
        bail!("market {address} not found");
    }
    if v["owner"].as_str() != Some(&ctx.program.to_string()) {
        bail!("{address} is not owned by the Phoenix program {}", ctx.program);
    }
    let data = BASE64_STANDARD.decode(v["data"][0].as_str().context("data")?)?;
    if data[..8] != ctx.market_discriminant {
        bail!("{address} is not a Phoenix market");
    }
    Market::parse(*address, &data)
}

/// Edgenet RPC has no getProgramAccounts, so markets come from a known list:
/// the CLOB setup's deterministic market plus any in `PHOENIX_MARKETS` (comma separated).
fn list_markets(ctx: &Ctx) -> Result<Vec<Market>> {
    let mut out = vec![];
    for addr in &ctx.markets {
        match get_market(ctx, addr) {
            Ok(m) => out.push(m),
            Err(e) => eprintln!("skip market {addr}: {e:#}"),
        }
    }
    Ok(out)
}

/// SPL token amount of each account (0 if missing).
fn token_amounts(addrs: &[Address]) -> Result<Vec<u64>> {
    let keys: Vec<String> = addrs.iter().map(|a| a.to_string()).collect();
    let r = rpc(EDGENET, "getMultipleAccounts", json!([keys, {"encoding":"base64"}]))?;
    Ok(r["value"].as_array().context("accounts")?.iter().map(parse_token_amount).collect())
}

fn parse_token_amount(v: &Value) -> u64 {
    if v.is_null() {
        return 0;
    }
    let b64 = v["data"][0].as_str().unwrap_or_default();
    match BASE64_STANDARD.decode(b64) {
        Ok(d) if d.len() >= 72 => u64_at(&d, 64),
        _ => 0,
    }
}

fn lamports(addr: &Address) -> Result<u64> {
    rpc(EDGENET, "getBalance", json!([addr.to_string()]))?["value"].as_u64().context("balance")
}

// ---------------------------------------------------------------- swap tx

#[derive(Clone, Copy, PartialEq)]
enum Side {
    Buy,  // pay quote, receive base (Phoenix Bid)
    Sell, // pay base, receive quote (Phoenix Ask)
}

/// Borsh `OrderPacket::ImmediateOrCancel` with no limit price (market order).
fn ioc_packet(side: Side, base_lots: u64, quote_lots: u64, min_base: u64, min_quote: u64) -> Vec<u8> {
    let mut d = vec![2u8]; // ImmediateOrCancel
    d.push(if side == Side::Buy { 0 } else { 1 });
    d.push(0); // price_in_ticks: None
    for v in [base_lots, quote_lots, min_base, min_quote] {
        d.extend_from_slice(&v.to_le_bytes());
    }
    d.push(1); // SelfTradeBehavior::CancelProvide
    d.push(0); // match_limit: None
    d.extend_from_slice(&0u128.to_le_bytes()); // client_order_id
    d.push(0); // use_only_deposited_funds
    d.push(0); // last_valid_slot: None
    d.push(0); // last_valid_unix_timestamp_in_seconds: None
    d
}

struct Plan {
    ixs: Vec<Instruction>,
    base_ata: Address,
    quote_ata: Address,
    wrapped: u64,
}

/// `amount_in` and `min_out` are in atoms of the input / output token.
fn build_swap(ctx: &Ctx, m: &Market, side: Side, amount_in: u64, min_out: u64, unwrap: bool) -> Result<Plan> {
    let trader = ctx.kp.address();
    let base_ata = ata(&trader, &m.base_mint);
    let quote_ata = ata(&trader, &m.quote_mint);
    let mut ixs = vec![];

    for (acct, mint) in [(base_ata, m.base_mint), (quote_ata, m.quote_mint)] {
        ixs.push(Instruction::new_with_bytes(
            ATA_PROGRAM,
            &[1], // CreateIdempotent
            vec![
                AccountMeta::new(trader, true),
                AccountMeta::new(acct, false),
                AccountMeta::new_readonly(trader, false),
                AccountMeta::new_readonly(mint, false),
                AccountMeta::new_readonly(SYSTEM, false),
                AccountMeta::new_readonly(TOKEN, false),
            ],
        ));
    }

    let (in_mint, in_ata) = match side {
        Side::Buy => (m.quote_mint, quote_ata),
        Side::Sell => (m.base_mint, base_ata),
    };
    let mut wrapped = 0;
    if in_mint == WSOL {
        let mut d = vec![2, 0, 0, 0];
        d.extend_from_slice(&amount_in.to_le_bytes());
        ixs.push(Instruction::new_with_bytes(
            SYSTEM,
            &d,
            vec![AccountMeta::new(trader, true), AccountMeta::new(in_ata, false)],
        ));
        ixs.push(Instruction::new_with_bytes(TOKEN, &[17], vec![AccountMeta::new(in_ata, false)])); // SyncNative
        wrapped = amount_in;
    }

    let packet = match side {
        Side::Buy => {
            let lots = amount_in / m.quote_lot_size;
            if lots == 0 {
                bail!("amount below one quote lot");
            }
            ioc_packet(side, 0, lots, min_out / m.base_lot_size, 0)
        }
        Side::Sell => {
            let lots = amount_in / m.base_lot_size;
            if lots == 0 {
                bail!("amount below one base lot");
            }
            ioc_packet(side, lots, 0, 0, min_out / m.quote_lot_size)
        }
    };
    let mut data = vec![0u8]; // PhoenixInstruction::Swap
    data.extend_from_slice(&packet);
    ixs.push(Instruction::new_with_bytes(
        ctx.program,
        &data,
        vec![
            AccountMeta::new_readonly(ctx.program, false),
            AccountMeta::new_readonly(ctx.log_authority, false),
            AccountMeta::new(m.address, false),
            AccountMeta::new_readonly(trader, true),
            AccountMeta::new(base_ata, false),
            AccountMeta::new(quote_ata, false),
            AccountMeta::new(m.base_vault, false),
            AccountMeta::new(m.quote_vault, false),
            AccountMeta::new_readonly(TOKEN, false),
        ],
    ));

    // Unwrap wSOL back to native SOL after a real swap.
    if unwrap {
        for acct in [(m.base_mint == WSOL).then_some(base_ata), (m.quote_mint == WSOL).then_some(quote_ata)]
            .into_iter()
            .flatten()
        {
            ixs.push(Instruction::new_with_bytes(
                TOKEN,
                &[9], // CloseAccount
                vec![AccountMeta::new(acct, false), AccountMeta::new(trader, false), AccountMeta::new_readonly(trader, true)],
            ));
        }
    }
    Ok(Plan { ixs, base_ata, quote_ata, wrapped })
}

fn sign(kp: &MlDsa44Keypair, ixs: &[Instruction]) -> Result<(String, String)> {
    let config = v1::TransactionConfig::empty()
        .with_compute_unit_limit(400_000)
        .with_loaded_accounts_data_size_limit(16 * 1024 * 1024);
    let message = v1::Message::try_compile_with_config(&kp.address(), ixs, latest_blockhash()?, config)?;
    let tx = VersionedTransaction::try_new_typed(VersionedMessage::V2(message), &[kp])?;
    let wire = wincode::serialize(&tx)?;
    if wire.len() > 8192 {
        bail!("transaction too large ({} bytes)", wire.len());
    }
    Ok((BASE64_STANDARD.encode(&wire), solana_transaction::txid::to_hex(&tx.txid())))
}

struct SimResult {
    err: Value,
    logs: Vec<String>,
    post: Vec<u64>,
}

fn simulate(encoded: &str, watch: &[Address]) -> Result<SimResult> {
    let keys: Vec<String> = watch.iter().map(|a| a.to_string()).collect();
    let sim = rpc(
        EDGENET,
        "simulateTransaction",
        json!([encoded, {"encoding":"base64","sigVerify":true,"commitment":"confirmed",
                         "accounts":{"addresses":keys,"encoding":"base64"}}]),
    )?;
    let v = &sim["value"];
    let logs = v["logs"].as_array().into_iter().flatten().filter_map(|l| l.as_str().map(String::from)).collect();
    let post = v["accounts"].as_array().map(|a| a.iter().map(parse_token_amount).collect()).unwrap_or_default();
    Ok(SimResult { err: v["err"].clone(), logs, post })
}

fn short_logs(logs: &[String]) -> Vec<&String> {
    let v: Vec<&String> = logs.iter().filter(|l| !l.contains("consumed") && !l.contains("units remaining")).collect();
    v[v.len().saturating_sub(40)..].to_vec()
}

/// Simulate the swap (no unwrap) and report exact in/out from balance diffs.
fn quote(ctx: &Ctx, m: &Market, side: Side, amount_in: u64) -> Result<Value> {
    let plan = build_swap(ctx, m, side, amount_in, 0, false)?;
    let watch = [plan.base_ata, plan.quote_ata];
    let pre = token_amounts(&watch)?;
    let (encoded, _) = sign(&ctx.kp, &plan.ixs)?;
    let sim = simulate(&encoded, &watch)?;
    if !sim.err.is_null() || sim.post.len() != 2 {
        return Ok(json!({"ok": false, "err": sim.err, "logs": short_logs(&sim.logs)}));
    }
    let (in_i, out_i) = if side == Side::Buy { (1, 0) } else { (0, 1) };
    let spent = (pre[in_i] + plan.wrapped).saturating_sub(sim.post[in_i]);
    let received = sim.post[out_i].saturating_sub(pre[out_i]);
    Ok(json!({"ok": true, "in": spent, "out": received}))
}

fn swap(ctx: &Ctx, m: &Market, side: Side, amount_in: u64, min_out: u64) -> Result<Value> {
    let plan = build_swap(ctx, m, side, amount_in, min_out, true)?;
    let (encoded, txid) = sign(&ctx.kp, &plan.ixs)?;
    let sim = simulate(&encoded, &[])?;
    if !sim.err.is_null() {
        return Ok(json!({"ok": false, "stage": "simulate", "err": sim.err, "logs": short_logs(&sim.logs)}));
    }
    let sig = rpc(EDGENET, "sendTransaction", json!([encoded, {"encoding":"base64"}]))?;
    let sig = sig.as_str().map(String::from).unwrap_or(txid);
    for _ in 0..60 {
        std::thread::sleep(std::time::Duration::from_millis(500));
        let st = rpc(EDGENET, "getSignatureStatuses", json!([[sig], {"searchTransactionHistory": true}]))?;
        let s = &st["value"][0];
        if !s.is_null() {
            if !s["err"].is_null() {
                return Ok(json!({"ok": false, "stage": "execute", "sig": sig, "err": s["err"]}));
            }
            if matches!(s["confirmationStatus"].as_str(), Some("confirmed" | "finalized")) {
                return Ok(json!({"ok": true, "sig": sig, "slot": s["slot"]}));
            }
        }
    }
    Ok(json!({"ok": false, "stage": "confirm", "sig": sig, "err": "not confirmed after 30s"}))
}

fn balances(ctx: &Ctx, m: &Market) -> Result<Value> {
    let trader = ctx.kp.address();
    let amts = token_amounts(&[ata(&trader, &m.base_mint), ata(&trader, &m.quote_mint)])?;
    Ok(json!({"sol": lamports(&trader)?, "base": amts[0], "quote": amts[1]}))
}

// ---------------------------------------------------------------- http

fn parse_side(v: &Value) -> Result<Side> {
    match v["side"].as_str() {
        Some("buy") => Ok(Side::Buy),
        Some("sell") => Ok(Side::Sell),
        _ => bail!("side must be buy or sell"),
    }
}

fn u64_field(v: &Value, k: &str) -> Result<u64> {
    match &v[k] {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
    .with_context(|| format!("{k} must be a non-negative integer (atoms)"))
}

fn handle(ctx: &Ctx, req: &mut Request, allowed_hosts: &[String]) -> Result<(u16, String, &'static str)> {
    // Signing endpoint on localhost: refuse DNS-rebinding hosts and cross-site posts.
    let headers: Vec<(String, String)> =
        req.headers().iter().map(|h| (h.field.as_str().as_str().to_ascii_lowercase(), h.value.as_str().to_string())).collect();
    let header = |name: &str| {
        let name = name.to_ascii_lowercase();
        headers.iter().find(|(k, _)| *k == name).map(|(_, v)| v.clone())
    };
    let host = header("Host").unwrap_or_default();
    if !allowed_hosts.contains(&host) {
        return Ok((403, "bad host".into(), "text/plain"));
    }
    if let Some(origin) = header("Origin") {
        if !allowed_hosts.iter().any(|h| origin == format!("http://{h}") || origin == format!("https://{h}")) {
            return Ok((403, "bad origin".into(), "text/plain"));
        }
    }

    let url = req.url().to_string();
    let path = url.split('?').next().unwrap_or("");
    let body: Value = if *req.method() == Method::Post {
        if !header("Content-Type").unwrap_or_default().starts_with("application/json") {
            return Ok((415, "json required".into(), "text/plain"));
        }
        let mut s = String::new();
        req.as_reader().take(64 * 1024).read_to_string(&mut s)?;
        serde_json::from_str(&s)?
    } else {
        Value::Null
    };
    let market = || -> Result<Market> {
        get_market(ctx, &Address::from_str(body["market"].as_str().context("market required")?)?)
    };

    let out = match (req.method(), path) {
        (Method::Get, "/") => return Ok((200, PAGE.into(), "text/html; charset=utf-8")),
        (Method::Get, "/api/info") => json!({
            "trader": ctx.kp.address().to_string(),
            "program": ctx.program.to_string(),
            "rpc": EDGENET,
            "markets": list_markets(ctx)?.iter().map(|m| m.to_json_labeled(ctx)).collect::<Vec<_>>(),
        }),
        (Method::Post, "/api/balances") => balances(ctx, &market()?)?,
        (Method::Post, "/api/quote") => quote(ctx, &market()?, parse_side(&body)?, u64_field(&body, "amountIn")?)?,
        (Method::Post, "/api/swap") => swap(
            ctx,
            &market()?,
            parse_side(&body)?,
            u64_field(&body, "amountIn")?,
            u64_field(&body, "minOut")?,
        )?,
        _ => return Ok((404, "not found".into(), "text/plain")),
    };
    Ok((200, out.to_string(), "application/json"))
}

pub fn serve(port: u16) -> Result<()> {
    let program = Address::from_str(&std::env::var("PHOENIX_PROGRAM").unwrap_or(DEFAULT_PHOENIX.into()))?;
    let log_authority = Address::find_program_address(&[b"log"], &program).0;
    let market_discriminant = {
        use sha3::{Digest, Keccak256};
        let mut h = Keccak256::new();
        h.update(program.as_ref());
        h.update(b"phoenix::program::accounts::MarketHeader");
        h.finalize()[..8].try_into().unwrap()
    };
    let key_path = std::env::var("SWAP_KEY_PATH").unwrap_or("keys/ml-dsa-seed.json".into());
    let kp = load_keypair_from(&key_path)?;
    let authority = match std::env::var("MARKET_AUTHORITY") {
        Ok(a) if !a.trim().is_empty() => Address::from_str(a.trim())?,
        _ => kp.address(),
    };
    // Mock mints made by the CLOB setup (`clob-setup`): create_with_seed(authority, seed, SPL Token).
    let labels = [("tsol", "tSOL"), ("tusdc", "tUSDC")]
        .into_iter()
        .filter_map(|(seed, l)| Address::create_with_seed(&authority, seed, &TOKEN).ok().map(|a| (a, l)))
        .collect();
    let mut markets = vec![Address::create_with_seed(&authority, "phx-tsol-tusdc", &program)?];
    for a in std::env::var("PHOENIX_MARKETS").unwrap_or_default().split(',').filter(|a| !a.trim().is_empty()) {
        let a = Address::from_str(a.trim())?;
        if !markets.contains(&a) {
            markets.push(a);
        }
    }
    let ctx = Ctx { kp, program, log_authority, market_discriminant, labels, markets };

    let bind = std::env::var("SWAP_BIND").unwrap_or("127.0.0.1".into());
    let server = Server::http((bind.as_str(), port)).map_err(|e| anyhow!("bind {bind}:{port}: {e}"))?;
    let mut allowed_hosts = vec![format!("127.0.0.1:{port}"), format!("localhost:{port}")];
    for h in std::env::var("SWAP_ALLOWED_HOSTS").unwrap_or_default().split(',').map(str::trim).filter(|h| !h.is_empty()) {
        allowed_hosts.push(h.to_string());
    }
    println!("Phoenix swap UI: http://{bind}:{port}  (allowed hosts: {})", allowed_hosts.join(", "));
    if bind != "127.0.0.1" && bind != "localhost" {
        println!("WARNING: anyone who can reach this port can trade with the signing wallet ({key_path})");
    }
    println!("trader (ML-DSA-44): {}   program: {program}", ctx.kp.address());

    for mut req in server.incoming_requests() {
        let (code, body, ctype) = handle(&ctx, &mut req, &allowed_hosts).unwrap_or_else(|e| {
            (200, json!({"ok": false, "err": format!("{e:#}")}).to_string(), "application/json")
        });
        let resp = Response::from_string(body)
            .with_status_code(code)
            .with_header(Header::from_bytes("Content-Type", ctype).unwrap())
            .with_header(Header::from_bytes("Cache-Control", "no-store").unwrap());
        let _ = req.respond(resp);
    }
    Ok(())
}
