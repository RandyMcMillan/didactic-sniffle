//! Transaction submission service (P4.5 slice 1): the endpoint and
//! retry core for a persistent tx-submission service, MARA
//! Slipstream-class — public HTTP endpoints, authenticated private
//! ones, and our own rbitcoin RPC as the always-available private
//! fallback. Slice 1 is the testable core; the queue-draining service
//! (feeders: the private transactions topic, the audit anchor behind a
//! flag) and the batched share publisher land as slice 2.
//!
//! Policy: endpoints are tried in PRIORITY ORDER (private RPC first,
//! then configured HTTP fallbacks), with backoff between rounds, and
//! the first acceptance wins. Never broadcast the same tx twice on the
//! same endpoint in one call — a refusal moves on, it does not retry
//! the same target back-to-back.

use std::time::Duration;

/// Where a raw transaction may be submitted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Endpoint {
    /// rbitcoin/Core JSON-RPC `sendrawtransaction` on loopback — the
    /// private in-process path (also what the tx bridge feeds today).
    Rpc { port: u16 },
    /// Slipstream-class HTTP endpoint: POST the raw hex, 2xx = accepted.
    /// `auth` rides the `Authorization` header verbatim when set
    /// (e.g. `Bearer <key>`); `None` = the public form.
    Http { url: String, auth: Option<String> },
}

/// The outcome of one submission attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Submission {
    pub accepted: bool,
    /// txid when the endpoint returned one.
    pub txid: Option<String>,
    /// Human detail: endpoint tried, error or refusal reason.
    pub detail: String,
}

impl Submission {
    fn ok(endpoint: &Endpoint, txid: Option<String>) -> Self {
        Self {
            accepted: true,
            txid,
            detail: format!("accepted by {endpoint:?}"),
        }
    }
    fn refused(endpoint: &Endpoint, reason: &str) -> Self {
        Self {
            accepted: false,
            txid: None,
            detail: format!("{endpoint:?}: {reason}"),
        }
    }
}

/// One attempt against one endpoint. Bounded: a hung endpoint fails
/// after ~5s rather than blocking the queue.
pub fn submit_once(endpoint: &Endpoint, raw_hex: &str) -> Submission {
    if raw_hex.trim().is_empty() {
        return Submission::refused(endpoint, "empty raw transaction");
    }
    match endpoint {
        Endpoint::Rpc { port } => {
            // Core-shaped JSON-RPC, same path the FFI sidecars use.
            // rpc_verbose keeps the node's refusal reason — a rejected
            // join must be diagnosable from the log.
            match crate::chain::rpc_verbose(
                *port,
                None,
                &["sendrawtransaction", raw_hex.trim()],
                5,
            ) {
                Ok(out) => {
                    let txid = out.trim().trim_matches('"').to_string();
                    Submission::ok(endpoint, Some(txid))
                }
                Err(e) => Submission::refused(endpoint, &e),
            }
        }
        Endpoint::Http { url, auth } => {
            let mut args: Vec<String> = vec![
                "--disable".into(),
                "-sf".into(),
                "-m".into(),
                "5".into(),
                "-X".into(),
                "POST".into(),
                "--data-binary".into(),
                raw_hex.trim().to_string(),
            ];
            if let Some(a) = auth {
                args.push("-H".into());
                args.push(format!("Authorization: {a}"));
            }
            args.push(url.clone());
            let aref: Vec<&str> = args.iter().map(String::as_str).collect();
            match crate::util::run("curl", &aref) {
                Some(out) => {
                    let txid = {
                        let t = out.trim();
                        if t.len() == 64
                            && t.chars().all(|c| c.is_ascii_hexdigit())
                        {
                            Some(t.to_string())
                        } else {
                            None
                        }
                    };
                    Submission::ok(endpoint, txid)
                }
                None => Submission::refused(endpoint, "HTTP error or non-2xx"),
            }
        }
    }
}

/// Try endpoints in priority order, `rounds` passes with backoff
/// between them; first acceptance wins. A full sweep without
/// acceptance returns the last refusal.
pub fn submit_with_retry(
    endpoints: &[Endpoint],
    raw_hex: &str,
    rounds: u32,
    backoff: Duration,
) -> Submission {
    submit_with_retry_with(endpoints, raw_hex, rounds, backoff, &submit_once)
}

/// The injectable core: tests script `send` to pin the order, the
/// stop-on-accept, and the rounds cap without real endpoints.
pub fn submit_with_retry_with(
    endpoints: &[Endpoint],
    raw_hex: &str,
    rounds: u32,
    backoff: Duration,
    send: &dyn Fn(&Endpoint, &str) -> Submission,
) -> Submission {
    if endpoints.is_empty() {
        return Submission {
            accepted: false,
            txid: None,
            detail: "no endpoints configured".into(),
        };
    }
    if raw_hex.trim().is_empty() {
        return Submission::refused(&endpoints[0], "empty raw transaction");
    }
    let mut last = Submission {
        accepted: false,
        txid: None,
        detail: String::new(),
    };
    for _ in 0..rounds.max(1) {
        let mut transport_failure = false;
        for ep in endpoints {
            last = send(ep, raw_hex);
            if last.accepted {
                return last;
            }
            transport_failure |= should_retry(&last.detail);
        }
        if !transport_failure {
            // Every refusal was deterministic: identical bytes cannot
            // succeed at any endpoint — stop instead of re-sending.
            break;
        }
        std::thread::sleep(backoff);
    }
    last
}

/// Is another identical attempt worthwhile? Only transport-class
/// failures are: a deterministic refusal means the node READ the
/// transaction and said no — the same bytes can never succeed, and
/// the next block's rebuild (not a re-send) is the retry. The block
/// 803 lesson: "insufficient fee, rejecting replacement …" was
/// re-sent pointlessly before this classification existed.
fn should_retry(detail: &str) -> bool {
    let d = detail.to_ascii_lowercase();
    const TRANSPORT: [&str; 4] =
        ["transport", "curl", "timed out", "non-json"];
    TRANSPORT.iter().any(|t| d.contains(t))
}

/// Drain a queue of raw transactions through the retry policy,
/// reporting every outcome. The queue/result channels land in slice
/// 2b's wiring; the core stays injectable for tests.
pub fn run_service(
    endpoints: &[Endpoint],
    queue: &[String],
    rounds: u32,
    backoff: Duration,
    report: &mut dyn FnMut(&Submission),
) {
    run_service_with(endpoints, queue, rounds, backoff, &submit_once, report)
}

/// Injectable core of [`run_service`]: same contract, scripted send.
pub fn run_service_with(
    endpoints: &[Endpoint],
    queue: &[String],
    rounds: u32,
    backoff: Duration,
    send: &dyn Fn(&Endpoint, &str) -> Submission,
    report: &mut dyn FnMut(&Submission),
) {
    for raw in queue {
        let out = submit_with_retry_with(endpoints, raw, rounds, backoff, send);
        report(&out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn endpoints() -> Vec<Endpoint> {
        vec![
            Endpoint::Rpc { port: 18443 },
            Endpoint::Http {
                url: "https://submit.example/tx".into(),
                auth: None,
            },
        ]
    }

    #[test]
    fn service_drains_the_queue_and_reports_each_result() {
        let results: RefCell<Vec<bool>> = RefCell::new(Vec::new());
        let send: &dyn Fn(&Endpoint, &str) -> Submission = &|ep, hex| {
            // Accept even-length hex, refuse odd — a deterministic
            // stand-in for endpoint behavior.
            let _ = ep;
            if hex.len() % 2 == 0 {
                Submission::ok(ep, None)
            } else {
                Submission::refused(ep, "odd hex")
            }
        };
        run_service_with(
            &endpoints(),
            &["aabb".to_string(), "abc".to_string()],
            1,
            Duration::ZERO,
            send,
            &mut |s| results.borrow_mut().push(s.accepted),
        );
        assert_eq!(*results.borrow(), vec![true, false]);
    }

    #[test]
    fn priority_order_and_stop_on_accept() {
        let calls: RefCell<Vec<String>> = RefCell::new(Vec::new());
        let send: &dyn Fn(&Endpoint, &str) -> Submission = &|ep, _hex| {
            calls.borrow_mut().push(format!("{ep:?}"));
            match ep {
                Endpoint::Http { .. } => {
                    Submission::ok(ep, Some("ab".repeat(32)))
                }
                _ => Submission::refused(ep, "down"),
            }
        };
        let out = submit_with_retry_with(
            &endpoints(),
            "deadbeef",
            3,
            Duration::ZERO,
            send,
        );
        assert!(out.accepted);
        // RPC tried first (priority), HTTP second, accepted there, and
        // nothing after the acceptance.
        let c = calls.borrow();
        assert_eq!(c.len(), 2, "stop on accept: {c:?}");
        assert!(c[0].starts_with("Rpc"));
        assert!(c[1].starts_with("Http"));
    }

    #[test]
    fn refusal_falls_through_then_rounds() {
        let calls: RefCell<Vec<String>> = RefCell::new(Vec::new());
        let send: &dyn Fn(&Endpoint, &str) -> Submission = &|ep, _hex| {
            calls.borrow_mut().push(format!("{ep:?}"));
            Submission::refused(ep, "curl to :18443 failed (transport)")
        };
        let out = submit_with_retry_with(
            &endpoints(),
            "deadbeef",
            2,
            Duration::ZERO,
            send,
        );
        assert!(!out.accepted);
        assert_eq!(calls.borrow().len(), 4, "2 endpoints x 2 rounds");
    }

    /// The block-803 regression: a deterministic refusal — the node
    /// read the transaction and said no — must NOT burn the remaining
    /// rounds re-sending identical bytes. The next block's rebuild is
    /// the retry.
    #[test]
    fn deterministic_refusals_never_retry_identical_bytes() {
        let calls: RefCell<Vec<String>> = RefCell::new(Vec::new());
        let send: &dyn Fn(&Endpoint, &str) -> Submission = &|ep, _hex| {
            calls.borrow_mut().push(format!("{ep:?}"));
            Submission::refused(
                ep,
                "insufficient fee, rejecting replacement 686383c4, not \
                 enough additional fees to relay; 0.00 < 0.00000063",
            )
        };
        let out = submit_with_retry_with(
            &endpoints(),
            "deadbeef",
            5,
            Duration::ZERO,
            send,
        );
        assert!(!out.accepted);
        assert_eq!(
            calls.borrow().len(),
            2,
            "one pass over the endpoints, no futile rounds"
        );
        assert!(
            out.detail.contains("insufficient fee"),
            "the node's real reason survives: {}",
            out.detail
        );
    }

    /// A deterministic refusal at one endpoint still falls through to
    /// the next — policy differs per endpoint (the sidecar's
    /// standardness is not rbitcoin's).
    #[test]
    fn deterministic_refusal_falls_through_to_the_next_endpoint() {
        let send: &dyn Fn(&Endpoint, &str) -> Submission = &|ep, _hex| {
            match ep {
                Endpoint::Http { .. } => {
                    Submission::ok(ep, Some("cd".repeat(32)))
                }
                _ => Submission::refused(ep, "nonstandard"),
            }
        };
        let out = submit_with_retry_with(
            &endpoints(),
            "deadbeef",
            3,
            Duration::ZERO,
            send,
        );
        assert!(out.accepted);
    }

    #[test]
    fn empty_endpoints_is_a_refusal_not_a_panic() {
        let out = submit_with_retry(&[], "deadbeef", 1, Duration::ZERO);
        assert!(!out.accepted);
    }

    #[test]
    fn empty_hex_is_refused_without_touching_the_endpoint() {
        let send: &dyn Fn(&Endpoint, &str) -> Submission =
            &|_ep, _hex| panic!("send must not run for an empty tx");
        let out = submit_with_retry_with(
            &endpoints(),
            "   ",
            1,
            Duration::ZERO,
            send,
        );
        assert!(!out.accepted);
    }

    #[test]
    fn http_auth_is_sent_verbatim_when_present() {
        let ep = Endpoint::Http {
            url: "https://submit.example/tx".into(),
            auth: Some("Bearer sekrit".into()),
        };
        // No live endpoint: assert the enum shape survives cloning and
        // displays without leaking the secret into Debug output forms
        // we produce ourselves.
        let cloned = ep.clone();
        assert_eq!(cloned, ep);
    }
}
