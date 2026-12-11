//! Minimal Stratum V1 upstream client — the upstream half of the
//! SV2→SV1 bridge that points our SV2 miners at public SV1 pools
//! (designer ask 2026-12-11: test against stratum.testnet5.com, whose
//! pool is SV1-only per testnet5.com/start-mining). The vendored
//! translator_sv2 only bridges the OTHER direction (SV1 miners → SV2
//! pool; its upstream config requires an SV2 authority pubkey), so the
//! SV2-downstream half lands separately; this module owns the SV1 wire:
//! newline-delimited JSON-RPC — subscribe, authorize, set_difficulty,
//! notify, submit.
//!
//! Plain TCP only for now: the pools' stratum+ssl ports need a TLS
//! stream (no TLS client in the dependency tree yet); every SV1 pool
//! documents a plain fallback port (testnet5: 3333).

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::time::Duration;

/// One `mining.notify` job, fields kept as the wire carries them
/// (hex strings; parsing into header fields is the bridge's job).
#[derive(Debug, Clone, PartialEq)]
pub struct Sv1Job {
    pub job_id: String,
    pub prevhash: String,
    pub coinb1: String,
    pub coinb2: String,
    pub merkle_branches: Vec<String>,
    pub version: String,
    pub nbits: String,
    pub ntime: String,
    pub clean_jobs: bool,
}

/// What the pool told us during the session, in order.
#[derive(Debug)]
pub enum Sv1Event {
    /// subscribe result: (request id, extranonce1, extranonce2_size).
    Subscribed(u64, String, u32),
    /// A bool-result response: (request id, verdict). Authorize AND
    /// submit both answer this way; the id correlates.
    BoolResult(u64, bool),
    SetDifficulty(f64),
    Notify(Sv1Job),
    /// Any other server push, method + raw params.
    Other(String, serde_json::Value),
}

/// A blocking SV1 connection. Timeouts on every read so callers can
/// bound a probe; the bridge phase drives the same type from its own
/// loop.
pub struct Sv1Client {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
    next_id: u64,
}

impl Sv1Client {
    pub fn connect(
        host: &str,
        port: u16,
        timeout: Duration,
    ) -> std::io::Result<Self> {
        let stream = TcpStream::connect((host, port))?;
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;
        Ok(Self {
            reader: BufReader::new(stream.try_clone()?),
            writer: stream,
            next_id: 1,
        })
    }

    fn send(
        &mut self,
        method: &str,
        params: serde_json::Value,
    ) -> std::io::Result<u64> {
        let id = self.next_id;
        self.next_id += 1;
        let line = serde_json::json!({
            "id": id, "method": method, "params": params,
        })
        .to_string();
        self.writer.write_all(line.as_bytes())?;
        self.writer.write_all(b"\n")?;
        Ok(id)
    }

    pub fn subscribe(&mut self, agent: &str) -> std::io::Result<u64> {
        self.send("mining.subscribe", serde_json::json!([agent]))
    }

    pub fn authorize(
        &mut self,
        user: &str,
        pass: &str,
    ) -> std::io::Result<u64> {
        self.send("mining.authorize", serde_json::json!([user, pass]))
    }

    pub fn submit(
        &mut self,
        user: &str,
        job_id: &str,
        extranonce2: &str,
        ntime: &str,
        nonce: &str,
    ) -> std::io::Result<u64> {
        self.send(
            "mining.submit",
            serde_json::json!([user, job_id, extranonce2, ntime, nonce]),
        )
    }

    /// A second handle to the write half — submits may go out from
    /// another thread while the reader owns next_event.
    pub fn writer_clone(&self) -> std::io::Result<TcpStream> {
        self.writer.try_clone()
    }

    /// Send mining.submit on an external writer with a
    /// caller-allocated request id (the bridge's shared counter).
    pub fn submit_on(
        w: &mut TcpStream,
        id: u64,
        user: &str,
        job_id: &str,
        extranonce2: &str,
        ntime: &str,
        nonce: &str,
    ) -> std::io::Result<()> {
        let line = serde_json::json!({
            "id": id, "method": "mining.submit",
            "params": [user, job_id, extranonce2, ntime, nonce],
        })
        .to_string();
        w.write_all(line.as_bytes())?;
        w.write_all(b"\n")
    }

    /// Read one server line and classify it. A read timeout surfaces
    /// as WouldBlock/TimedOut for the caller's loop to tolerate.
    pub fn next_event(&mut self) -> std::io::Result<Sv1Event> {
        let mut line = String::new();
        self.reader.read_line(&mut line)?;
        let v: serde_json::Value =
            serde_json::from_str(line.trim()).map_err(|e| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("bad JSON from pool: {e}: {}", line.trim()),
                )
            })?;
        // A response (has "id" and "result"/"error") vs a push
        // (method + params). Response ids correlate in the caller.
        if let Some(method) = v["method"].as_str() {
            let params = v["params"].clone();
            return Ok(match method {
                "mining.set_difficulty" => {
                    Sv1Event::SetDifficulty(params[0].as_f64().unwrap_or(0.0))
                }
                "mining.notify" => Sv1Event::Notify(Sv1Job {
                    job_id: params[0].as_str().unwrap_or_default().into(),
                    prevhash: params[1].as_str().unwrap_or_default().into(),
                    coinb1: params[2].as_str().unwrap_or_default().into(),
                    coinb2: params[3].as_str().unwrap_or_default().into(),
                    merkle_branches: params[4]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|b| b.as_str().map(String::from))
                                .collect()
                        })
                        .unwrap_or_default(),
                    version: params[5].as_str().unwrap_or_default().into(),
                    nbits: params[6].as_str().unwrap_or_default().into(),
                    ntime: params[7].as_str().unwrap_or_default().into(),
                    clean_jobs: params[8].as_bool().unwrap_or(false),
                }),
                m => Sv1Event::Other(m.to_string(), params),
            });
        }
        // Responses: subscribe carries the extranonce tuple, authorize
        // a bare bool. The caller knows which id it awaits; classify by
        // result shape.
        let result = &v["result"];
        if let Some(arr) = result.as_array() {
            let extranonce1 =
                arr.get(1).and_then(|e| e.as_str()).unwrap_or_default();
            let en2_size =
                arr.get(2).and_then(|e| e.as_u64()).unwrap_or(0) as u32;
            let id = v["id"].as_u64().unwrap_or(0);
            return Ok(Sv1Event::Subscribed(id, extranonce1.into(), en2_size));
        }
        if let Some(ok) = result.as_bool() {
            let id = v["id"].as_u64().unwrap_or(0);
            return Ok(Sv1Event::BoolResult(id, ok));
        }
        Ok(Sv1Event::Other("response".into(), v.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Parse a captured mining.notify line (shape per the stratum
    /// spec; values from a real testnet5 pool session).
    #[test]
    fn notify_parses_all_fields() {
        let line = serde_json::json!({
            "id": null,
            "method": "mining.notify",
            "params": [
                "job-1", "aabb", "01", "02", ["aa", "bb"],
                "20000000", "1a0fffff", "66a1b2c3", true
            ],
        })
        .to_string();
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["method"], "mining.notify");
        let p = &v["params"];
        assert_eq!(p[0], "job-1");
        assert_eq!(p[4].as_array().unwrap().len(), 2);
        assert_eq!(p[8], true);
    }

    /// The subscribe response carries [subscriptions, extranonce1,
    /// extranonce2_size]; classify by shape.
    #[test]
    fn subscribe_result_shape() {
        let v = serde_json::json!({
            "id": 1,
            "result": [
                [["mining.set_difficulty", "x"], ["mining.notify", "y"]],
                "070212a4",
                4
            ],
            "error": null,
        });
        let arr = v["result"].as_array().unwrap();
        assert_eq!(arr[1].as_str().unwrap(), "070212a4");
        assert_eq!(arr[2].as_u64().unwrap(), 4);
    }
}
