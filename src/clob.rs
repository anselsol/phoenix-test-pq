//! Phoenix v1 CLOB on edgenet, driven entirely by ML-DSA-44 signers.
//!
//! clob-keygen          create keys/mm-seed.json (market maker's ML-DSA key)
//! clob-setup [--send]  authority key: create tSOL + tUSDC mints, the market, set it Active
//! clob-mm-setup [--send]
//!                      MM key: token accounts + seat request; authority: mint funds + approve seat
//! clob-cancel          MM key: cancel all resting orders
//! clob-fund <ADDR> <tSOL> <tUSDC> [--send]
//!                      authority: create ADDR's token accounts and mint test tokens to it
//! mm                   run the market maker (cancel all + re-post a ladder around Pyth SOL/USD)
//!
//! Addresses are deterministic (create_account_with_seed from the authority's PQ address),
//! so every transaction has a single ML-DSA signer.

use {
    crate::*,
    anyhow::{bail, Context, Result},
    base64::{prelude::BASE64_STANDARD, Engine},
    serde_json::{json, Value},
    solana_address::Address,
    solana_instruction::{AccountMeta, Instruction},
    solana_message::{v1, VersionedMessage},
    solana_ml_dsa_keypair::MlDsa44Keypair,
    solana_transaction::versioned::VersionedTransaction,
    std::{fs, path::Path, thread::sleep, time::{Duration, Instant}},
};

pub(crate) const PHOENIX: Address = Address::from_str_const("Ew8wdBjVctCHTZLZ5GCQKMV2L86ikjNS1Nr9QMWuf2r6");
const PHOENIX_LOG: Address = Address::from_str_const("AxR7iVfQVKxGcj8JyZpii5wASiaHrVYysMxBREpQknVi");
const TOKEN: Address = Address::from_str_const("TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA");
const MAINNET_RPC: &str = "https://api.mainnet-beta.solana.com";
fn mm_seed_path() -> String {
    std::env::var("MM_KEY_PATH").unwrap_or_else(|_| "keys/mm-seed.json".into())
}

/// The market authority's address. `MARKET_AUTHORITY` (base58) lets the MM run without
/// the authority's secret seed, e.g. in a container that only holds the MM key.
fn market_authority() -> Result<Address> {
    match std::env::var("MARKET_AUTHORITY") {
        Ok(a) => Ok(a.trim().parse::<Address>().map_err(|e| anyhow::anyhow!("MARKET_AUTHORITY: {e}"))?),
        Err(_) => Ok(load_keypair_from("keys/ml-dsa-seed.json")?.address()),
    }
}

// Market parameters (same lot/tick layout as mainnet Phoenix SOL/USDC).
const BASE_DECIMALS: u8 = 9;
const QUOTE_DECIMALS: u8 = 6;
const BASE_LOTS_PER_UNIT: u64 = 1_000; // 1 lot = 0.001 tSOL
const QUOTE_LOTS_PER_UNIT: u64 = 1_000_000; // 1 lot = 1 quote atom
const TICK_QUOTE_LOTS_PER_UNIT: u64 = 1_000; // tick = $0.001
const MARKET_SIZE: (u64, u64, u64) = (512, 512, 128);
const MARKET_SPACE: usize = 576 + 84_368;
const TAKER_FEE_BPS: u16 = 2;

// Market maker ladder.
const LEVELS: u64 = 3;
const HALF_SPREAD_BPS: f64 = 5.0;
const LEVEL_STEP_BPS: f64 = 5.0;
const LEVEL_SIZE_LOTS: u64 = 500; // 0.5 tSOL per level
const REQUOTE_BPS: f64 = 2.0;
const MAX_QUOTE_AGE: Duration = Duration::from_secs(30);

struct Market {
    authority: Address,
    base_mint: Address,
    quote_mint: Address,
    market: Address,
    base_vault: Address,
    quote_vault: Address,
}

impl Market {
    fn derive(authority: Address) -> Result<Self> {
        let base_mint = Address::create_with_seed(&authority, "tsol", &TOKEN)?;
        let quote_mint = Address::create_with_seed(&authority, "tusdc", &TOKEN)?;
        let market = Address::create_with_seed(&authority, "phx-tsol-tusdc", &PHOENIX)?;
        let vault = |mint: &Address| {
            Address::find_program_address(&[b"vault", market.as_ref(), mint.as_ref()], &PHOENIX).0
        };
        Ok(Self {
            authority,
            base_vault: vault(&base_mint),
            quote_vault: vault(&quote_mint),
            base_mint,
            quote_mint,
            market,
        })
    }

    fn seat(&self, trader: &Address) -> Address {
        Address::find_program_address(&[b"seat", self.market.as_ref(), trader.as_ref()], &PHOENIX).0
    }

    fn header(&self) -> Vec<AccountMeta> {
        vec![
            AccountMeta::new_readonly(PHOENIX, false),
            AccountMeta::new_readonly(PHOENIX_LOG, false),
            AccountMeta::new(self.market, false),
        ]
    }

    fn trader_accounts(&self, trader: &Address, with_seat: bool) -> Vec<AccountMeta> {
        let mut a = self.header();
        a.push(AccountMeta::new_readonly(*trader, true));
        if with_seat {
            a.push(AccountMeta::new_readonly(self.seat(trader), false));
        }
        a.extend([
            AccountMeta::new(ata(trader, &self.base_mint), false),
            AccountMeta::new(ata(trader, &self.quote_mint), false),
            AccountMeta::new(self.base_vault, false),
            AccountMeta::new(self.quote_vault, false),
            AccountMeta::new_readonly(TOKEN, false),
        ]);
        a
    }
}

fn ata(owner: &Address, mint: &Address) -> Address {
    Address::find_program_address(&[owner.as_ref(), TOKEN.as_ref(), mint.as_ref()], &ATA_PROGRAM).0
}

pub(crate) fn run(cmd: &str, _args: &[String], send: bool) -> Result<()> {
    match cmd {
        "clob-keygen" => keygen_mm(),
        "clob-setup" => setup_market(send),
        "clob-mm-setup" => setup_mm(send),
        "mm" => market_maker(),
        "clob-cancel" => cancel_all(),
        "clob-fund" => fund(_args, send),
        _ => bail!("unknown command {cmd}"),
    }
}

fn keygen_mm() -> Result<()> {
    if Path::new(&mm_seed_path()).exists() {
        bail!("{} already exists; refusing to overwrite", mm_seed_path());
    }
    let kp = MlDsa44Keypair::new();
    fs::write(mm_seed_path(), serde_json::to_string(&kp.seed().to_vec())?)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(mm_seed_path(), fs::Permissions::from_mode(0o600))?;
    }
    println!("wrote {}", mm_seed_path());
    println!("\nmarket maker address: {}", kp.address());
    Ok(())
}

// ---------------------------------------------------------------- instruction builders

fn create_with_seed(base: &Address, seed: &str, space: usize, owner: &Address) -> Result<Instruction> {
    let to = Address::create_with_seed(base, seed, owner)?;
    let mut d = vec![3, 0, 0, 0];
    d.extend_from_slice(base.as_ref());
    d.extend_from_slice(&(seed.len() as u64).to_le_bytes());
    d.extend_from_slice(seed.as_bytes());
    d.extend_from_slice(&rent_exempt(space)?.to_le_bytes());
    d.extend_from_slice(&(space as u64).to_le_bytes());
    d.extend_from_slice(owner.as_ref());
    Ok(Instruction::new_with_bytes(
        SYSTEM,
        &d,
        vec![AccountMeta::new(*base, true), AccountMeta::new(to, false), AccountMeta::new_readonly(*base, true)],
    ))
}

fn init_mint(mint: &Address, decimals: u8, authority: &Address) -> Instruction {
    let mut d = vec![20, decimals];
    d.extend_from_slice(authority.as_ref());
    d.push(0); // no freeze authority
    Instruction::new_with_bytes(TOKEN, &d, vec![AccountMeta::new(*mint, false)])
}

fn create_ata(payer: &Address, owner: &Address, mint: &Address) -> Instruction {
    Instruction::new_with_bytes(
        ATA_PROGRAM,
        &[1], // CreateIdempotent
        vec![
            AccountMeta::new(*payer, true),
            AccountMeta::new(ata(owner, mint), false),
            AccountMeta::new_readonly(*owner, false),
            AccountMeta::new_readonly(*mint, false),
            AccountMeta::new_readonly(SYSTEM, false),
            AccountMeta::new_readonly(TOKEN, false),
        ],
    )
}

fn mint_to(mint: &Address, to: &Address, authority: &Address, amount: u64) -> Instruction {
    let mut d = vec![7];
    d.extend_from_slice(&amount.to_le_bytes());
    Instruction::new_with_bytes(
        TOKEN,
        &d,
        vec![AccountMeta::new(*mint, false), AccountMeta::new(*to, false), AccountMeta::new_readonly(*authority, true)],
    )
}

fn phoenix_ix(tag: u8, data: &[u8], accounts: Vec<AccountMeta>) -> Instruction {
    let mut d = vec![tag];
    d.extend_from_slice(data);
    Instruction::new_with_bytes(PHOENIX, &d, accounts)
}

fn initialize_market(m: &Market) -> Instruction {
    let mut d = vec![];
    for v in [MARKET_SIZE.0, MARKET_SIZE.1, MARKET_SIZE.2, QUOTE_LOTS_PER_UNIT, TICK_QUOTE_LOTS_PER_UNIT, BASE_LOTS_PER_UNIT] {
        d.extend_from_slice(&v.to_le_bytes());
    }
    d.extend_from_slice(&TAKER_FEE_BPS.to_le_bytes());
    d.extend_from_slice(m.authority.as_ref()); // fee collector
    d.push(0); // raw_base_units_per_base_unit: None
    let mut a = m.header();
    a.extend([
        AccountMeta::new(m.authority, true),
        AccountMeta::new_readonly(m.base_mint, false),
        AccountMeta::new_readonly(m.quote_mint, false),
        AccountMeta::new(m.base_vault, false),
        AccountMeta::new(m.quote_vault, false),
        AccountMeta::new_readonly(SYSTEM, false),
        AccountMeta::new_readonly(TOKEN, false),
    ]);
    phoenix_ix(100, &d, a)
}

fn authority_ix(m: &Market, tag: u8, data: &[u8], extra: Vec<AccountMeta>) -> Instruction {
    let mut a = m.header();
    a.push(AccountMeta::new_readonly(m.authority, true));
    a.extend(extra);
    phoenix_ix(tag, data, a)
}

// ---------------------------------------------------------------- setup

fn setup_market(send: bool) -> Result<()> {
    let auth = load_keypair_from("keys/ml-dsa-seed.json")?;
    let m = Market::derive(auth.address())?;
    println!("authority (ML-DSA): {}", m.authority);
    println!("tSOL mint:  {}\ntUSDC mint: {}\nmarket:     {}", m.base_mint, m.quote_mint, m.market);

    if account_data(EDGENET, &m.base_mint)?.is_none() {
        println!("\n-- tx 1: create tSOL + tUSDC mints");
        sign_simulate_send(
            &auth,
            &[
                create_with_seed(&m.authority, "tsol", 82, &TOKEN)?,
                init_mint(&m.base_mint, BASE_DECIMALS, &m.authority),
                create_with_seed(&m.authority, "tusdc", 82, &TOKEN)?,
                init_mint(&m.quote_mint, QUOTE_DECIMALS, &m.authority),
            ],
            send,
        )?;
        if !send {
            println!("(later steps depend on the mints; stopping the dry run here)");
            return Ok(());
        }
    }
    if account_data(EDGENET, &m.market)?.is_none() {
        println!("\n-- tx 2: create market account ({MARKET_SPACE} bytes) + InitializeMarket + set Active");
        sign_simulate_send(
            &auth,
            &[
                create_with_seed(&m.authority, "phx-tsol-tusdc", MARKET_SPACE, &PHOENIX)?,
                initialize_market(&m),
                authority_ix(&m, 103, &[1], vec![]), // ChangeMarketStatus -> Active
            ],
            send,
        )?;
    } else {
        println!("market already exists");
    }
    Ok(())
}

fn setup_mm(send: bool) -> Result<()> {
    let auth = load_keypair_from("keys/ml-dsa-seed.json")?;
    let mm = load_keypair_from(&mm_seed_path())?;
    let m = Market::derive(auth.address())?;
    let trader = mm.address();
    let seat = m.seat(&trader);
    println!("market maker (ML-DSA): {trader}\nseat: {seat}");

    println!("\n-- tx 1 (MM signs): token accounts + RequestSeat");
    let mut a = m.header();
    a.extend([
        AccountMeta::new(trader, true),
        AccountMeta::new(seat, false),
        AccountMeta::new_readonly(SYSTEM, false),
    ]);
    sign_simulate_send(
        &mm,
        &[
            create_ata(&trader, &trader, &m.base_mint),
            create_ata(&trader, &trader, &m.quote_mint),
            phoenix_ix(14, &[], a),
        ],
        send,
    )?;
    if !send {
        return Ok(());
    }

    println!("\n-- tx 2 (authority signs): mint 1,000 tSOL + 200,000 tUSDC to MM, approve seat");
    sign_simulate_send(
        &auth,
        &[
            mint_to(&m.base_mint, &ata(&trader, &m.base_mint), &m.authority, 1_000 * 10u64.pow(BASE_DECIMALS as u32)),
            mint_to(&m.quote_mint, &ata(&trader, &m.quote_mint), &m.authority, 200_000 * 10u64.pow(QUOTE_DECIMALS as u32)),
            authority_ix(&m, 104, &[1], vec![AccountMeta::new(seat, false)]), // ChangeSeatStatus -> Approved
        ],
        send,
    )
}

// ---------------------------------------------------------------- market maker

/// Pyth SOL/USD price-update account on mainnet (push oracle, shard 0), owned by the
/// Pyth receiver program. Read-only; Hermes now needs an API key, the chain doesn't.
const PYTH_SOL_USD_ACCOUNT: Address = Address::from_str_const("7UVimffxr9ow1uXYxsr4LHAcV58mLzhmwaeKvJ1pjLiE");
const PYTH_RECEIVER: &str = "rec5EKMGg6MxZYaMdyBfgwp4d5rB9T1VQH5pJv5LtFJ";
const PYTH_SOL_USD_FEED: &str = "ef0d8b6fda2ceba41da15d4095d1da392a0d2f8ed0c6c7bc0f4cfac8c280b56d";
const MAX_PRICE_AGE_SECS: i64 = 60;

fn pyth_sol_usd() -> Result<f64> {
    let r = rpc(MAINNET_RPC, "getAccountInfo", json!([PYTH_SOL_USD_ACCOUNT.to_string(), {"encoding":"base64"}]))?;
    let v = &r["value"];
    if v["owner"].as_str() != Some(PYTH_RECEIVER) {
        bail!("unexpected Pyth account owner {}", v["owner"]);
    }
    let d = BASE64_STANDARD.decode(v["data"][0].as_str().context("data")?)?;
    // PriceUpdateV2: discriminator(8) write_authority(32) verification_level(1 or 2) PriceFeedMessage
    let mut o = 8 + 32;
    let level = *d.get(o).context("short")?;
    o += if level == 0 { 2 } else { 1 };
    let feed = d.get(o..o + 32).context("short")?;
    if feed.iter().map(|b| format!("{b:02x}")).collect::<String>() != PYTH_SOL_USD_FEED {
        bail!("unexpected Pyth feed id");
    }
    o += 32;
    let rd = |o: usize, n: usize| d.get(o..o + n).context("short");
    let price = i64::from_le_bytes(rd(o, 8)?.try_into()?);
    let expo = i32::from_le_bytes(rd(o + 16, 4)?.try_into()?);
    let publish = i64::from_le_bytes(rd(o + 20, 8)?.try_into()?);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs() as i64;
    if now - publish > MAX_PRICE_AGE_SECS {
        bail!("Pyth price is {}s old", now - publish);
    }
    Ok(price as f64 * 10f64.powi(expo))
}

fn coinbase_sol_usd() -> Result<f64> {
    let v: Value = ureq::get("https://api.coinbase.com/v2/prices/SOL-USD/spot")
        .timeout(Duration::from_secs(5))
        .call()?
        .into_json()?;
    Ok(v["data"]["amount"].as_str().context("amount")?.parse()?)
}

fn sol_usd() -> Result<(f64, &'static str)> {
    let (px, src) = match pyth_sol_usd() {
        Ok(p) => (p, "pyth"),
        Err(e) => {
            eprintln!("pyth: {e}; falling back to coinbase");
            (coinbase_sol_usd()?, "coinbase")
        }
    };
    if !(1.0..100_000.0).contains(&px) {
        bail!("implausible price {px}");
    }
    Ok((px, src))
}

fn borsh_order(d: &mut Vec<u8>, ticks: u64, lots: u64) {
    d.extend_from_slice(&ticks.to_le_bytes());
    d.extend_from_slice(&lots.to_le_bytes());
    d.push(0); // last_valid_slot: None
    d.push(0); // last_valid_unix_timestamp: None
}

fn quote_ixs(m: &Market, trader: &Address, mid: f64) -> (Vec<Instruction>, Vec<(f64, f64)>) {
    let tick = TICK_QUOTE_LOTS_PER_UNIT as f64 / QUOTE_LOTS_PER_UNIT as f64; // $ per tick
    let mut bids = vec![];
    let mut asks = vec![];
    for i in 0..LEVELS {
        let off = (HALF_SPREAD_BPS + LEVEL_STEP_BPS * i as f64) / 10_000.0;
        bids.push((mid * (1.0 - off) / tick).floor() as u64);
        asks.push((mid * (1.0 + off) / tick).ceil() as u64);
    }
    let mut d = vec![];
    d.extend_from_slice(&(bids.len() as u32).to_le_bytes());
    for t in &bids {
        borsh_order(&mut d, *t, LEVEL_SIZE_LOTS);
    }
    d.extend_from_slice(&(asks.len() as u32).to_le_bytes());
    for t in &asks {
        borsh_order(&mut d, *t, LEVEL_SIZE_LOTS);
    }
    d.push(0); // client_order_id: None
    d.push(2); // SkipOnInsufficientFundsAndAmendOnCross

    let ixs = vec![
        phoenix_ix(6, &[], m.trader_accounts(trader, false)), // CancelAllOrders (withdraws freed funds)
        phoenix_ix(16, &d, m.trader_accounts(trader, true)), // PlaceMultiplePostOnlyOrders
    ];
    let size = LEVEL_SIZE_LOTS as f64 / BASE_LOTS_PER_UNIT as f64;
    let ladder = bids.iter().chain(asks.iter()).map(|t| (*t as f64 * tick, size)).collect();
    (ixs, ladder)
}

/// Sign and send without waiting long: the MM loop just needs to know it landed.
fn send_v2(kp: &MlDsa44Keypair, ixs: &[Instruction]) -> Result<(String, usize)> {
    let config = v1::TransactionConfig::empty()
        .with_compute_unit_limit(200_000)
        .with_loaded_accounts_data_size_limit(4 * 1024 * 1024);
    let message = v1::Message::try_compile_with_config(&kp.address(), ixs, latest_blockhash()?, config)?;
    let tx = VersionedTransaction::try_new_typed(VersionedMessage::V2(message), &[kp])?;
    let wire = wincode::serialize(&tx)?;
    let sig = rpc(EDGENET, "sendTransaction", json!([BASE64_STANDARD.encode(&wire), {"encoding":"base64"}]))?;
    let sig = sig.as_str().context("txid")?.to_string();
    for _ in 0..20 {
        sleep(Duration::from_millis(400));
        let st = rpc(EDGENET, "getSignatureStatuses", json!([[sig]]))?;
        let s = &st["value"][0];
        if !s.is_null() {
            if !s["err"].is_null() {
                bail!("tx {sig} failed: {}", s["err"]);
            }
            if matches!(s["confirmationStatus"].as_str(), Some("confirmed" | "finalized")) {
                return Ok((sig, wire.len()));
            }
        }
    }
    bail!("tx {sig} not confirmed in 8s")
}

fn token_balance(acct: &Address) -> Result<f64> {
    let r = rpc(EDGENET, "getTokenAccountBalance", json!([acct.to_string()]))?;
    r["value"]["uiAmount"].as_f64().context("balance")
}

fn market_maker() -> Result<()> {
    let auth_addr = market_authority()?;
    let mm = load_keypair_from(&mm_seed_path())?;
    let m = Market::derive(auth_addr)?;
    let trader = mm.address();
    println!("PQ market maker {trader} on market {}", m.market);
    println!("ladder: {LEVELS} levels/side, {HALF_SPREAD_BPS}bps half-spread, {LEVEL_STEP_BPS}bps steps, {} tSOL each",
        LEVEL_SIZE_LOTS as f64 / BASE_LOTS_PER_UNIT as f64);
    println!("Ctrl-C to stop (resting orders stay on the book; run `clob-cancel` to pull them)\n");

    let mut last: Option<(f64, Instant)> = None;
    loop {
        let (mid, src) = match sol_usd() {
            Ok(p) => p,
            Err(e) => {
                eprintln!("price error: {e}; skipping");
                sleep(Duration::from_secs(5));
                continue;
            }
        };
        let stale = match last {
            None => true,
            Some((p, t)) => ((mid - p) / p).abs() * 10_000.0 >= REQUOTE_BPS || t.elapsed() >= MAX_QUOTE_AGE,
        };
        if stale {
            let (ixs, ladder) = quote_ixs(&m, &trader, mid);
            let t0 = Instant::now();
            match send_v2(&mm, &ixs) {
                Ok((sig, bytes)) => {
                    let b: Vec<String> = ladder[..LEVELS as usize].iter().map(|(p, _)| format!("{p:.3}")).collect();
                    let a: Vec<String> = ladder[LEVELS as usize..].iter().map(|(p, _)| format!("{p:.3}")).collect();
                    let bal = (token_balance(&ata(&trader, &m.base_mint)).unwrap_or(f64::NAN),
                        token_balance(&ata(&trader, &m.quote_mint)).unwrap_or(f64::NAN));
                    println!(
                        "{src} mid {mid:.3} | bids {} | asks {} | {bytes}B ML-DSA tx {}… in {:.1}s | wallet {:.3} tSOL {:.2} tUSDC",
                        b.join(" "), a.join(" "), &sig[..12], t0.elapsed().as_secs_f64(), bal.0, bal.1
                    );
                    last = Some((mid, Instant::now()));
                }
                Err(e) => eprintln!("requote failed: {e}"),
            }
        }
        sleep(Duration::from_secs(2));
    }
}

fn cancel_all() -> Result<()> {
    let auth_addr = market_authority()?;
    let mm = load_keypair_from(&mm_seed_path())?;
    let m = Market::derive(auth_addr)?;
    let (sig, bytes) = send_v2(&mm, &[phoenix_ix(6, &[], m.trader_accounts(&mm.address(), false))])?;
    println!("cancelled all orders: {sig} ({bytes} bytes)");
    Ok(())
}

fn fund(args: &[String], send: bool) -> Result<()> {
    let pos: Vec<&String> = args.iter().filter(|a| !a.starts_with("--")).collect();
    let [to, sol, usdc] = pos[..] else { bail!("usage: clob-fund <ADDRESS> <tSOL> <tUSDC> [--send]") };
    let to: Address = to.parse().map_err(|e| anyhow::anyhow!("address: {e}"))?;
    let sol: f64 = sol.parse()?;
    let usdc: f64 = usdc.parse()?;
    if !(0.0..=10_000.0).contains(&sol) || !(0.0..=1_000_000.0).contains(&usdc) {
        bail!("amounts out of range (max 10,000 tSOL / 1,000,000 tUSDC per call)");
    }
    let auth = load_keypair_from("keys/ml-dsa-seed.json")?;
    let m = Market::derive(auth.address())?;
    println!("authority {} -> {to}: {sol} tSOL, {usdc} tUSDC", m.authority);
    sign_simulate_send(
        &auth,
        &[
            create_ata(&m.authority, &to, &m.base_mint),
            create_ata(&m.authority, &to, &m.quote_mint),
            mint_to(&m.base_mint, &ata(&to, &m.base_mint), &m.authority, (sol * 1e9).round() as u64),
            mint_to(&m.quote_mint, &ata(&to, &m.quote_mint), &m.authority, (usdc * 1e6).round() as u64),
        ],
        send,
    )
}
