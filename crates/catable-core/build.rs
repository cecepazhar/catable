use std::env;
use std::process::ExitCode;

fn main() -> ExitCode {
    let profile = env::var("PROFILE").unwrap_or_default();
    let is_release = profile == "release";

    // Re-run if the pubkey env var changes
    println!("cargo:rerun-if-env-changed=CATABLE_PRO_LICENSE_PUBKEY_V1");
    println!("cargo:rerun-if-env-changed=CATERM_PRO_LICENSE_PUBKEY_V1");

    if is_release {
        let has_key = env::var("CATABLE_PRO_LICENSE_PUBKEY_V1")
            .or_else(|_| env::var("CATERM_PRO_LICENSE_PUBKEY_V1"))
            .map(|v| !v.trim().is_empty())
            .unwrap_or(false);

        if !has_key {
            eprintln!(
                "error: RELEASE BUILD requires a license public key.\n\
                 Set CATABLE_PRO_LICENSE_PUBKEY_V1 (or CATERM_PRO_LICENSE_PUBKEY_V1) \
                 to the 64-hex-char Ed25519 public key (from GCC's cmd/caterm-pro-keygen).\n\
                 The hardcoded fallback is not allowed in release builds.\n\
                 For local dev/testing, use `cargo build` (debug profile) which permits \
                 the fallback key."
            );
            return ExitCode::FAILURE;
        }
    }

    ExitCode::SUCCESS
}
