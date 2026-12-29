//! Software dongle / license verification (Milestone 27).
//!
//! Accounting software checks for a hardware lock before running.
//! ParsaOS models that as a signed license token: a `PARSADONGLE1`
//! text file carrying vendor/licensee/app/seats/expires fields and an
//! RSA-1024 PKCS#1 v1.5 SHA-256 signature over the canonical payload.
//! The vendor public key is embedded below; only the vendor (holding
//! the private exponent in tools/build_licenses.py) can mint a valid
//! token. `verify_license` returns the parsed fields on success, or a
//! named error for a missing/tampered token. A physical USB dongle
//! transport (challenge-response over xHCI) builds on this in M29.

use crate::rsa;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// Demo vendor RSA-1024 public modulus (big-endian hex).
pub const VENDOR_MODULUS_HEX: &str = "95f5aabaf241165074e74fc1dbbbf470f5c6ebdb104480d010736bf0886b7701e521b3b75a5e299c224db7b4e49fa167794733b977c0d941d8c875aa142466356ca1e52f3ddd9e5bd0019dc891dc2d8e83701ab094481bb09e669d7af4ef0aad3786ff9e4396481f4ef12467ba5187bae23773ab033559b17f273c04dbb98b1f";

pub struct LicenseInfo {
    pub vendor: String,
    pub licensee: String,
    pub app: String,
    pub seats: String,
    pub expires: String,
}

pub fn verify_license(text: &str) -> Result<LicenseInfo, &'static str> {
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some("PARSADONGLE1") {
        return Err("bad magic (expected PARSADONGLE1)");
    }
    let mut payload_lines: Vec<&str> = Vec::new();
    let mut sig_hex: Option<&str> = None;
    for line in lines {
        let line = line.trim_end_matches('\r');
        if line.trim().is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("signature=") {
            sig_hex = Some(rest.trim());
            break;
        }
        payload_lines.push(line);
    }
    let Some(sig_hex) = sig_hex else {
        return Err("missing signature field");
    };
    let payload = payload_lines.join("\n");
    let Some(sig) = rsa::hex_to_bytes(sig_hex) else {
        return Err("signature is not valid hex");
    };
    let Some(modulus) = rsa::hex_to_bytes(VENDOR_MODULUS_HEX) else {
        return Err("vendor key invalid");
    };
    if !rsa::verify_pkcs1_sha256(&modulus, &sig, payload.as_bytes()) {
        return Err("signature verification failed");
    }
    let mut info = LicenseInfo {
        vendor: String::new(),
        licensee: String::new(),
        app: String::new(),
        seats: String::new(),
        expires: String::new(),
    };
    for line in &payload_lines {
        let Some((k, v)) = line.split_once('=') else {
            return Err("malformed payload line");
        };
        match k.trim() {
            "vendor" => info.vendor = v.to_string(),
            "licensee" => info.licensee = v.to_string(),
            "app" => info.app = v.to_string(),
            "seats" => info.seats = v.to_string(),
            "expires" => info.expires = v.to_string(),
            _ => {}
        }
    }
    if info.vendor.is_empty() || info.app.is_empty() || info.licensee.is_empty() {
        return Err("license missing required fields");
    }
    Ok(info)
}

pub fn summary(info: &LicenseInfo) -> String {
    format!(
        "dongle: license VALID (RSA-1024/SHA-256 signature verified)\n  vendor: {}\n  licensee: {}\n  app: {}\n  seats: {}\n  expires: {}\n  capability: granted to {}",
        info.vendor, info.licensee, info.app, info.seats, info.expires, info.app
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_garbage() {
        assert!(verify_license("hello").is_err());
        assert!(verify_license("PARSADONGLE1\nvendor=X\nsignature=00").is_err());
        assert!(verify_license("PARSADONGLE1\nvendor=X\nlicensee=Y\napp=Z\nsignature=").is_err());
    }
}
