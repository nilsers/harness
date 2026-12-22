#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Dependency-free SHA-256 (FIPS 180-4), RFC 4648 base64/base64url, and PKCE S256 helpers.

use anyhow::{Context, Result};
use std::io::Read;

pub use harness_code::crypto::{sha256_bytes, sha256_hex};

/// Standard RFC 4648 §4 base64 encoder with `=` padding.
pub fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    encode_base64_with(input, TABLE, true)
}

/// Standard RFC 4648 §4 base64 decoder (ignores ASCII whitespace).
pub fn base64_decode(input: &str) -> Result<Vec<u8>> {
    let bytes: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    if !bytes.len().is_multiple_of(4) {
        anyhow::bail!("invalid base64 length ({})", bytes.len());
    }
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    for (idx, chunk) in bytes.chunks_exact(4).enumerate() {
        let is_last = (idx + 1) * 4 == bytes.len();
        let mut vals = [0u8; 4];
        let mut pad = 0usize;
        for (i, &b) in chunk.iter().enumerate() {
            if b == b'=' {
                if !is_last || i < 2 || (i == 2 && chunk[3] != b'=') {
                    anyhow::bail!("unexpected base64 padding");
                }
                pad += 1;
                vals[i] = 0;
            } else {
                vals[i] = decode_base64_byte(b)
                    .ok_or_else(|| anyhow::anyhow!("invalid base64 byte 0x{b:02x}"))?;
            }
        }
        let n = ((vals[0] as u32) << 18)
            | ((vals[1] as u32) << 12)
            | ((vals[2] as u32) << 6)
            | (vals[3] as u32);
        out.push(((n >> 16) & 0xFF) as u8);
        if pad < 2 {
            out.push(((n >> 8) & 0xFF) as u8);
        }
        if pad < 1 {
            out.push((n & 0xFF) as u8);
        }
    }
    Ok(out)
}

fn decode_base64_byte(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// URL-safe RFC 4648 §5 base64url encoder without `=` padding (used for OAuth PKCE S256).
pub fn base64url_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    encode_base64_with(input, TABLE, false)
}

fn encode_base64_with(input: &[u8], table: &[u8; 64], pad: bool) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;

        out.push(table[((n >> 18) & 0x3F) as usize] as char);
        out.push(table[((n >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(table[((n >> 6) & 0x3F) as usize] as char);
        } else if pad {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(table[(n & 0x3F) as usize] as char);
        } else if pad {
            out.push('=');
        }
    }
    out
}

/// Computes RFC 7636 PKCE `S256` `code_challenge = BASE64URL-ENCODE(SHA256(ASCII(code_verifier)))`.
pub fn pkce_s256_challenge(verifier: &str) -> String {
    base64url_encode(&sha256_bytes(verifier.as_bytes()))
}

/// Fills `buf` from the operating system CSPRNG.
pub fn fill_random_bytes(buf: &mut [u8]) -> Result<()> {
    let mut file =
        std::fs::File::open("/dev/urandom").context("failed to open /dev/urandom for CSPRNG")?;
    file.read_exact(buf)
        .context("failed to read random bytes from /dev/urandom")?;
    Ok(())
}

/// Generates a 43-character (256-bit) RFC 7636 PKCE `code_verifier`.
pub fn generate_pkce_verifier() -> Result<String> {
    let mut buf = [0u8; 32];
    fill_random_bytes(&mut buf)?;
    Ok(base64url_encode(&buf))
}

/// Generates a 22-character (128-bit) OAuth `state` nonce.
pub fn generate_oauth_state() -> Result<String> {
    let mut buf = [0u8; 16];
    fill_random_bytes(&mut buf)?;
    Ok(base64url_encode(&buf))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_nist_test_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn base64_matches_standard_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"nvim"), "bnZpbQ==");
        assert_eq!(base64_encode(b"-S"), "LVM=");
        assert_eq!(
            base64_encode(b"Apply 3 to add, 1 to change, 0 to destroy?"),
            "QXBwbHkgMyB0byBhZGQsIDEgdG8gY2hhbmdlLCAwIHRvIGRlc3Ryb3k/"
        );
    }

    #[test]
    fn base64_decode_round_trips_and_rejects_invalid() {
        for input in [
            b"".as_slice(),
            b"f",
            b"fo",
            b"foo",
            b"hello world!",
            &[0, 1, 255, 128, 64],
        ] {
            let enc = base64_encode(input);
            let dec = base64_decode(&enc).unwrap_or_else(|e| panic!("valid base64: {e}"));
            assert_eq!(dec, input);
        }
        assert!(base64_decode("abc").is_err());
        assert!(base64_decode("ab=d").is_err());
        assert!(base64_decode("ab*d").is_err());
    }

    #[test]
    fn pkce_s256_matches_rfc7636_appendix_b_vector() {
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(
            pkce_s256_challenge(verifier),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn random_pkce_verifier_and_state_are_unique_and_valid_length() {
        let v1 = generate_pkce_verifier().unwrap();
        let v2 = generate_pkce_verifier().unwrap();
        assert_eq!(v1.len(), 43);
        assert_ne!(v1, v2);

        let s1 = generate_oauth_state().unwrap();
        let s2 = generate_oauth_state().unwrap();
        assert_eq!(s1.len(), 22);
        assert_ne!(s1, s2);
    }
}
