//! Remint a Solana NFT on edgenet with a post-quantum (ML-DSA-44) signed V2 transaction.
//!
//! Subcommands:
//!   keygen                     create keys/ml-dsa-seed.json (32-byte secret seed)
//!   address                    print the PQ signer address
//!   fetch <MAINNET_MINT>       read Metaplex metadata + off-chain JSON from mainnet
//!   ping [--send]              PQ-signed self transfer (simulate; send with --send)
//!   mint <MAINNET_MINT> [--send]
//!                              Token-2022 NFT with on-chain metadata, signed only by ML-DSA
//!   swap-ui [--port N]         local web UI for Phoenix swaps on edgenet (ML-DSA signed)

mod swap;

mod clob;

use {
    anyhow::{anyhow, bail, Context, Result},
    base64::{prelude::BASE64_STANDARD, Engine},
    serde_json::{json, Value},
    solana_address::Address,
    solana_hash::Hash,
    solana_instruction::{AccountMeta, Instruction},
    solana_message::{v1, VersionedMessage},
    solana_ml_dsa_keypair::MlDsa44Keypair,
    solana_transaction::versioned::VersionedTransaction,
    std::{fs, path::Path, str::FromStr},
};

pub(crate) const EDGENET: &str = "https://edgenet.solana.com";
const MAINNET: &str = "https://api.mainnet-beta.solana.com";
const SEED_PATH: &str = "keys/ml-dsa-seed.json";

pub(crate) const SYSTEM: Address = Address::from_str_const("11111111111111111111111111111111");
const TOKEN_2022: Address = Address::from_str_const("TokenzQdBNbLqP5VEhdkAS6EPFLC1PHnBqCXEpPxuEb");
pub(crate) const ATA_PROGRAM: Address = Address::from_str_const("ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL");
const MPL_TOKEN_METADATA: Address =
    Address::from_str_const("metaqbxxUerdq28cj1RbAWkYQm3ybzjb6a8bt518x1s");

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let send = args.iter().any(|a| a == "--send");
    match args.first().map(String::as_str) {
        Some("keygen") => keygen(),
        Some("address") => {
            let kp = load_keypair()?;
            println!("{}", kp.address());
            Ok(())
        }
        Some("fetch") => {
            let mint = Address::from_str(args.get(1).context("mint required")?)?;
            let nft = fetch_mainnet_nft(&mint)?;
            println!("{}", serde_json::to_string_pretty(&nft.to_json())?);
            Ok(())
        }
        Some("ping") => ping(send),
        Some("mint") => {
            let mint = Address::from_str(args.get(1).context("mint required")?)?;
            mint_nft(&mint, send)
        }
        Some("swap-ui") => {
            let port = match args.iter().position(|a| a == "--port") {
                Some(i) => args.get(i + 1).context("--port N")?.parse()?,
                None => 8787,
            };
            swap::serve(port)
        }
        Some(cmd) if cmd.starts_with("clob-") || cmd == "mm" => clob::run(cmd, &args[1..], send),
        _ => bail!("usage: keygen | address | fetch <mint> | ping [--send] | mint <mint> [--send] | clob-keygen | clob-setup [--send] | clob-mm-setup [--send] | clob-cancel | clob-fund <addr> <tSOL> <tUSDC> [--send] | mm | swap-ui [--port N]"),
    }
}

// ---------------------------------------------------------------- keys

fn keygen() -> Result<()> {
    if Path::new(SEED_PATH).exists() {
        bail!("{SEED_PATH} already exists; refusing to overwrite");
    }
    let kp = MlDsa44Keypair::new();
    fs::create_dir_all("keys")?;
    fs::write(SEED_PATH, serde_json::to_string(&kp.seed().to_vec())?)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(SEED_PATH, fs::Permissions::from_mode(0o600))?;
    }
    println!("wrote {SEED_PATH}\naddress: {}\nbump: {}", kp.address(), kp.bump());
    Ok(())
}

fn load_keypair() -> Result<MlDsa44Keypair> {
    load_keypair_from(SEED_PATH)
}

pub(crate) fn load_keypair_from(path: &str) -> Result<MlDsa44Keypair> {
    let bytes: Vec<u8> = serde_json::from_str(
        &fs::read_to_string(path).with_context(|| format!("missing {path}"))?,
    )?;
    let seed: [u8; 32] = bytes.try_into().map_err(|_| anyhow!("seed must be 32 bytes"))?;
    Ok(MlDsa44Keypair::from_seed(&seed))
}

// ---------------------------------------------------------------- rpc

pub(crate) fn rpc(url: &str, method: &str, params: Value) -> Result<Value> {
    let resp: Value = ureq::post(url)
        .send_json(json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))?
        .into_json()?;
    if let Some(err) = resp.get("error") {
        bail!("{method} failed: {err}");
    }
    Ok(resp["result"].clone())
}

pub(crate) fn latest_blockhash() -> Result<Hash> {
    let r = rpc(EDGENET, "getLatestBlockhash", json!([{"commitment":"confirmed"}]))?;
    Ok(Hash::from_str(r["value"]["blockhash"].as_str().context("blockhash")?)?)
}

pub(crate) fn account_data(url: &str, addr: &Address) -> Result<Option<Vec<u8>>> {
    let r = rpc(url, "getAccountInfo", json!([addr.to_string(), {"encoding":"base64"}]))?;
    if r["value"].is_null() {
        return Ok(None);
    }
    let b64 = r["value"]["data"][0].as_str().context("data")?;
    Ok(Some(BASE64_STANDARD.decode(b64)?))
}

pub(crate) fn balance(addr: &Address) -> Result<u64> {
    let r = rpc(EDGENET, "getBalance", json!([addr.to_string()]))?;
    r["value"].as_u64().context("balance")
}

pub(crate) fn rent_exempt(len: usize) -> Result<u64> {
    rpc(EDGENET, "getMinimumBalanceForRentExemption", json!([len]))?
        .as_u64()
        .context("rent")
}

/// Sign `ixs` as a V2 transaction with ML-DSA payer, simulate, and optionally send.
pub(crate) fn sign_simulate_send(kp: &MlDsa44Keypair, ixs: &[Instruction], send: bool) -> Result<()> {
    let config = v1::TransactionConfig::empty()
        .with_compute_unit_limit(400_000)
        .with_loaded_accounts_data_size_limit(16 * 1024 * 1024);
    let message =
        v1::Message::try_compile_with_config(&kp.address(), ixs, latest_blockhash()?, config)?;
    let tx = VersionedTransaction::try_new_typed(VersionedMessage::V2(message), &[kp])?;
    let wire = wincode::serialize(&tx)?;
    let txid = solana_transaction::txid::to_hex(&tx.txid());
    println!("V2 tx: {} bytes (limit 8192), 1 ML-DSA-44 signer, txid {txid}", wire.len());
    if wire.len() > 8192 {
        bail!("transaction too large");
    }
    let encoded = BASE64_STANDARD.encode(&wire);

    let sim = rpc(
        EDGENET,
        "simulateTransaction",
        json!([encoded, {"encoding":"base64","sigVerify":true,"commitment":"confirmed"}]),
    )?;
    let v = &sim["value"];
    println!("simulation: err={} units={}", v["err"], v["unitsConsumed"]);
    if let Some(logs) = v["logs"].as_array() {
        for l in logs {
            println!("  {}", l.as_str().unwrap_or_default());
        }
    }
    if !v["err"].is_null() {
        bail!("simulation failed");
    }
    if !send {
        println!("(dry run; re-run with --send to submit)");
        return Ok(());
    }

    let sig = rpc(EDGENET, "sendTransaction", json!([encoded, {"encoding":"base64"}]))?;
    println!("submitted: {sig}");
    for _ in 0..60 {
        std::thread::sleep(std::time::Duration::from_millis(500));
        let st = rpc(
            EDGENET,
            "getSignatureStatuses",
            json!([[sig.as_str().unwrap_or(&txid)], {"searchTransactionHistory": true}]),
        )?;
        let s = &st["value"][0];
        if !s.is_null() {
            if !s["err"].is_null() {
                bail!("transaction failed: {}", s["err"]);
            }
            if matches!(s["confirmationStatus"].as_str(), Some("confirmed" | "finalized")) {
                println!("confirmed in slot {}", s["slot"]);
                return Ok(());
            }
        }
    }
    bail!("not confirmed after 30s")
}

fn ping(send: bool) -> Result<()> {
    let kp = load_keypair()?;
    println!("PQ address {} balance {} lamports", kp.address(), balance(&kp.address())?);
    let mut data = vec![2, 0, 0, 0]; // SystemInstruction::Transfer
    data.extend_from_slice(&1u64.to_le_bytes());
    let ix = Instruction::new_with_bytes(
        SYSTEM,
        &data,
        vec![
            AccountMeta::new(kp.address(), true),
            AccountMeta::new(kp.address(), false),
        ],
    );
    sign_simulate_send(&kp, &[ix], send)
}

// ---------------------------------------------------------------- mainnet metadata

struct Nft {
    name: String,
    symbol: String,
    uri: String,
    attributes: Vec<(String, String)>,
    image: Option<String>,
}

impl Nft {
    fn to_json(&self) -> Value {
        json!({
            "name": self.name, "symbol": self.symbol, "uri": self.uri, "image": self.image,
            "attributes": self.attributes.iter().map(|(k, v)| json!({k: v})).collect::<Vec<_>>(),
        })
    }
}

fn read_borsh_string(data: &[u8], off: &mut usize) -> Result<String> {
    let len = u32::from_le_bytes(data.get(*off..*off + 4).context("eof")?.try_into()?) as usize;
    *off += 4;
    let s = data.get(*off..*off + len).context("eof")?;
    *off += len;
    Ok(String::from_utf8_lossy(s).trim_end_matches('\0').trim().to_string())
}

fn fetch_mainnet_nft(mint: &Address) -> Result<Nft> {
    let (pda, _) = Address::find_program_address(
        &[b"metadata", MPL_TOKEN_METADATA.as_ref(), mint.as_ref()],
        &MPL_TOKEN_METADATA,
    );
    let data = account_data(MAINNET, &pda)?.context("no Metaplex metadata account on mainnet")?;
    if data.first() != Some(&4) {
        bail!("unexpected metadata account key {:?}", data.first());
    }
    let mut off = 1 + 32 + 32; // key, update_authority, mint
    let name = read_borsh_string(&data, &mut off)?;
    let symbol = read_borsh_string(&data, &mut off)?;
    let uri = read_borsh_string(&data, &mut off)?;

    // Off-chain JSON is untrusted: only pull string attributes, bounded in size.
    let mut attributes = vec![];
    let mut image = None;
    match ureq::get(&uri).call().map(|r| r.into_json::<Value>()) {
        Ok(Ok(j)) => {
            image = j["image"].as_str().map(str::to_string);
            for a in j["attributes"].as_array().into_iter().flatten().take(16) {
                let k = a["trait_type"].as_str().unwrap_or_default();
                let v = match &a["value"] {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                if !k.is_empty() && k.len() <= 32 && v.len() <= 64 {
                    attributes.push((k.to_string(), v));
                }
            }
        }
        _ => eprintln!("warning: could not fetch off-chain JSON at {uri}"),
    }
    Ok(Nft { name, symbol, uri, attributes, image })
}

// ---------------------------------------------------------------- token-2022 NFT

fn borsh_str(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&(s.len() as u32).to_le_bytes());
    out.extend_from_slice(s.as_bytes());
}

fn discriminator(name: &str) -> [u8; 8] {
    use sha2::Digest;
    sha2::Sha256::digest(name.as_bytes())[..8].try_into().unwrap()
}

fn mint_nft(source_mint: &Address, send: bool) -> Result<()> {
    let kp = load_keypair()?;
    let payer = kp.address();
    let nft = fetch_mainnet_nft(source_mint)?;
    println!("source: {}", serde_json::to_string_pretty(&nft.to_json())?);

    // Mint address derived from the PQ payer, so no second signer is needed.
    let seed = format!("dg-{}", &source_mint.to_string()[..8]);
    let mint = Address::create_with_seed(&payer, &seed, &TOKEN_2022)?;
    if account_data(EDGENET, &mint)?.is_some() {
        bail!("mint {mint} already exists on edgenet");
    }

    // Sizes: base mint padded to 165 + account type byte + MetadataPointer TLV (4 + 64).
    let mint_space = 165 + 1 + 4 + 64;
    let mut metadata_len = 32 + 32 + 4 + nft.name.len() + 4 + nft.symbol.len() + 4 + nft.uri.len() + 4;
    for (k, v) in &nft.attributes {
        metadata_len += 4 + k.len() + 4 + v.len();
    }
    let total_space = mint_space + 4 + metadata_len;
    let lamports = rent_exempt(total_space)?;

    // 1. create_account_with_seed (SystemInstruction 3)
    let mut d = vec![3, 0, 0, 0];
    d.extend_from_slice(payer.as_ref());
    d.extend_from_slice(&(seed.len() as u64).to_le_bytes());
    d.extend_from_slice(seed.as_bytes());
    d.extend_from_slice(&lamports.to_le_bytes());
    d.extend_from_slice(&(mint_space as u64).to_le_bytes());
    d.extend_from_slice(TOKEN_2022.as_ref());
    let create = Instruction::new_with_bytes(
        SYSTEM,
        &d,
        vec![AccountMeta::new(payer, true), AccountMeta::new(mint, false), AccountMeta::new_readonly(payer, true)],
    );

    // 2. MetadataPointer::Initialize (39, 0): authority, metadata address = mint itself
    let mut d = vec![39, 0];
    d.extend_from_slice(payer.as_ref());
    d.extend_from_slice(mint.as_ref());
    let pointer = Instruction::new_with_bytes(TOKEN_2022, &d, vec![AccountMeta::new(mint, false)]);

    // 3. InitializeMint2 (20): decimals 0, mint authority payer, no freeze authority
    let mut d = vec![20, 0];
    d.extend_from_slice(payer.as_ref());
    d.push(0);
    let init_mint = Instruction::new_with_bytes(TOKEN_2022, &d, vec![AccountMeta::new(mint, false)]);

    // 4. TokenMetadata Initialize
    let mut d = discriminator("spl_token_metadata_interface:initialize_account").to_vec();
    borsh_str(&mut d, &nft.name);
    borsh_str(&mut d, &nft.symbol);
    borsh_str(&mut d, &nft.uri);
    let md_accounts = vec![
        AccountMeta::new(mint, false),
        AccountMeta::new_readonly(payer, false),
        AccountMeta::new_readonly(mint, false),
        AccountMeta::new_readonly(payer, true),
    ];
    let init_md = Instruction::new_with_bytes(TOKEN_2022, &d, md_accounts);

    let mut ixs = vec![create, pointer, init_mint, init_md];

    // 5. Attributes as additional metadata (UpdateField with Field::Key)
    for (k, v) in &nft.attributes {
        let mut d = discriminator("spl_token_metadata_interface:updating_field").to_vec();
        d.push(3); // Field::Key
        borsh_str(&mut d, k);
        borsh_str(&mut d, v);
        ixs.push(Instruction::new_with_bytes(
            TOKEN_2022,
            &d,
            vec![AccountMeta::new(mint, false), AccountMeta::new_readonly(payer, true)],
        ));
    }

    // 6. Associated token account for the PQ owner (CreateIdempotent)
    let (ata, _) = Address::find_program_address(
        &[payer.as_ref(), TOKEN_2022.as_ref(), mint.as_ref()],
        &ATA_PROGRAM,
    );
    ixs.push(Instruction::new_with_bytes(
        ATA_PROGRAM,
        &[1],
        vec![
            AccountMeta::new(payer, true),
            AccountMeta::new(ata, false),
            AccountMeta::new_readonly(payer, false),
            AccountMeta::new_readonly(mint, false),
            AccountMeta::new_readonly(SYSTEM, false),
            AccountMeta::new_readonly(TOKEN_2022, false),
        ],
    ));

    // 7. MintTo (7) amount 1
    let mut d = vec![7];
    d.extend_from_slice(&1u64.to_le_bytes());
    ixs.push(Instruction::new_with_bytes(
        TOKEN_2022,
        &d,
        vec![AccountMeta::new(mint, false), AccountMeta::new(ata, false), AccountMeta::new_readonly(payer, true)],
    ));

    // 8. SetAuthority (6) MintTokens -> None: fixed supply of 1
    ixs.push(Instruction::new_with_bytes(
        TOKEN_2022,
        &[6, 0, 0],
        vec![AccountMeta::new(mint, false), AccountMeta::new_readonly(payer, true)],
    ));

    println!("\ncluster:   edgenet ({EDGENET})");
    println!("fee payer / mint authority / update authority / owner: {payer} (ML-DSA-44)");
    println!("new mint:  {mint}");
    println!("token acct: {ata}");
    println!("rent for mint: {lamports} lamports ({total_space} bytes)\n");
    sign_simulate_send(&kp, &ixs, send)?;
    if send {
        println!(
            "\nexplorer: https://explorer.solana.com/address/{mint}?cluster=custom&customUrl=https%3A%2F%2Fedgenet.solana.com"
        );
    }
    Ok(())
}
