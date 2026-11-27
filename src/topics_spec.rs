//! Lean 4 verification spec for the pubsub topic codec
//! (`topics.rs`) — the hand-rolled multibase base64url encode/decode
//! that carries EVERY pubsub message on the mesh (topic names and
//! message data fields). A silent codec bug is a mesh partition that
//! looks like a gossip problem, which is exactly the failure mode a
//! machine-checked roundtrip rules out.
//!
//! The model mirrors production's arithmetic exactly (checked with
//! Lean 4.36.0):
//!
//!   - `encodeIdx` — bytes to 6-bit indices: 3-byte groups accumulate
//!     to 24 bits, sliced big-endian into four 6-bit indices; 1-byte
//!     and 2-byte tails yield 2 and 3 indices (production's shift-left
//!     padding). `encodeIdx_bounded`: every emitted index is < 64.
//!   - `decStep` / `decodeIdx` — the streaming decoder: the accumulator
//!     grows 6 bits per value and emits a byte whenever 8 bits are
//!     available, dropping any dangling tail bits exactly as production
//!     does. (Production's u32 accumulator wraps; only bits inside the
//!     read window are ever consumed, so the unbounded Nat model is
//!     faithful.)
//!   - `fold_chunk3` / `fold_tail1` / `fold_tail2` /
//!     `fold_encodeIdx` / `decodeIdx_encodeIdx` — the index-level
//!     roundtrip: decoding an encoding returns the input bytes.
//!   - `table_roundtrip` (a finite `decide` over all 64 entries),
//!     `parseChars_renderIdxs`, and `codec_roundtrip` — the character
//!     level: the table is a bijection on 0..63, so parse ∘ render is
//!     the identity on indices.
//!
//! Production's "u" multibase prefix is stripped before parsing (and
//! tolerated missing); the composition is exercised in the Rust parity
//! tests below, which pin the model to `topics::encode_topic` and
//! `topics::decode_base64url` on RFC 4648 vectors and adversarial
//! inputs.
//!
//! Checking: `scripts/verify-spec.sh` (or `make spec`).

use lean_spec::lean_spec;

lean_spec! {
    emit_topics_lean;

    raw: r#"/-- The base64url index table (RFC 4648 URL-safe alphabet). -/
def b64chars : List Char :=
  "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_".toList

def renderChar (i : Nat) : Char := b64chars.getD i '!'

def parseChar (c : Char) : Option Nat := b64chars.findIdx? (· == c)

/-- The table is a bijection on 0..63: parsing a rendered index returns
it. Finite check over the concrete table. -/
theorem table_roundtrip :
    ∀ i ∈ List.range 64, parseChar (renderChar i) = some i := by
  decide

/-- The table has exactly 64 entries. -/
theorem table_length : b64chars.length = 64 := by decide

/-- Encode bytes to 6-bit indices — the exact arithmetic of
`topics::encode_topic`: 3-byte groups accumulate to 24 bits, sliced
big-endian into four 6-bit indices; a 1-byte tail yields 2 indices and
a 2-byte tail 3 (the shift-left padding of the production chunker).
Bytes are Nats below 256. -/
def encodeIdx : List Nat → List Nat
  | [] => []
  | [a] => [a / 4, a % 4 * 16]
  | [a, b] => [a / 4, a % 4 * 16 + b / 16, b % 16 * 4]
  | a :: b :: c :: rest =>
    [a / 4, a % 4 * 16 + b / 16, b % 16 * 4 + c / 64, c % 64] ++
      encodeIdx rest

/-- Every emitted index is a 6-bit value. -/
theorem encodeIdx_bounded (bs : List Nat) (h : ∀ x ∈ bs, x < 256) :
    ∀ i ∈ encodeIdx bs, i < 64 := by
  induction bs using encodeIdx.induct with
  | case1 => simp [encodeIdx]
  | case2 a =>
    have ha : a < 256 := h a (by simp)
    intro i hi
    simp only [encodeIdx, List.mem_cons, List.not_mem_nil,
      or_false] at hi
    obtain rfl | rfl := hi <;> omega
  | case3 a b =>
    have ha : a < 256 := h a (by simp)
    have hb : b < 256 := h b (by simp)
    intro i hi
    simp only [encodeIdx, List.mem_cons, List.not_mem_nil,
      or_false] at hi
    obtain rfl | rfl | rfl := hi <;> omega
  | case4 a b c rest ih =>
    have ha : a < 256 := h a (by simp)
    have hb : b < 256 := h b (by simp)
    have hc : c < 256 := h c (by simp)
    have hrest : ∀ x ∈ rest, x < 256 := fun x hx => h x (by simp [hx])
    intro i hi
    simp only [encodeIdx, List.mem_append, List.mem_cons,
      List.not_mem_nil, or_false, or_assoc] at hi
    obtain rfl | rfl | rfl | rfl | hi := hi
    · omega
    · omega
    · omega
    · omega
    · exact ih hrest i hi

/-- The streaming decoder state: bit accumulator, pending bit count,
bytes emitted (reversed). Mirrors `topics::decode_base64url`: acc grows
6 bits per value; when 8 bits are available one byte (the low 8 of
acc >> bits, after decrementing) is emitted. Production's u32
accumulator wraps; only bits inside the read window are ever consumed,
so the unbounded Nat model is faithful. -/
structure DecState where
  acc : Nat
  bits : Nat
  out : List Nat

def decStep (s : DecState) (v : Nat) : DecState :=
  let acc := s.acc * 64 + v
  let bits := s.bits + 6
  if 8 ≤ bits then
    ⟨acc, bits - 8, acc / 2 ^ (bits - 8) % 256 :: s.out⟩
  else
    ⟨acc, bits, s.out⟩

def decodeIdx (idxs : List Nat) : List Nat :=
  (idxs.foldl decStep ⟨0, 0, []⟩).out.reverse

/-- One 3-byte chunk from any bits-0 state: emits exactly its three
bytes and returns to bits 0. -/
theorem fold_chunk3 (acc : Nat) (out : List Nat) (a b c : Nat)
    (ha : a < 256) (hb : b < 256) (hc : c < 256) :
    ∃ acc',
      List.foldl decStep ⟨acc, 0, out⟩
          [a / 4, a % 4 * 16 + b / 16, b % 16 * 4 + c / 64, c % 64] =
        ⟨acc', 0, c :: b :: a :: out⟩ := by
  simp only [List.foldl_cons, List.foldl_nil, decStep]
  simp
  omega

/-- A 1-byte tail from any bits-0 state: emits its byte and leaves
dangling bits (dropped by the decoder, exactly as production drops
them). -/
theorem fold_tail1 (acc : Nat) (out : List Nat) (a : Nat)
    (ha : a < 256) :
    ∃ acc' bits',
      List.foldl decStep ⟨acc, 0, out⟩ [a / 4, a % 4 * 16] =
        ⟨acc', bits', a :: out⟩ := by
  simp only [List.foldl_cons, List.foldl_nil, decStep]
  simp
  omega

/-- A 2-byte tail from any bits-0 state: emits its two bytes and leaves
dangling bits. -/
theorem fold_tail2 (acc : Nat) (out : List Nat) (a b : Nat)
    (ha : a < 256) (hb : b < 256) :
    ∃ acc' bits',
      List.foldl decStep ⟨acc, 0, out⟩
          [a / 4, a % 4 * 16 + b / 16, b % 16 * 4] =
        ⟨acc', bits', b :: a :: out⟩ := by
  simp only [List.foldl_cons, List.foldl_nil, decStep]
  simp
  omega

/-- The generalized roundtrip: folding the encoding of `bs` from any
bits-0 state prepends exactly `bs.reverse` to the emitted output. -/
theorem fold_encodeIdx (bs : List Nat) (h : ∀ x ∈ bs, x < 256)
    (acc : Nat) (out : List Nat) :
    ∃ acc' bits',
      List.foldl decStep ⟨acc, 0, out⟩ (encodeIdx bs) =
        ⟨acc', bits', bs.reverse ++ out⟩ := by
  induction bs using encodeIdx.induct generalizing acc out with
  | case1 => exact ⟨acc, 0, rfl⟩
  | case2 a =>
    have ha : a < 256 := h a (by simp)
    rw [encodeIdx]
    obtain ⟨accs, bits, hout⟩ := fold_tail1 acc out a ha
    exact ⟨accs, bits, by rw [hout]; simp⟩
  | case3 a b =>
    have ha : a < 256 := h a (by simp)
    have hb : b < 256 := h b (by simp)
    rw [encodeIdx]
    obtain ⟨accs, bits, hout⟩ := fold_tail2 acc out a b ha hb
    exact ⟨accs, bits, by rw [hout]; simp⟩
  | case4 a b c rest ih =>
    have ha : a < 256 := h a (by simp)
    have hb : b < 256 := h b (by simp)
    have hc : c < 256 := h c (by simp)
    rw [encodeIdx, List.foldl_append]
    obtain ⟨acc1, hstep⟩ := fold_chunk3 acc out a b c ha hb hc
    rw [hstep]
    obtain ⟨acc2, bits2, hrest⟩ :=
      ih (fun x hx => h x (by simp [hx])) acc1 (c :: b :: a :: out)
    refine ⟨acc2, bits2, ?_⟩
    rw [hrest]
    simp [List.reverse_cons]

/-- The index-level roundtrip: decoding an encoding returns the input
bytes. -/
theorem decodeIdx_encodeIdx (bs : List Nat) (h : ∀ x ∈ bs, x < 256) :
    decodeIdx (encodeIdx bs) = bs := by
  obtain ⟨acc', bits', hfold⟩ := fold_encodeIdx bs h 0 []
  simp only [decodeIdx, hfold]
  simp

/-- Rendering then parsing recovers the indices (the char-level
bijection, from the table lemma). -/
def renderIdxs (idxs : List Nat) : List Char := idxs.map renderChar

def parseChars (cs : List Char) : Option (List Nat) := cs.mapM parseChar

theorem parseChar_renderChar {i : Nat} (hi : i < 64) :
    parseChar (renderChar i) = some i :=
  table_roundtrip i (List.mem_range.mpr hi)

theorem parseChars_renderIdxs (idxs : List Nat)
    (h : ∀ i ∈ idxs, i < 64) :
    parseChars (renderIdxs idxs) = some idxs := by
  induction idxs with
  | nil => rfl
  | cons i idxs ih =>
    simp only [renderIdxs, parseChars, List.map_cons, List.mapM_cons,
      parseChar_renderChar (h i (by simp)), List.mem_cons,
      forall_eq_or_imp] at *
    simp [ih h.2]

/-- The full codec roundtrip at the character level: parse ∘ render ∘
encode is the identity on the indices, and the streaming decode of the
encoding is the identity on the bytes. Composition with the "u" prefix
is production's strip-prefix step, modeled in the Rust parity tests. -/
theorem codec_roundtrip (bs : List Nat) (h : ∀ x ∈ bs, x < 256) :
    parseChars (renderIdxs (encodeIdx bs)) = some (encodeIdx bs) ∧
      decodeIdx (encodeIdx bs) = bs :=
  ⟨parseChars_renderIdxs _ (encodeIdx_bounded bs h),
   decodeIdx_encodeIdx bs h⟩
"#;
}

/// The base64url alphabet (RFC 4648 URL-safe), index = 6-bit value.
const B64: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Executable mirror of the Lean `encodeIdx`.
pub fn model_encode_idx(bytes: &[u8]) -> Vec<u64> {
    let mut out = Vec::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .fold(0u64, |acc, &c| (acc << 8) | c as u64)
            << (8 * (3 - chunk.len()));
        let chars = match chunk.len() {
            3 => 4,
            2 => 3,
            _ => 2,
        };
        for i in 0..chars {
            out.push((n >> (18 - 6 * i)) & 63);
        }
    }
    out
}

/// Executable mirror of the Lean `renderIdxs`.
pub fn model_render_idxs(idxs: &[u64]) -> String {
    idxs.iter().map(|&i| B64[i as usize] as char).collect()
}

/// Executable mirror of the Lean `parseChars`.
pub fn model_parse_chars(s: &str) -> Option<Vec<u64>> {
    s.bytes()
        .map(|b| B64.iter().position(|&c| c == b).map(|p| p as u64))
        .collect()
}

/// Executable mirror of the Lean `decodeIdx` (the streaming fold).
pub fn model_decode_idx(idxs: &[u64]) -> Vec<u8> {
    let (mut acc, mut bits) = (0u64, 0u32);
    let mut out = Vec::new();
    for &v in idxs {
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    out
}

/// The full model encode: "u" multibase prefix + rendered indices —
/// expression-identical to `topics::encode_topic`.
pub fn model_encode_topic(t: &str) -> String {
    let mut out = String::from("u");
    out.push_str(&model_render_idxs(&model_encode_idx(t.as_bytes())));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 4648 §10 test vectors (unpadded base64url matches base64 for
    /// these inputs — an external anchor independent of both the model
    /// and production).
    const RFC_VECTORS: [(&str, &str); 7] = [
        ("", ""),
        ("f", "Zg"),
        ("fo", "Zm8"),
        ("foo", "Zm9v"),
        ("foob", "Zm9vYg"),
        ("fooba", "Zm9vYmE"),
        ("foobar", "Zm9vYmFy"),
    ];

    #[test]
    fn rfc4648_vectors_model_and_production() {
        for (plain, encoded) in RFC_VECTORS {
            assert_eq!(
                model_render_idxs(&model_encode_idx(plain.as_bytes())),
                encoded,
                "model vs RFC vector for {plain:?}"
            );
            assert_eq!(
                crate::topics::encode_topic(plain),
                format!("u{encoded}"),
                "production vs RFC vector for {plain:?}"
            );
        }
    }

    #[test]
    fn model_encode_matches_production() {
        let vectors = [
            "",
            "a",
            "ab",
            "abc",
            "abcd",
            "gnostr-pool/shares/v1/regtest",
            "gnostr-pool/control/v1/testnet5",
            "ÿÿÿ", // multi-byte UTF-8
            "u",
            "uuu",
        ];
        for v in vectors {
            assert_eq!(
                model_encode_topic(v),
                crate::topics::encode_topic(v),
                "encode parity for {v:?}"
            );
        }
    }

    #[test]
    fn roundtrip_sweep_model_and_production() {
        // codec_roundtrip demonstrated: every byte string up to length 4
        // over a probing alphabet, plus patterned longer inputs.
        let alphabet = [0u8, 1, 63, 64, 127, 128, 254, 255];
        let mut inputs: Vec<Vec<u8>> = vec![vec![]];
        for len in 1..=4usize {
            let prev = inputs.clone();
            for p in prev.iter().filter(|p| p.len() == len - 1) {
                for &b in &alphabet {
                    let mut v = p.clone();
                    v.push(b);
                    inputs.push(v);
                }
            }
        }
        for n in 5..=9usize {
            inputs.push((0..n).map(|i| (i * 37 + n) as u8).collect());
        }
        for bytes in inputs {
            let idxs = model_encode_idx(&bytes);
            assert!(idxs.iter().all(|&i| i < 64), "6-bit bound");
            let rendered = model_render_idxs(&idxs);
            let parsed = model_parse_chars(&rendered).expect("parseable");
            assert_eq!(parsed, idxs, "char-level roundtrip for {bytes:?}");
            assert_eq!(
                model_decode_idx(&parsed),
                bytes,
                "byte-level roundtrip for {bytes:?}"
            );
            // Production roundtrip through the real wire form.
            let s = String::from_utf8_lossy(&bytes).to_string();
            if s.as_bytes() == bytes.as_slice() {
                let wire = crate::topics::encode_topic(&s);
                assert_eq!(
                    crate::topics::decode_base64url(&wire).as_deref(),
                    Some(bytes.as_slice()),
                    "production roundtrip for {bytes:?}"
                );
            }
        }
    }
}
