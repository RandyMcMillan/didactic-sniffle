//! Kubo pubsub topic codec: multibase base64url ("u"-prefixed, unpadded) —
//! the wire form of pubsub topic names and message `data` fields.
//!
//! Extracted from the `gnostr-time-sync` and `gnostr-hashrate` binaries so
//! both sides of the mesh speak one codec. Pure functions, no I/O.

/// base64url-encode without padding + multibase "u" prefix (kubo pubsub
/// topic form).
pub fn encode_topic(t: &str) -> String {
    const TBL: &[u8] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::from("u");
    for chunk in t.as_bytes().chunks(3) {
        let n = chunk.iter().fold(0u32, |acc, &c| (acc << 8) | c as u32)
            << (8 * (3 - chunk.len()));
        let chars = match chunk.len() {
            3 => 4,
            2 => 3,
            _ => 2,
        };
        for i in 0..chars {
            out.push(TBL[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    out
}

/// Decode a multibase base64url ("u"-prefixed, unpadded) string. Tolerates a
/// missing "u" prefix; returns `None` on invalid characters.
pub fn decode_base64url(s: &str) -> Option<Vec<u8>> {
    let s = s.strip_prefix('u').unwrap_or(s);
    let val = |c: u8| -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some((c - b'A') as u32),
            b'a'..=b'z' => Some((c - b'a' + 26) as u32),
            b'0'..=b'9' => Some((c - b'0' + 52) as u32),
            b'-' => Some(62),
            b'_' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut acc = 0u32;
    let mut bits = 0u32;
    for &c in s.as_bytes() {
        acc = (acc << 6) | val(c)?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_various_lengths() {
        for s in [
            "",
            "g",
            "gn",
            "gno",
            "gnos",
            "gnostr",
            "gnostr-pool/shares/v1",
            "gnostr-pool/control/v1",
        ] {
            assert_eq!(decode_base64url(&encode_topic(s)).unwrap(), s.as_bytes());
        }
    }

    #[test]
    fn known_vector() {
        // "gnostr" -> base64url "Z25vc3Ry" -> multibase "uZ25vc3Ry".
        assert_eq!(encode_topic("gnostr"), "uZ25vc3Ry");
        assert_eq!(decode_base64url("uZ25vc3Ry").unwrap(), b"gnostr");
    }

    #[test]
    fn decode_tolerates_missing_prefix() {
        assert_eq!(decode_base64url("Z25vc3Ry").unwrap(), b"gnostr");
    }

    #[test]
    fn decode_rejects_invalid_chars() {
        assert!(decode_base64url("uZ25vc3Ry!").is_none());
        assert!(decode_base64url("uZ2=5vc3Ry").is_none());
    }
}
