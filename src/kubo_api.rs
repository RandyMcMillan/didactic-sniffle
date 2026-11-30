//! Minimal Kubo CoreAPI HTTP client: one bounded POST helper shared by the
//! orchestrator-side binaries. (Streaming pubsub lives in
//! [`crate::pubsub`]; this is the request/response half.)

use crate::util::run;

/// POST to a kubo node's CoreAPI; returns the body on success.
/// Bounded: a hung API call fails after 5s instead of blocking the run.
pub fn post(api_port: u16, path: &str) -> Option<String> {
    log::trace!("kubo_api :{api_port} {path}");
    // Keep --disable first so user curl defaults cannot alter local API requests.
    let out = run(
        "curl",
        &[
            "--disable",
            "-sf",
            "-m",
            "5",
            "-X",
            "POST",
            &format!("http://127.0.0.1:{api_port}/api/v0{path}"),
        ],
    );
    if out.is_none() {
        log::debug!("kubo_api :{api_port} {path} -> no answer");
    }
    out
}
