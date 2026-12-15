//! One-time sign-in links: `rita console link` prints `http://<console>/login/<code>`.
//!
//! The code is 32 random bytes as hex. It is kept in a file of its own in the links directory
//! (`<state>/console-links/<sha256 of the code>`, mode 0600), so a console in another process (the
//! daemon's) can redeem it, and the file never holds the code itself. A code is good once, for
//! five minutes. Its record carries an HMAC of the code and its expiry keyed by the operator token,
//! so a file an agent writes into the directory without the token redeems nothing.

use sha2::{Digest, Sha256};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// How long a link is good for.
pub const VALID_MS: i64 = 5 * 60 * 1000;
const PURPOSE: &str = "rita-console-link/v1";

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// HMAC-SHA256 (RFC 2104).
fn hmac_hex(key: &[u8], msg: &[u8]) -> String {
    let mut k = [0u8; 64];
    match key.len() {
        n if n > 64 => k[..32].copy_from_slice(&Sha256::digest(key)),
        n => k[..n].copy_from_slice(key),
    }
    let inner = Sha256::new().chain_update(k.map(|b| b ^ 0x36)).chain_update(msg).finalize();
    hex(&Sha256::new().chain_update(k.map(|b| b ^ 0x5c)).chain_update(inner).finalize())
}

fn mac(token: &str, code: &str, expires_ms: i64) -> String {
    hmac_hex(token.as_bytes(), format!("{PURPOSE}\n{code}\n{expires_ms}").as_bytes())
}

/// A code is exactly 64 lowercase hex characters; anything else is refused before a file is named.
pub fn well_formed(code: &str) -> bool {
    code.len() == 64 && code.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn record_path(dir: &Path, code: &str) -> PathBuf {
    dir.join(sha256_hex(code.as_bytes()))
}

/// Drop records whose time is up, so the directory does not grow.
fn sweep(dir: &Path, now_ms: i64) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let expired = std::fs::read_to_string(entry.path())
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .and_then(|v| v["expires_ms"].as_i64())
            .is_none_or(|e| e <= now_ms);
        if expired {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Make a new code, valid for [`VALID_MS`]. The caller has already checked the operator token.
pub fn mint(dir: &Path, token: &str, now_ms: i64) -> Result<String, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    sweep(dir, now_ms);
    let code = crate::token::random_hex(32)?;
    let expires_ms = now_ms + VALID_MS;
    let body = serde_json::json!({"v": 1, "expires_ms": expires_ms, "mac": mac(token, &code, expires_ms)});
    let path = record_path(dir, &code);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    f.write_all(body.to_string().as_bytes()).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(code)
}

const UNUSABLE: &str =
    "this sign-in link is not valid: it was used already, it has expired (links last five minutes), \
    or it was never made. Fix: run `rita console link` again in the operator's own terminal.";

/// Read a record and check it, without using it up.
fn check(path: &Path, token: &str, code: &str, now_ms: i64) -> Result<(), String> {
    let text = std::fs::read_to_string(path).map_err(|_| UNUSABLE.to_string())?;
    let v: serde_json::Value = serde_json::from_str(&text).map_err(|_| UNUSABLE.to_string())?;
    let expires_ms = v["expires_ms"].as_i64().ok_or(UNUSABLE)?;
    let good = v["mac"].as_str().is_some_and(|m| crate::token::ct_eq(m, &mac(token, code, expires_ms)));
    if !good || expires_ms <= now_ms {
        return Err(UNUSABLE.into());
    }
    Ok(())
}

/// Is this code still good? Changes nothing.
pub fn peek(dir: &Path, token: &str, code: &str, now_ms: i64) -> Result<(), String> {
    if !well_formed(code) {
        return Err(UNUSABLE.into());
    }
    check(&record_path(dir, code), token, code, now_ms)
}

/// Use a code up. Exactly one caller wins: the record is removed before it is judged, and a
/// caller that cannot remove it (someone else did) is refused.
pub fn redeem(dir: &Path, token: &str, code: &str, now_ms: i64) -> Result<(), String> {
    if !well_formed(code) {
        return Err(UNUSABLE.into());
    }
    let path = record_path(dir, code);
    let claimed = path.with_extension(format!("claimed-{}", crate::token::random_hex(8)?));
    std::fs::rename(&path, &claimed).map_err(|_| UNUSABLE.to_string())?;
    let verdict = check(&claimed, token, code, now_ms);
    let _ = std::fs::remove_file(&claimed);
    verdict
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rita-console-link-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn a_code_is_good_once_and_only_until_it_expires() {
        let d = tmp("once");
        let code = mint(&d, TOKEN, 1_000).unwrap();
        assert!(well_formed(&code));
        let file = record_path(&d, &code);
        assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(!std::fs::read_to_string(&file).unwrap().contains(&code), "the record never holds the code");
        assert!(peek(&d, TOKEN, &code, 2_000).is_ok());
        assert!(redeem(&d, TOKEN, &code, 2_000).is_ok());
        // Seeded red: the second use, an expired code, another token, a malformed code.
        assert!(redeem(&d, TOKEN, &code, 2_000).unwrap_err().contains("rita console link"));
        let late = mint(&d, TOKEN, 1_000).unwrap();
        assert!(redeem(&d, TOKEN, &late, 1_000 + VALID_MS).is_err());
        let other = mint(&d, TOKEN, 1_000).unwrap();
        assert!(redeem(&d, &"f".repeat(64), &other, 2_000).is_err());
        assert!(redeem(&d, TOKEN, "../../etc/passwd", 2_000).is_err());
        assert!(redeem(&d, TOKEN, &code.to_uppercase(), 2_000).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Red: a record written without the operator token (as an agent could) redeems nothing.
    #[test]
    fn a_forged_record_is_refused() {
        let d = tmp("forged");
        std::fs::create_dir_all(&d).unwrap();
        let code = "a".repeat(64);
        let body = serde_json::json!({"v": 1, "expires_ms": i64::MAX, "mac": mac("not-the-token", &code, i64::MAX)});
        std::fs::write(record_path(&d, &code), body.to_string()).unwrap();
        assert!(redeem(&d, TOKEN, &code, 0).is_err());
        let body = serde_json::json!({"v": 1, "expires_ms": i64::MAX, "mac": mac(TOKEN, &code, i64::MAX)});
        std::fs::write(record_path(&d, &code), body.to_string()).unwrap();
        assert!(redeem(&d, TOKEN, &code, 0).is_ok(), "the same record keyed by the token is good");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn minting_sweeps_expired_records() {
        let d = tmp("sweep");
        let old = mint(&d, TOKEN, 0).unwrap();
        let _new = mint(&d, TOKEN, VALID_MS + 1).unwrap();
        assert!(!record_path(&d, &old).exists());
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn hmac_matches_rfc_4231_case_2() {
        assert_eq!(
            hmac_hex(b"Jefe", b"what do ya want for nothing?"),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }
}
