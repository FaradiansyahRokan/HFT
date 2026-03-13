//! HyperLiquid EIP-712 Signer
//!
//! HyperLiquid menggunakan EIP-712 untuk sign semua orders.
//! Flow:
//!   1. Encode action ke msgpack
//!   2. Hitung connection_id = keccak256(action_bytes + nonce_bytes)
//!   3. Build PhantomAgent struct dan sign dengan private key
//!   4. Kirim signature bersama order ke /exchange

use anyhow::{anyhow, Result};
use k256::ecdsa::{SigningKey, signature::hazmat::PrehashSigner};
use sha3::{Keccak256, Digest};
use serde::Serialize;

// ─── Constants ────────────────────────────────────────────────────────────────

/// HyperLiquid mainnet chain ID untuk EIP-712
const HL_CHAIN_ID: u64 = 1337;
/// Source byte untuk mainnet = "a"
const MAINNET_SOURCE: &str = "a";

// ─── EIP-712 Helper ───────────────────────────────────────────────────────────

fn keccak256(data: &[u8]) -> [u8; 32] {
    let mut h = Keccak256::new();
    h.update(data);
    h.finalize().into()
}

/// Pad u256 value (dari u64) ke 32 bytes big-endian
fn pad32_u64(v: u64) -> [u8; 32] {
    let mut out = [0u8; 32];
    out[24..32].copy_from_slice(&v.to_be_bytes());
    out
}

/// Pad address (20 bytes) ke 32 bytes
fn pad32_addr(addr: &[u8; 20]) -> [u8; 32] {
    let mut out = [0u8; 32];
    out[12..32].copy_from_slice(addr);
    out
}

// ─── Domain Separator (cached, karena selalu sama) ────────────────────────────

fn compute_domain_separator() -> [u8; 32] {
    let type_hash = keccak256(
        b"EIP712Domain(string name,string version,uint256 chainId,address verifyingContract)"
    );
    let name_hash    = keccak256(b"Exchange");
    let version_hash = keccak256(b"1");

    let mut encoded = Vec::with_capacity(5 * 32);
    encoded.extend_from_slice(&type_hash);
    encoded.extend_from_slice(&name_hash);
    encoded.extend_from_slice(&version_hash);
    encoded.extend_from_slice(&pad32_u64(HL_CHAIN_ID));
    encoded.extend_from_slice(&[0u8; 32]); // zero address
    keccak256(&encoded)
}

lazy_static::lazy_static! {
    static ref DOMAIN_SEPARATOR: [u8; 32] = compute_domain_separator();
}

// ─── HyperLiquid Signer ───────────────────────────────────────────────────────

pub struct HlSigner {
    signing_key: SigningKey,
    pub address: [u8; 20],
}

impl HlSigner {
    /// Buat signer dari hex private key
    /// private_key: "0x..." atau tanpa prefix
    pub fn from_hex_key(private_key: &str) -> Result<Self> {
        let key_str = private_key.strip_prefix("0x").unwrap_or(private_key);
        let key_bytes = hex::decode(key_str)
            .map_err(|e| anyhow!("Invalid private key hex: {e}"))?;

        let signing_key = SigningKey::from_slice(&key_bytes)
            .map_err(|e| anyhow!("Invalid private key: {e}"))?;

        // Derive address dari public key
        let verifying_key = signing_key.verifying_key();
        let pubkey_bytes = verifying_key.to_encoded_point(false);
        let pubkey_uncompressed = pubkey_bytes.as_bytes();
        // Skip first byte (0x04 prefix), take remaining 64 bytes
        let hash = keccak256(&pubkey_uncompressed[1..]);
        let mut address = [0u8; 20];
        address.copy_from_slice(&hash[12..]);

        Ok(Self { signing_key, address })
    }

    /// Address sebagai hex string (0x...)
    pub fn address_hex(&self) -> String {
        format!("0x{}", hex::encode(self.address))
    }

    /// Sign sebuah action untuk dikirim ke HyperLiquid
    /// Returns (nonce, signature_hex)
    pub fn sign_action<T: Serialize>(
        &self,
        action: &T,
        vault_address: Option<&[u8; 20]>,
    ) -> Result<(u64, String)> {
        let nonce = current_time_ms();

        // Encode action ke msgpack
        let action_bytes = rmp_serde::to_vec_named(action)
            .map_err(|e| anyhow!("Msgpack encode failed: {e}"))?;

        // connection_id = keccak256(action_bytes + nonce_be + vault_address)
        let mut conn_data = Vec::with_capacity(action_bytes.len() + 8 + 20);
        conn_data.extend_from_slice(&action_bytes);
        conn_data.extend_from_slice(&nonce.to_be_bytes());
        // Vault address atau zero address
        let vault = vault_address.copied().unwrap_or([0u8; 20]);
        conn_data.extend_from_slice(&vault);
        let connection_id = keccak256(&conn_data);

        // PhantomAgent struct hash
        // Type: "Agent(string source,bytes32 connectionId)"
        let agent_type_hash = keccak256(b"Agent(string source,bytes32 connectionId)");
        let source_hash = keccak256(MAINNET_SOURCE.as_bytes());

        let mut struct_data = Vec::with_capacity(3 * 32);
        struct_data.extend_from_slice(&agent_type_hash);
        struct_data.extend_from_slice(&source_hash);
        struct_data.extend_from_slice(&connection_id);
        let struct_hash = keccak256(&struct_data);

        // EIP-712 final hash: \x19\x01 || domain_separator || struct_hash
        let mut digest_data = Vec::with_capacity(2 + 32 + 32);
        digest_data.extend_from_slice(b"\x19\x01");
        digest_data.extend_from_slice(&*DOMAIN_SEPARATOR);
        digest_data.extend_from_slice(&struct_hash);
        let digest = keccak256(&digest_data);

        // Sign dengan k256 (recoverable ECDSA)
        let (sig, recovery_id) = self.signing_key
            .sign_prehash_recoverable(&digest)
            .map_err(|e| anyhow!("Signing failed: {e}"))?;

        // Build r, s, v
        let sig_bytes = sig.to_bytes();
        let r = &sig_bytes[..32];
        let s = &sig_bytes[32..];
        let v = recovery_id.to_byte() + 27u8; // Ethereum convention

        // Format: "0x" + r(32) + s(32) + v(1) as hex
        let mut full_sig = Vec::with_capacity(65);
        full_sig.extend_from_slice(r);
        full_sig.extend_from_slice(s);
        full_sig.push(v);
        let sig_hex = format!("0x{}", hex::encode(&full_sig));

        Ok((nonce, sig_hex))
    }
}

fn current_time_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_signer_from_key() {
        // Test dengan dummy key (tidak untuk production)
        let key = "0xac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";
        let signer = HlSigner::from_hex_key(key).unwrap();
        println!("Address: {}", signer.address_hex());
        // Hardhat/Anvil default address
        assert_eq!(
            signer.address_hex().to_lowercase(),
            "0xf39fd6e51aad88f6f4ce6ab8827279cfffb92266"
        );
    }

    #[test]
    fn test_domain_separator() {
        // Domain separator harus selalu sama (deterministic)
        let ds1 = compute_domain_separator();
        let ds2 = compute_domain_separator();
        assert_eq!(ds1, ds2);
        // Tidak boleh semua zero
        assert_ne!(ds1, [0u8; 32]);
    }
}