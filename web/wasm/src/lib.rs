//! ML-DSA-44 keys and SIMD-0759 V2 transaction signing, compiled to WebAssembly.
//!
//! Same blueshift-gg/solana-sdk fork as the `pq-degod` CLI, so transactions are
//! byte-identical. JS builds instructions and talks to RPC; this only does crypto,
//! address derivation and wire encoding. Seeds are 32 bytes, passed as hex.

use {
    base64::{prelude::BASE64_STANDARD, Engine},
    serde::Deserialize,
    solana_address::Address,
    solana_hash::Hash,
    solana_instruction::{AccountMeta, Instruction},
    solana_message::{v1, VersionedMessage},
    solana_ml_dsa_keypair::MlDsa44Keypair,
    solana_transaction::versioned::VersionedTransaction,
    std::str::FromStr,
    wasm_bindgen::prelude::*,
};

type R<T> = Result<T, JsError>;

fn keypair(seed_hex: &str) -> R<MlDsa44Keypair> {
    let bytes = (0..seed_hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(seed_hex.get(i..i + 2).unwrap_or("x"), 16))
        .collect::<Result<Vec<u8>, _>>()
        .map_err(|_| JsError::new("seed must be hex"))?;
    let seed: [u8; 32] = bytes.try_into().map_err(|_| JsError::new("seed must be 32 bytes"))?;
    Ok(MlDsa44Keypair::from_seed(&seed))
}

fn addr(s: &str) -> R<Address> {
    Address::from_str(s).map_err(|e| JsError::new(&format!("bad address {s}: {e}")))
}

/// Address of the ML-DSA-44 key derived from `seed_hex`.
#[wasm_bindgen]
pub fn address(seed_hex: &str) -> R<String> {
    Ok(keypair(seed_hex)?.address().to_string())
}

/// Program-derived address. `seeds_b64` is a JSON array of base64 seeds.
#[wasm_bindgen]
pub fn find_pda(seeds_b64: &str, program: &str) -> R<String> {
    let seeds: Vec<String> = serde_json::from_str(seeds_b64)?;
    let seeds = seeds.iter().map(|s| BASE64_STANDARD.decode(s)).collect::<Result<Vec<_>, _>>()?;
    let refs: Vec<&[u8]> = seeds.iter().map(Vec::as_slice).collect();
    Ok(Address::find_program_address(&refs, &addr(program)?).0.to_string())
}

#[wasm_bindgen]
pub fn create_with_seed(base: &str, seed: &str, owner: &str) -> R<String> {
    Address::create_with_seed(&addr(base)?, seed, &addr(owner)?)
        .map(|a| a.to_string())
        .map_err(|e| JsError::new(&format!("{e:?}")))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct JsMeta {
    pubkey: String,
    is_signer: bool,
    is_writable: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct JsIx {
    program_id: String,
    accounts: Vec<JsMeta>,
    data: String, // base64
}

/// Compile `ixs_json` (array of {programId, accounts:[{pubkey,isSigner,isWritable}], data(base64)})
/// into a V2 message paid and signed by the seed's key. Returns {tx: base64, txid: hex, size}.
#[wasm_bindgen]
pub fn sign_tx(seed_hex: &str, ixs_json: &str, blockhash: &str, cu_limit: u32) -> R<String> {
    let kp = keypair(seed_hex)?;
    let js: Vec<JsIx> = serde_json::from_str(ixs_json)?;
    let mut ixs = vec![];
    for ix in js {
        let mut accounts = vec![];
        for m in ix.accounts {
            let k = addr(&m.pubkey)?;
            accounts.push(if m.is_writable { AccountMeta::new(k, m.is_signer) } else { AccountMeta::new_readonly(k, m.is_signer) });
        }
        ixs.push(Instruction::new_with_bytes(addr(&ix.program_id)?, &BASE64_STANDARD.decode(ix.data)?, accounts));
    }
    let hash = Hash::from_str(blockhash).map_err(|e| JsError::new(&format!("bad blockhash: {e:?}")))?;
    let config = v1::TransactionConfig::empty()
        .with_compute_unit_limit(cu_limit)
        .with_loaded_accounts_data_size_limit(16 * 1024 * 1024);
    let message = v1::Message::try_compile_with_config(&kp.address(), &ixs, hash, config)
        .map_err(|e| JsError::new(&format!("compile: {e:?}")))?;
    let tx = VersionedTransaction::try_new_typed(VersionedMessage::V2(message), &[&kp])
        .map_err(|e| JsError::new(&format!("sign: {e:?}")))?;
    let wire = wincode::serialize(&tx).map_err(|e| JsError::new(&format!("encode: {e:?}")))?;
    if wire.len() > 8192 {
        return Err(JsError::new(&format!("transaction too large ({} bytes)", wire.len())));
    }
    Ok(serde_json::json!({
        "tx": BASE64_STANDARD.encode(&wire),
        "txid": solana_transaction::txid::to_hex(&tx.txid()),
        "size": wire.len(),
    })
    .to_string())
}
