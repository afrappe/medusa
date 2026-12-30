use std::fs;
use std::path::Path;

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use rand::RngCore;

use crate::error::CfgcError;

/// Generates a fresh Ed25519 signing/verifying keypair using OS CSPRNG.
pub fn generate_keypair() -> (SigningKey, VerifyingKey) {
    let mut secret = [0u8; 32];
    rand::rng().fill_bytes(&mut secret);
    let signing_key = SigningKey::from_bytes(&secret);
    let verifying_key = signing_key.verifying_key();
    (signing_key, verifying_key)
}

/// Writes an Ed25519 keypair as hex-encoded files (`priv.key` and `pub.key`).
pub fn write_keypair(private_path: &Path, public_path: &Path) -> Result<VerifyingKey, CfgcError> {
    let (signing_key, verifying_key) = generate_keypair();

    ensure_parent_dir(private_path)?;
    ensure_parent_dir(public_path)?;

    let priv_hex = format!("{}\n", hex::encode(signing_key.to_bytes()));
    let pub_hex = format!("{}\n", hex::encode(verifying_key.to_bytes()));

    fs::write(private_path, priv_hex).map_err(|source| CfgcError::Io {
        path: private_path.to_path_buf(),
        source,
    })?;
    fs::write(public_path, pub_hex).map_err(|source| CfgcError::Io {
        path: public_path.to_path_buf(),
        source,
    })?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(private_path, fs::Permissions::from_mode(0o600)).map_err(|source| {
            CfgcError::Io {
                path: private_path.to_path_buf(),
                source,
            }
        })?;
    }

    Ok(verifying_key)
}

/// Loads a 32-byte Ed25519 private signing key (accepts raw 32 bytes or 64-char hex).
pub fn load_signing_key(path: &Path) -> Result<SigningKey, CfgcError> {
    let raw = fs::read(path).map_err(|source| CfgcError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let bytes = decode_32_byte_key(&raw)?;
    Ok(SigningKey::from_bytes(&bytes))
}

/// Loads a 32-byte Ed25519 public verifying key (accepts raw 32 bytes or 64-char hex).
pub fn load_verifying_key(path: &Path) -> Result<VerifyingKey, CfgcError> {
    let raw = fs::read(path).map_err(|source| CfgcError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let bytes = decode_32_byte_key(&raw)?;
    VerifyingKey::from_bytes(&bytes).map_err(|err| CfgcError::InvalidKey(err.to_string()))
}

/// Signs raw `.wasm` bytes using Ed25519 and returns the 64-byte signature.
pub fn sign_bytes(signing_key: &SigningKey, payload: &[u8]) -> Signature {
    signing_key.sign(payload)
}

/// Strictly verifies a 64-byte Ed25519 signature over `payload`.
pub fn verify_bytes(
    verifying_key: &VerifyingKey,
    payload: &[u8],
    sig_bytes: &[u8],
) -> Result<(), CfgcError> {
    let sig_array: [u8; 64] = sig_bytes.try_into().map_err(|_| {
        CfgcError::InvalidSignature(format!(
            "expected 64-byte Ed25519 signature, got {} bytes",
            sig_bytes.len()
        ))
    })?;
    let signature = Signature::from_bytes(&sig_array);
    verifying_key
        .verify_strict(payload, &signature)
        .map_err(|err| CfgcError::InvalidSignature(err.to_string()))
}

/// Signs a `.wasm` file on disk and writes the raw 64-byte signature to `output_sig_path`.
pub fn sign_wasm_file(
    key_path: &Path,
    wasm_path: &Path,
    output_sig_path: &Path,
) -> Result<Signature, CfgcError> {
    let signing_key = load_signing_key(key_path)?;
    let wasm_bytes = fs::read(wasm_path).map_err(|source| CfgcError::Io {
        path: wasm_path.to_path_buf(),
        source,
    })?;

    let signature = sign_bytes(&signing_key, &wasm_bytes);
    ensure_parent_dir(output_sig_path)?;
    fs::write(output_sig_path, signature.to_bytes()).map_err(|source| CfgcError::Io {
        path: output_sig_path.to_path_buf(),
        source,
    })?;

    Ok(signature)
}

fn decode_32_byte_key(raw: &[u8]) -> Result<[u8; 32], CfgcError> {
    if raw.len() == 32 {
        let mut arr = [0u8; 32];
        arr.copy_from_slice(raw);
        return Ok(arr);
    }

    let text = std::str::from_utf8(raw)
        .map_err(|err| {
            CfgcError::InvalidKey(format!("key file is neither raw 32B nor UTF-8 hex: {err}"))
        })?
        .trim();
    let decoded = hex::decode(text)
        .map_err(|err| CfgcError::InvalidKey(format!("invalid hex key encoding: {err}")))?;
    decoded.try_into().map_err(|vec: Vec<u8>| {
        CfgcError::InvalidKey(format!("expected 32-byte key, got {} bytes", vec.len()))
    })
}

fn ensure_parent_dir(path: &Path) -> Result<(), CfgcError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|source| CfgcError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
    }
    Ok(())
}
