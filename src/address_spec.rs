//! Lean 4 verification spec for the pool payout-address pipeline
//! (`chain.rs`'s `REGTEST_PAYOUT_ADDR` / `TESTNET5_PAYOUT_ADDR` /
//! `SIGNET_PAYOUT_ADDR` consts and `ChainNet::payout_addr`): one
//! committed BIP39 test-vector key, one witness program, one bech32
//! hrp per chain. A wrong hrp silently pays the wrong network's
//! address; a codec bug pays nobody. The spec pins both.
//!
//! The model mirrors the BIP 173 arithmetic exactly (checked with
//! Lean 4.36.0):
//!
//!   - `conv8to5` / `decode5to8` — the data-part codec: bytes to 5-bit
//!     values over full 5-byte chunks (a P2WPKH program is 20 bytes =
//!     exactly 32 values, no padding — partial tails are out of
//!     scope), and the streaming decoder that mirrors production's
//!     convert_bits. `decode5to8_conv8to5`: decoding an encoding
//!     returns the program.
//!   - `table_roundtrip` (a finite `decide` over all 32 entries) and
//!     `parseChars_renderIdxs` — the charset is a bijection, so
//!     parse ∘ render is the identity on values. `codec_roundtrip`
//!     composes both levels.
//!   - `hrpExpand` / `polymod` / `createChecksum` — the BIP 173
//!     checksum arithmetic, used by the renderer and validated
//!     concretely (below); the GENERAL "every rendered checksum
//!     verifies" theorem (GF(2) polynomial division) is deliberately
//!     out of scope — the concrete `decide`s plus the Rust parity
//!     tests against the bitcoin crate carry that assurance.
//!   - `Chain` / `hrp` / `payoutAddress` — the mode logic: the address
//!     depends on the chain ONLY through the hrp. `signet_pays_
//!     testnet5` (signet and testnet5 share `tb`, so the same key
//!     spends both — the Rust shadow is `SIGNET_PAYOUT_ADDR =
//!     TESTNET5_PAYOUT_ADDR`) and `regtest_separate` (a regtest
//!     address can never collide with a testnet-hrp one).
//!   - `testnet5_const_valid` / `regtest_const_valid` /
//!     `consts_share_program` / `render_testnet5_const` /
//!     `payout_signet_is_const` / `corrupted_const_rejected` — the
//!     committed consts, kernel-checked end to end: valid checksum,
//!     version 0, the committed 20-byte program, the right hrp, the
//!     renderer reproducing the const byte for byte, and a single
//!     flipped character rejected.
//!
//! The Rust parity tests below pin the model to production: the
//! bitcoin crate's parse/render on the consts and on patterned
//! programs, and the full key-to-address derivation from the committed
//! test-vector pubkey.
//!
//! Checking: `scripts/verify-spec.sh` (or `make spec`).

use lean_spec::lean_spec;

lean_spec! {
    emit_address_lean;

    raw: r#"/-- The bech32 charset (BIP 173), index = 5-bit value. -/
def bech32Chars : List Char :=
  "qpzry9x8gf2tvdw0s3jn54khce6mua7l".toList

def renderChar (i : Nat) : Char := bech32Chars.getD i '!'

def parseChar (c : Char) : Option Nat := bech32Chars.findIdx? (· == c)

/-- The table is a bijection on 0..31. -/
theorem table_roundtrip :
    ∀ i ∈ List.range 32, parseChar (renderChar i) = some i := by
  decide

theorem table_length : bech32Chars.length = 32 := by decide

/-- Encode bytes to 5-bit values over FULL 5-byte chunks — the exact
arithmetic of the streaming convert_bits for inputs whose bit length is
a multiple of 40 (a P2WPKH program is 20 bytes = 4 chunks = exactly 32
values, no padding). Partial tails are out of scope and map to []. -/
def conv8to5 : List Nat → List Nat
  | [] => []
  | [_] => []
  | [_, _] => []
  | [_, _, _] => []
  | [_, _, _, _] => []
  | a :: b :: c :: d :: e :: rest =>
    [a / 8, a % 8 * 4 + b / 64, b % 64 / 2, b % 2 * 16 + c / 16,
     c % 16 * 2 + d / 128, d % 128 / 4, d % 4 * 8 + e / 32, e % 32] ++
      conv8to5 rest

/-- Every emitted value is 5-bit. -/
theorem conv8to5_bounded (bs : List Nat) (h : ∀ x ∈ bs, x < 256) :
    ∀ i ∈ conv8to5 bs, i < 32 := by
  induction bs using conv8to5.induct with
  | case1 => simp [conv8to5]
  | case2 a => simp [conv8to5]
  | case3 a b => simp [conv8to5]
  | case4 a b c => simp [conv8to5]
  | case5 a b c d => simp [conv8to5]
  | case6 a b c d e rest ih =>
    have ha : a < 256 := h a (by simp)
    have hb : b < 256 := h b (by simp)
    have hc : c < 256 := h c (by simp)
    have hd : d < 256 := h d (by simp)
    have he : e < 256 := h e (by simp)
    have hrest : ∀ x ∈ rest, x < 256 := fun x hx => h x (by simp [hx])
    intro i hi
    simp only [conv8to5, List.mem_append, List.mem_cons,
      List.not_mem_nil, or_false, or_assoc] at hi
    obtain rfl | rfl | rfl | rfl | rfl | rfl | rfl | rfl | hi := hi
    · omega
    · omega
    · omega
    · omega
    · omega
    · omega
    · omega
    · omega
    · exact ih hrest i hi

/-- The streaming 5→8 decoder state: bit accumulator, pending bit
count, bytes emitted (reversed). Mirrors the production convert_bits:
acc grows 5 bits per value; when 8 bits are available one byte is
emitted. -/
structure DecState where
  acc : Nat
  bits : Nat
  out : List Nat

def decStep (s : DecState) (v : Nat) : DecState :=
  let acc := s.acc * 32 + v
  let bits := s.bits + 5
  if 8 ≤ bits then
    ⟨acc, bits - 8, acc / 2 ^ (bits - 8) % 256 :: s.out⟩
  else
    ⟨acc, bits, s.out⟩

def decode5to8 (vs : List Nat) : List Nat :=
  (vs.foldl decStep ⟨0, 0, []⟩).out.reverse

/-- One full chunk from any bits-0 state: the 8 static values of a
5-byte group decode back to exactly its 5 bytes and return to bits 0
(40 bits is a whole number of bytes — no dangling bits). -/
theorem fold_chunk5 (acc : Nat) (out : List Nat) (a b c d e : Nat)
    (ha : a < 256) (hb : b < 256) (hc : c < 256) (hd : d < 256)
    (he : e < 256) :
    ∃ acc',
      List.foldl decStep ⟨acc, 0, out⟩
          [a / 8, a % 8 * 4 + b / 64, b % 64 / 2, b % 2 * 16 + c / 16,
           c % 16 * 2 + d / 128, d % 128 / 4, d % 4 * 8 + e / 32,
           e % 32] =
        ⟨acc', 0, e :: d :: c :: b :: a :: out⟩ := by
  simp only [List.foldl_cons, List.foldl_nil, decStep]
  simp
  omega

/-- The generalized roundtrip: folding the encoding of `bs` (a whole
number of 5-byte chunks) from any bits-0 state prepends exactly
`bs.reverse` to the emitted output. -/
theorem fold_conv8to5 (bs : List Nat) (h : ∀ x ∈ bs, x < 256)
    (hlen : bs.length % 5 = 0) (acc : Nat) (out : List Nat) :
    ∃ acc' bits',
      List.foldl decStep ⟨acc, 0, out⟩ (conv8to5 bs) =
        ⟨acc', bits', bs.reverse ++ out⟩ := by
  induction bs using conv8to5.induct generalizing acc out with
  | case1 => exact ⟨acc, 0, rfl⟩
  | case2 a => simp at hlen
  | case3 a b => simp at hlen
  | case4 a b c => simp at hlen
  | case5 a b c d => simp at hlen
  | case6 a b c d e rest ih =>
    have ha : a < 256 := h a (by simp)
    have hb : b < 256 := h b (by simp)
    have hc : c < 256 := h c (by simp)
    have hd : d < 256 := h d (by simp)
    have he : e < 256 := h e (by simp)
    have hrest : ∀ x ∈ rest, x < 256 := fun x hx => h x (by simp [hx])
    have hlen' : rest.length % 5 = 0 := by
      simp [List.length_cons] at hlen; omega
    rw [conv8to5, List.foldl_append]
    obtain ⟨acc1, hstep⟩ := fold_chunk5 acc out a b c d e ha hb hc hd he
    rw [hstep]
    obtain ⟨acc2, bits2, hrest'⟩ :=
      ih hrest hlen' acc1 (e :: d :: c :: b :: a :: out)
    refine ⟨acc2, bits2, ?_⟩
    rw [hrest']
    simp [List.reverse_cons]

/-- The value-level roundtrip: decoding an encoding returns the input
bytes. -/
theorem decode5to8_conv8to5 (bs : List Nat) (h : ∀ x ∈ bs, x < 256)
    (hlen : bs.length % 5 = 0) :
    decode5to8 (conv8to5 bs) = bs := by
  obtain ⟨acc', bits', hfold⟩ := fold_conv8to5 bs h hlen 0 []
  simp only [decode5to8, hfold]
  simp

/-- Rendering then parsing recovers the values (the char-level
bijection). -/
def renderIdxs (idxs : List Nat) : List Char := idxs.map renderChar

def parseChars (cs : List Char) : Option (List Nat) := cs.mapM parseChar

theorem parseChar_renderChar {i : Nat} (hi : i < 32) :
    parseChar (renderChar i) = some i :=
  table_roundtrip i (List.mem_range.mpr hi)

theorem parseChars_renderIdxs (idxs : List Nat)
    (h : ∀ i ∈ idxs, i < 32) :
    parseChars (renderIdxs idxs) = some idxs := by
  induction idxs with
  | nil => rfl
  | cons i idxs ih =>
    simp only [renderIdxs, parseChars, List.map_cons, List.mapM_cons,
      parseChar_renderChar (h i (by simp)), List.mem_cons,
      forall_eq_or_imp] at *
    simp [ih h.2]

/-- The codec roundtrip: parse ∘ render is the identity on the encoded
values, and the streaming decode of the encoding is the identity on
the program bytes. -/
theorem codec_roundtrip (bs : List Nat) (h : ∀ x ∈ bs, x < 256)
    (hlen : bs.length % 5 = 0) :
    parseChars (renderIdxs (conv8to5 bs)) = some (conv8to5 bs) ∧
      decode5to8 (conv8to5 bs) = bs :=
  ⟨parseChars_renderIdxs _ (conv8to5_bounded bs h),
   decode5to8_conv8to5 bs h hlen⟩

/-- HRP expansion (BIP 173): high 5 bits of each char, a zero
separator, then the low 5 bits. -/
def hrpExpand (hrp : List Char) : List Nat :=
  hrp.map (fun c => c.toNat / 32) ++ [0] ++
    hrp.map (fun c => c.toNat % 32)

/-- One polymod step (BIP 173): shift the checksum 5 bits and reduce
by the generator for each set bit of the shifted-out window. -/
def polymodStep (chk v : Nat) : Nat :=
  let b := chk / 2 ^ 25
  let r := (chk % 2 ^ 25) * 32 + v
  r ^^^ (if b % 2 = 1 then 0x3b6a57b2 else 0)
      ^^^ (if b / 2 % 2 = 1 then 0x26508e6d else 0)
      ^^^ (if b / 4 % 2 = 1 then 0x1ea119fa else 0)
      ^^^ (if b / 8 % 2 = 1 then 0x3d4233dd else 0)
      ^^^ (if b / 16 % 2 = 1 then 0x2a1462b3 else 0)

def polymod (vs : List Nat) : Nat := vs.foldl polymodStep 1

/-- The 6 checksum values for a data part (BIP 173: the polymod of the
expanded hrp, the data, and six zeroes, XOR 1, sliced into 5-bit
groups). -/
def createChecksum (hrp : List Char) (data : List Nat) : List Nat :=
  let pm := polymod (hrpExpand hrp ++ data ++ [0, 0, 0, 0, 0, 0]) ^^^ 1
  [pm / 2 ^ 25 % 32, pm / 2 ^ 20 % 32, pm / 2 ^ 15 % 32,
   pm / 2 ^ 10 % 32, pm / 2 ^ 5 % 32, pm % 32]

/-- Render a v0 witness-program address: hrp, separator, the version
value 0, the program as 5-bit values, and the checksum, all in the
bech32 charset. -/
def renderAddr (hrp : List Char) (prog : List Nat) : List Char :=
  let data := 0 :: conv8to5 prog
  hrp ++ ['1'] ++ (data ++ createChecksum hrp data).map renderChar

/-- The chain the pool boots on, for payout-address purposes: the
address depends on the chain ONLY through the bech32 hrp. `mainnet`
is the design destination (operator-supplied payout config, never a
committed key) — modeled now so the address layer is machine-checked
for it before it is ever mined. -/
inductive Chain
  | regtest
  | testnet5
  | signet
  | mainnet

/-- The bech32 hrp per chain: mainnet is `bc`, regtest is `bcrt`;
testnet5 and the (global or custom) signet share the testnet hrp
`tb`. -/
def hrp : Chain → List Char
  | .regtest => "bcrt".toList
  | .testnet5 => "tb".toList
  | .signet => "tb".toList
  | .mainnet => "bc".toList

/-- The pool payout address for a witness program on a chain. -/
def payoutAddress (c : Chain) (prog : List Nat) : List Char :=
  renderAddr (hrp c) prog

/-- Signet pays the testnet5 address: same hrp, same program, same
string — the committed test-vector key spends on both networks
(`SIGNET_PAYOUT_ADDR = TESTNET5_PAYOUT_ADDR` in production). -/
theorem signet_pays_testnet5 (prog : List Nat) :
    payoutAddress .signet prog = payoutAddress .testnet5 prog := rfl

/-- Regtest payouts can never collide with testnet-hrp payouts: the
strings differ at the first character. A regtest coinbase address can
never be mistaken for a signet/testnet5 one. -/
theorem regtest_separate (p q : List Nat) :
    payoutAddress .regtest p ≠ payoutAddress .testnet5 q := by
  intro h
  have hh := congrArg List.head? h
  simp [payoutAddress, renderAddr, hrp] at hh

/-- Mainnet payouts can never collide with ANY test-hrp payout: `bc1`
and `tb1` differ at the first character. A mainnet coinbase address
can never be mistaken for a test-network one — the property that
makes an operator-supplied mainnet payout address safe to validate
by hrp alone. -/
theorem mainnet_separate (p q : List Nat) :
    payoutAddress .mainnet p ≠ payoutAddress .testnet5 q := by
  intro h
  have hh := congrArg List.head? h
  simp [payoutAddress, renderAddr, hrp] at hh

/-- Mainnet and regtest are distinct too (`bc1` vs `bcrt1` — the
separator position differs: mainnet's hrp is a strict prefix of
regtest's, but the strings diverge at index 2, '1' vs 'r'). -/
theorem mainnet_regtest_separate (p q : List Nat) :
    payoutAddress .mainnet p ≠ payoutAddress .regtest q := by
  intro h
  have hh := congrArg (fun l => (l.drop 2).head?) h
  simp [payoutAddress, renderAddr, hrp] at hh

/-- Parse a bech32 address string: split at the separator, decode the
charset, verify the checksum, require witness version 0 and a 20-byte
program (P2WPKH). Returns the hrp, the version, and the program. -/
def parseAddr (s : List Char) : Option (List Char × Nat × List Nat) := do
  let (hrp, rest) := s.span (· != '1')
  match rest with
  | '1' :: dataChars =>
    if hrp.isEmpty then none
    else do
      let vals ← parseChars dataChars
      if decide (polymod (hrpExpand hrp ++ vals) = 1) then
        let version := vals.getD 0 99
        let prog5 := (vals.drop 1).take (vals.length - 7)
        if decide (version = 0 ∧ prog5.length = 32) then
          some (hrp, version, decode5to8 prog5)
        else none
      else none
  | _ => none

/- The concrete validations below kernel-evaluate whole codec
   pipelines; give the checker room. -/
set_option maxRecDepth 100000

/-- The committed witness program: HASH160 of the BIP39 test-vector
receive key m/44'/1'/0'/0/0 (both payout consts decode to it). -/
def payoutProgram : List Nat :=
  [0x17, 0xa9, 0x51, 0x84, 0xb6, 0xb1, 0x58, 0xdc, 0xb8, 0xd5,
   0x76, 0xfc, 0x18, 0x2d, 0x9b, 0x7f, 0x14, 0x37, 0x7d, 0x04]

/-- The committed testnet5/signet const is a valid bech32 P2WPKH
address with the `tb` hrp and the committed program. -/
theorem testnet5_const_valid :
    parseAddr "tb1qz754rp9kk9vdewx4wm7pstvm0u2rwlgycr8h77".toList =
      some ("tb".toList, 0, payoutProgram) := by
  decide

/-- The committed regtest const is a valid bech32 P2WPKH address with
the `bcrt` hrp and the SAME program. -/
theorem regtest_const_valid :
    parseAddr "bcrt1qz754rp9kk9vdewx4wm7pstvm0u2rwlgy6276fh".toList =
      some ("bcrt".toList, 0, payoutProgram) := by
  decide

/-- Both consts carry the same witness program: one key, two hrps. -/
theorem consts_share_program :
    (parseAddr "tb1qz754rp9kk9vdewx4wm7pstvm0u2rwlgycr8h77".toList).map
        (·.2.2) =
      (parseAddr "bcrt1qz754rp9kk9vdewx4wm7pstvm0u2rwlgy6276fh".toList).map
        (·.2.2) := by
  decide

/-- The renderer reproduces the committed testnet5 const byte for
byte, checksum included. -/
theorem render_testnet5_const :
    renderAddr "tb".toList payoutProgram =
      "tb1qz754rp9kk9vdewx4wm7pstvm0u2rwlgycr8h77".toList := by
  decide

/-- The mode function applied to the committed program yields the
committed signet/testnet5 address, end to end. -/
theorem payout_signet_is_const :
    payoutAddress .signet payoutProgram =
      "tb1qz754rp9kk9vdewx4wm7pstvm0u2rwlgycr8h77".toList := by
  decide

/-- A single flipped character is rejected by the checksum. -/
theorem corrupted_const_rejected :
    parseAddr "tb1qz754rp9kk9vdewx4wm7pstvm0u2rwlgycr8h78".toList =
      none := by
  decide
"#;
}

/// The bech32 charset (BIP 173), index = 5-bit value.
const BECH32_CHARS: &[u8; 32] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";

/// The committed witness program: HASH160 of the BIP39 test-vector
/// receive key m/44'/1'/0'/0/0 — both payout consts decode to it
/// (machine-checked in the Lean module; parity-tested below).
pub const PAYOUT_PROGRAM: [u8; 20] = [
    0x17, 0xa9, 0x51, 0x84, 0xb6, 0xb1, 0x58, 0xdc, 0xb8, 0xd5, 0x76, 0xfc,
    0x18, 0x2d, 0x9b, 0x7f, 0x14, 0x37, 0x7d, 0x04,
];

/// Executable mirror of the Lean `conv8to5` (full 5-byte chunks only;
/// a 20-byte P2WPKH program is exactly 4 chunks).
pub fn model_conv8to5(bytes: &[u8]) -> Vec<u64> {
    let mut out = Vec::new();
    for c in bytes.chunks_exact(5) {
        let (a, b, c2, d, e) = (
            c[0] as u64,
            c[1] as u64,
            c[2] as u64,
            c[3] as u64,
            c[4] as u64,
        );
        out.extend([
            a / 8,
            a % 8 * 4 + b / 64,
            b % 64 / 2,
            b % 2 * 16 + c2 / 16,
            c2 % 16 * 2 + d / 128,
            d % 128 / 4,
            d % 4 * 8 + e / 32,
            e % 32,
        ]);
    }
    out
}

/// Executable mirror of the Lean `decode5to8` (the streaming fold).
pub fn model_decode5to8(vals: &[u64]) -> Vec<u8> {
    let (mut acc, mut bits) = (0u64, 0u32);
    let mut out = Vec::new();
    for &v in vals {
        acc = (acc << 5) | v;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    out
}

/// Executable mirror of the Lean `renderIdxs`.
pub fn model_render_idxs(vals: &[u64]) -> String {
    vals.iter()
        .map(|&i| BECH32_CHARS[i as usize] as char)
        .collect()
}

/// Executable mirror of the Lean `parseChars`.
pub fn model_parse_chars(s: &str) -> Option<Vec<u64>> {
    s.bytes()
        .map(|b| BECH32_CHARS.iter().position(|&c| c == b).map(|p| p as u64))
        .collect()
}

/// Executable mirror of the Lean `hrpExpand`.
pub fn model_hrp_expand(hrp: &str) -> Vec<u64> {
    let highs = hrp.bytes().map(|b| (b >> 5) as u64);
    let lows = hrp.bytes().map(|b| (b & 31) as u64);
    highs.chain([0]).chain(lows).collect()
}

/// Executable mirror of the Lean `polymodStep` / `polymod`.
pub fn model_polymod(vals: &[u64]) -> u64 {
    const GEN: [u64; 5] =
        [0x3b6a57b2, 0x26508e6d, 0x1ea119fa, 0x3d4233dd, 0x2a1462b3];
    vals.iter().fold(1u64, |chk, &v| {
        let b = chk >> 25;
        let mut r = (chk & 0x1ff_ffff) << 5 | v;
        for (i, g) in GEN.iter().enumerate() {
            if (b >> i) & 1 == 1 {
                r ^= g;
            }
        }
        r
    })
}

/// Executable mirror of the Lean `createChecksum`.
pub fn model_create_checksum(hrp: &str, data: &[u64]) -> Vec<u64> {
    let mut vals = model_hrp_expand(hrp);
    vals.extend_from_slice(data);
    vals.extend([0; 6]);
    let pm = model_polymod(&vals) ^ 1;
    (0..6).map(|i| (pm >> (5 * (5 - i))) & 31).collect()
}

/// Executable mirror of the Lean `renderAddr`: hrp, separator,
/// version 0, the program as 5-bit values, checksum.
pub fn model_render_addr(hrp: &str, prog: &[u8]) -> String {
    let mut data = vec![0u64];
    data.extend(model_conv8to5(prog));
    let mut out = String::from(hrp);
    out.push('1');
    out.push_str(&model_render_idxs(&data));
    out.push_str(&model_render_idxs(&model_create_checksum(hrp, &data)));
    out
}

/// Executable mirror of the Lean `parseAddr`: charset, checksum,
/// version 0, 20-byte program. Returns (hrp, version, program).
pub fn model_parse_addr(s: &str) -> Option<(String, u64, Vec<u8>)> {
    let pos = s.find('1')?;
    let (hrp, rest) = (&s[..pos], &s[pos + 1..]);
    if hrp.is_empty() {
        return None;
    }
    let vals = model_parse_chars(rest)?;
    let mut full = model_hrp_expand(hrp);
    full.extend_from_slice(&vals);
    if model_polymod(&full) != 1 {
        return None;
    }
    let version = *vals.first().unwrap_or(&99);
    let prog5 = &vals[1..vals.len().saturating_sub(6)];
    if version != 0 || prog5.len() != 32 {
        return None;
    }
    Some((hrp.to_string(), version, model_decode5to8(prog5)))
}

/// Executable mirror of the Lean `hrp` / `payoutAddress` mode logic:
/// the chain selects only the hrp.
pub fn model_payout_address(
    net: crate::chain::ChainNet,
    prog: &[u8],
) -> String {
    use crate::chain::ChainNet;
    let hrp = match net {
        ChainNet::Regtest => "bcrt",
        ChainNet::Testnet5 | ChainNet::Signet => "tb",
    };
    model_render_addr(hrp, prog)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chain::{
        ChainNet, REGTEST_PAYOUT_ADDR, SIGNET_PAYOUT_ADDR, TESTNET5_PAYOUT_ADDR,
    };
    use bitcoin::address::KnownHrp;
    use bitcoin::hashes::Hash;
    use bitcoin::{
        Address, CompressedPublicKey, Network, ScriptBuf, WPubkeyHash,
    };
    use std::str::FromStr;

    /// The compressed public key at m/44'/1'/0'/0/0 of the BIP39
    /// test-vector mnemonic — transcribed from pleblottery's
    /// `src/regtest.rs` (`FIRST_RECEIVE_PUBKEY`), the same key
    /// `HD_ACCOUNT_XPRV` derives.
    const FIRST_RECEIVE_PUBKEY: &str =
        "035a6f28253f35e2ff1ab0b086b8c87f731159661157e5be2ca98188369625dc32";

    /// The Lean const theorems, executed in Rust: both committed consts
    /// parse (checksum, version 0, 20-byte program) to the committed
    /// program — and production (the bitcoin crate) agrees.
    #[test]
    fn consts_valid_model_and_production() {
        for (addr, hrp, net) in [
            (REGTEST_PAYOUT_ADDR, "bcrt", Network::Regtest),
            (TESTNET5_PAYOUT_ADDR, "tb", Network::Signet),
        ] {
            let parsed = model_parse_addr(addr).expect("model parse");
            assert_eq!(parsed.0, hrp, "hrp of {addr}");
            assert_eq!(parsed.1, 0, "version of {addr}");
            assert_eq!(parsed.2, PAYOUT_PROGRAM, "program of {addr}");
            let prod = Address::from_str(addr)
                .unwrap_or_else(|e| panic!("production parse of {addr}: {e}"))
                .require_network(net)
                .unwrap_or_else(|e| panic!("network of {addr}: {e}"));
            assert_eq!(
                prod.script_pubkey(),
                ScriptBuf::new_p2wpkh(&WPubkeyHash::from_byte_array(
                    PAYOUT_PROGRAM
                )),
                "production program of {addr}"
            );
        }
        // The signet const IS the testnet5 const (same key, same hrp).
        assert_eq!(SIGNET_PAYOUT_ADDR, TESTNET5_PAYOUT_ADDR);
    }

    /// Key → program → address, end to end from the committed
    /// test-vector pubkey: HASH160(pubkey) is the committed program,
    /// and the production renderer with each chain's hrp reproduces
    /// the committed consts byte for byte.
    #[test]
    fn key_to_address_parity() {
        let pubkey = CompressedPublicKey::from_str(FIRST_RECEIVE_PUBKEY)
            .expect("valid test-vector pubkey");
        assert_eq!(
            WPubkeyHash::hash(&pubkey.to_bytes()).to_byte_array(),
            PAYOUT_PROGRAM,
            "HASH160 of the test-vector pubkey is the committed program"
        );
        assert_eq!(
            Address::p2wpkh(&pubkey, KnownHrp::Testnets).to_string(),
            TESTNET5_PAYOUT_ADDR
        );
        assert_eq!(
            Address::p2wpkh(&pubkey, KnownHrp::Regtest).to_string(),
            REGTEST_PAYOUT_ADDR
        );
    }

    /// The model renderer reproduces the committed consts (checksum
    /// included), and the model's mode logic matches production's
    /// `ChainNet::payout_addr` on every chain.
    #[test]
    fn model_render_matches_consts_and_mode() {
        assert_eq!(
            model_render_addr("tb", &PAYOUT_PROGRAM),
            TESTNET5_PAYOUT_ADDR
        );
        assert_eq!(
            model_render_addr("bcrt", &PAYOUT_PROGRAM),
            REGTEST_PAYOUT_ADDR
        );
        for net in [ChainNet::Regtest, ChainNet::Testnet5, ChainNet::Signet] {
            assert_eq!(
                model_payout_address(net, &PAYOUT_PROGRAM),
                net.payout_addr(),
                "mode parity on {net:?}"
            );
        }
    }

    /// Mainnet readiness, mirrored from the Lean theorems: the model
    /// renders a mainnet (bc1…) address for the same program, it
    /// parses back with the bc hrp, and it can never collide with the
    /// test-hrp or regtest renders (the machine-checked separation,
    /// exercised through the Rust mirror). Production's bitcoin crate
    /// agrees the string is a valid mainnet P2WPKH address.
    #[test]
    fn mainnet_render_separated_and_valid() {
        let bc = model_render_addr("bc", &PAYOUT_PROGRAM);
        assert!(bc.starts_with("bc1q"), "mainnet hrp: {bc}");
        let parsed = model_parse_addr(&bc).expect("model parses mainnet");
        assert_eq!(parsed.0, "bc");
        assert_eq!(parsed.2, PAYOUT_PROGRAM);
        let tb = model_render_addr("tb", &PAYOUT_PROGRAM);
        let bcrt = model_render_addr("bcrt", &PAYOUT_PROGRAM);
        assert_ne!(bc, tb, "mainnet vs test-hrp");
        assert_ne!(bc, bcrt, "mainnet vs regtest");
        // Production agrees it is a mainnet address (and only that).
        let prod = Address::from_str(&bc)
            .expect("production parses the model's mainnet render")
            .require_network(Network::Bitcoin)
            .expect("bc1… is Bitcoin-network");
        assert_eq!(
            prod.script_pubkey(),
            ScriptBuf::new_p2wpkh(&WPubkeyHash::from_byte_array(
                PAYOUT_PROGRAM
            ))
        );
    }

    /// A single flipped character is rejected by the model's checksum
    /// and by production alike.
    #[test]
    fn corrupted_const_rejected_model_and_production() {
        let corrupted = "tb1qz754rp9kk9vdewx4wm7pstvm0u2rwlgycr8h78";
        assert_eq!(model_parse_addr(corrupted), None);
        assert!(Address::from_str(corrupted).is_err());
    }

    /// Patterned programs: the model render round-trips through the
    /// model parse, and PRODUCTION accepts every model rendering —
    /// checksum included — recovering the same program. (The general
    /// checksum-correctness theorem is out of Lean scope by design;
    /// this sweep plus the const decides carry that assurance.)
    #[test]
    fn sweep_model_roundtrip_production_validates() {
        for seed in 0..16u8 {
            let prog: Vec<u8> = (0..20)
                .map(|i| seed.wrapping_mul(37).wrapping_add(i * 11))
                .collect();
            for (hrp, net) in
                [("tb", Network::Testnet), ("bcrt", Network::Regtest)]
            {
                let rendered = model_render_addr(hrp, &prog);
                let parsed = model_parse_addr(&rendered).expect("model");
                assert_eq!(parsed.2, prog, "model roundtrip seed {seed}");
                let prod = Address::from_str(&rendered)
                    .unwrap_or_else(|e| {
                        panic!("production rejected model render: {e}")
                    })
                    .require_network(net)
                    .unwrap_or_else(|e| {
                        panic!("production network check: {e}")
                    });
                assert_eq!(
                    prod.script_pubkey(),
                    ScriptBuf::new_p2wpkh(&WPubkeyHash::from_byte_array(
                        prog.clone().try_into().unwrap()
                    )),
                    "production program, seed {seed}"
                );
            }
        }
    }
}
