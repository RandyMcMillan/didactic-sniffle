//! Lean 4 verification spec for the audit trail's determinism contract
//! (`jobs::audit`, `jobs::entity`, `jobs::wiring` —
//! docs/DECENTRALIZED_MINING_STRATEGY.md "Auditing the split: the
//! anchor trail"): **same state, same bytes, on every orchestrator** —
//! and its soundness converse, **equal commitments imply equal states**
//! (up to SHA-256 collision resistance).
//!
//! Two theorem families, checked with Lean 4.36.0:
//!
//!   - `sorted_eq_of_perm` / `root_perm_invariant` — sorting
//!     canonicalizes: any permutation of the per-entity lines yields
//!     the same sorted material, hence the same root. This is what
//!     makes `entities_root` (and the sorted `.scores` concatenation in
//!     `wiring::canonical_scores`) independent of gossip arrival order.
//!   - `join_injective` — the newline-joined material determines the
//!     lines (newline-free lines), so distinct record sets give
//!     distinct material.
//!   - `decode_encode` / `anchor_encode_injective` — the canonical
//!     anchor-commitment encoding (the exact field order and
//!     punctuation of `audit::anchor_commitment`'s format string) is
//!     injective on well-formed records: a decoder that inverts it
//!     exists. This is the direction that makes cross-machine
//!     commitment comparison sound — two orchestrators with equal
//!     commitments computed them from the same (chain, window, scores,
//!     split, entities, tip).
//!
//! Well-formedness preconditions (the `WF` predicate) are met by
//! production's controlled values: network names without quotes
//! ("regtest"/"testnet5"/"signet"), windows rendered as nonempty
//! decimal, and exactly-64-char hex digests/tip. A network name
//! containing a quote would break injectivity (JSON injection) — the
//! theorem states precisely why the controlled-value discipline
//! matters. The hex fields need no alphabet restriction: their fixed
//! width makes them unambiguous to the decoder.
//!
//! Model vs production: the Rust `model_commitment_input` below
//! re-implements the encoder; the parity test asserts its SHA-256
//! equals `audit::anchor_commitment` for the same inputs, so the
//! verified encoding IS the production encoding. `model_entities_material`
//! is likewise pinned to `entity::entities_root`. The Lean decoder
//! exists only in the model — the roundtrip proves the format is
//! unambiguously parseable (and caught an off-by-one in the model's
//! first decoder: `takeUntil` consumes its stop character, so the
//! window-field prefix starts at the comma).
//!
//! Checking: `scripts/verify-spec.sh`.

use lean_spec::lean_spec;

lean_spec! {
    emit_anchor_lean;

    raw: r#"-- Part A: sorting canonicalizes any permutation -------------------------

/-- Sorted uniqueness: two sorted lists that are permutations of each
other are equal. (Core's `List.Perm.eq_of_pairwise` instantiated at ≤.) -/
theorem sorted_eq_of_perm {xs ys : List Nat} (h : xs.Perm ys) :
    xs.mergeSort (fun a b => decide (a ≤ b)) =
      ys.mergeSort (fun a b => decide (a ≤ b)) := by
  have h₁ : (xs.mergeSort (fun a b => decide (a ≤ b))).Pairwise (· ≤ ·) :=
    (List.pairwise_mergeSort
      (fun a b c hab hbc => by
        simp only [decide_eq_true_eq] at hab hbc ⊢
        omega)
      (fun a b => by
        simp only [Bool.or_eq_true, decide_eq_true_eq]
        omega) xs).imp (fun h => of_decide_eq_true h)
  have h₂ : (ys.mergeSort (fun a b => decide (a ≤ b))).Pairwise (· ≤ ·) :=
    (List.pairwise_mergeSort
      (fun a b c hab hbc => by
        simp only [decide_eq_true_eq] at hab hbc ⊢
        omega)
      (fun a b => by
        simp only [Bool.or_eq_true, decide_eq_true_eq]
        omega) ys).imp (fun h => of_decide_eq_true h)
  have hperm : (xs.mergeSort (fun a b => decide (a ≤ b))).Perm
      (ys.mergeSort (fun a b => decide (a ≤ b))) :=
    (List.mergeSort_perm xs _).trans
      (h.trans (List.mergeSort_perm ys _).symm)
  exact List.Perm.eq_of_pairwise
    (fun a b _ _ hab hba => Nat.le_antisymm hab hba) h₁ h₂ hperm

/-- The root canonicalizes: any permutation of the per-entity lines
yields the same sorted material, hence — by congruence on the hash —
the same root. `H` models SHA-256 over the joined material; the lines
model as Nats (only the sort's canonicalization matters here; the byte
format is Part B's concern). -/
theorem root_perm_invariant (H : List Nat → Nat) {xs ys : List Nat}
    (h : xs.Perm ys) :
    H (xs.mergeSort (fun a b => decide (a ≤ b))) =
      H (ys.mergeSort (fun a b => decide (a ≤ b))) := by
  rw [sorted_eq_of_perm h]

-- Part B: the canonical encodings are injective -------------------------

/-- Split a list at the first occurrence of `stop`. -/
def takeUntil (stop : Char) : List Char → Option (List Char × List Char)
  | [] => none
  | x :: xs =>
    if x == stop then some ([], xs)
    else (takeUntil stop xs).map fun (pre, rest) => (x :: pre, rest)

/-- Split off the leading digit run. -/
def takeDigits : List Char → List Char × List Char
  | [] => ([], [])
  | x :: xs =>
    if x.isDigit then
      ((x :: (takeDigits xs).1), (takeDigits xs).2)
    else ([], x :: xs)

/-- Split off exactly `n` characters. -/
def takeN : Nat → List Char → Option (List Char × List Char)
  | 0, s => some ([], s)
  | _ + 1, [] => none
  | n + 1, x :: xs =>
    (takeN n xs).map fun (pre, rest) => (x :: pre, rest)

/-- Strip a literal prefix. -/
def stripLit : List Char → List Char → Option (List Char)
  | [], rest => some rest
  | _ :: _, [] => none
  | c :: lit, x :: rest =>
    if c == x then stripLit lit rest else none

theorem takeUntil_append {stop : Char} {xs rest : List Char}
    (h : ∀ c ∈ xs, c ≠ stop) :
    takeUntil stop (xs ++ stop :: rest) = some (xs, rest) := by
  induction xs with
  | nil => simp [takeUntil]
  | cons c xs ih =>
    have hc : c ≠ stop := h c (by simp)
    have hrest := ih (fun c' hc' => h c' (by simp [hc']))
    simp [takeUntil, hc, hrest]

theorem takeN_append (xs rest : List Char) :
    takeN xs.length (xs ++ rest) = some (xs, rest) := by
  induction xs with
  | nil => rfl
  | cons c xs ih => simp [takeN, ih]

theorem takeN_append_of_length {n : Nat} {xs rest : List Char}
    (h : xs.length = n) :
    takeN n (xs ++ rest) = some (xs, rest) := by
  subst h
  exact takeN_append xs rest

theorem stripLit_append (lit rest : List Char) :
    stripLit lit (lit ++ rest) = some rest := by
  induction lit with
  | nil => rfl
  | cons c lit ih => simp [stripLit, ih]

/-- The newline-joined material of newline-free lines determines the
lines: the join is injective. -/
theorem join_injective {xs ys : List (List Char)}
    (hx : ∀ l ∈ xs, ∀ c ∈ l, c ≠ '\n')
    (hy : ∀ l ∈ ys, ∀ c ∈ l, c ≠ '\n')
    (h : xs.flatMap (· ++ ['\n']) = ys.flatMap (· ++ ['\n'])) :
    xs = ys := by
  induction xs generalizing ys with
  | nil =>
    cases ys with
    | nil => rfl
    | cons y ys => simp at h
  | cons x xs ih =>
    cases ys with
    | nil => simp at h
    | cons y ys =>
      simp only [List.flatMap_cons, List.append_assoc] at h
      -- h : x ++ '\n' :: (xs.flatMap …) = y ++ '\n' :: (ys.flatMap …)
      have hx' : ∀ c ∈ x, c ≠ '\n' := hx x (by simp)
      have hy' : ∀ c ∈ y, c ≠ '\n' := hy y (by simp)
      have hxs : ∀ l ∈ xs, ∀ c ∈ l, c ≠ '\n' :=
        fun l hl => hx l (by simp [hl])
      have hys : ∀ l ∈ ys, ∀ c ∈ l, c ≠ '\n' :=
        fun l hl => hy l (by simp [hl])
      have key : ∀ (a b t1 t2 : List Char),
          (∀ c ∈ a, c ≠ '\n') → (∀ c ∈ b, c ≠ '\n') →
          a ++ '\n' :: t1 = b ++ '\n' :: t2 → a = b ∧ t1 = t2 := by
        intro a b t1 t2 ha hb hab
        have h1 : takeUntil '\n' (a ++ '\n' :: t1) = some (a, t1) :=
          takeUntil_append ha
        have h2 : takeUntil '\n' (b ++ '\n' :: t2) = some (b, t2) :=
          takeUntil_append hb
        rw [hab] at h1
        rw [h2] at h1
        obtain ⟨e1, e2⟩ := Prod.mk.inj (Option.some.inj h1)
        exact ⟨e1.symm, e2.symm⟩
      obtain ⟨rfl, hrest⟩ := key x y _ _ hx' hy' h
      rw [ih hxs hys hrest]

/-- Fields of the canonical anchor-commitment record. `windowDigits`
is the pre-rendered decimal window (Nat's decimal rendering is
injective, so distinct windows render distinct digit strings); the
digests and tip are the 64-char hex forms; `chain` is the network
name. -/
structure AnchorFields where
  chain : List Char
  windowDigits : List Char
  scores : List Char
  split : List Char
  entities : List Char
  tip : List Char
  deriving DecidableEq

/-- The well-formedness preconditions production meets by using
controlled values: the network name contains no quote (it is
"regtest"/"testnet5"/"signet"), the window renders as nonempty decimal
digits, and the hex fields are exactly 64 characters (their content is
irrelevant — fixed width makes them unambiguous). -/
def AnchorFields.WF (f : AnchorFields) : Prop :=
  (∀ c ∈ f.chain, c ≠ '"') ∧
  f.windowDigits ≠ [] ∧
  (∀ c ∈ f.windowDigits, c.isDigit) ∧
  f.scores.length = 64 ∧
  f.split.length = 64 ∧
  f.entities.length = 64 ∧
  f.tip.length = 64

/-- The canonical anchor-commitment encoding — the exact field order
and punctuation of `jobs::audit::anchor_commitment`'s format string. -/
def encode (f : AnchorFields) : List Char :=
  "{\"chain\":\"".toList ++ f.chain ++
  "\",\"window\":".toList ++ f.windowDigits ++
  ",\"scores_digest\":\"".toList ++ f.scores ++
  "\",\"split_digest\":\"".toList ++ f.split ++
  "\",\"entities_digest\":\"".toList ++ f.entities ++
  "\",\"tip\":\"".toList ++ f.tip ++
  "\"".toList

/-- The decoder: the fixed skeleton plus the field boundaries (quote
for the chain, digits for the window, exact width for the hex). -/
def decode (s : List Char) : Option AnchorFields := do
  let s ← stripLit "{\"chain\":\"".toList s
  let (chain, s) ← takeUntil '"' s
  let s ← stripLit ",\"window\":".toList s
  let (digits, s) := takeDigits s
  let s ← stripLit ",\"scores_digest\":\"".toList s
  let (scores, s) ← takeN 64 s
  let s ← stripLit "\",\"split_digest\":\"".toList s
  let (split, s) ← takeN 64 s
  let s ← stripLit "\",\"entities_digest\":\"".toList s
  let (entities, s) ← takeN 64 s
  let s ← stripLit "\",\"tip\":\"".toList s
  let (tip, s) ← takeN 64 s
  let s ← stripLit "\"".toList s
  if s ≠ [] then none
  else some ⟨chain, digits, scores, split, entities, tip⟩

/-- Splitting digits off the front: if `ds` are all digits and the
remainder starts with a non-digit, takeDigits recovers both. -/
theorem takeDigits_append {ds rest : List Char}
    (hd : ∀ c ∈ ds, c.isDigit)
    (hr : ∀ c, rest.head? = some c → ¬ c.isDigit) :
    takeDigits (ds ++ rest) = (ds, rest) := by
  induction ds with
  | nil =>
    cases rest with
    | nil => rfl
    | cons c rest =>
      have hc : ¬ c.isDigit := hr c rfl
      simp [takeDigits, hc]
  | cons c ds ih =>
    have hc : c.isDigit := hd c (by simp)
    have hds : ∀ c' ∈ ds, c'.isDigit := fun c' hc' => hd c' (by simp [hc'])
    simp [takeDigits, hc, ih hds]

/-- Roundtrip: decoding an encoded well-formed record recovers it. -/
theorem decode_encode (f : AnchorFields) (hf : f.WF) :
    decode (encode f) = some f := by
  obtain ⟨hchain, _hdne, hdig, hsc, hsp, hen, htp⟩ := hf
  have h_tu : ∀ rest : List Char,
      takeUntil '"' (f.chain ++ '"' :: rest) = some (f.chain, rest) :=
    fun rest => takeUntil_append hchain
  have h_td : ∀ rest : List Char,
      takeDigits (f.windowDigits ++ ',' :: rest) =
        (f.windowDigits, ',' :: rest) :=
    fun rest => takeDigits_append hdig (by
      intro c hc
      simp only [List.head?_cons, Option.some.injEq] at hc
      subst hc
      decide)
  simp [encode, decode, stripLit, List.append_assoc,
    h_tu, h_td,
    takeN_append_of_length hsc, takeN_append_of_length hsp,
    takeN_append_of_length hen, takeN_append_of_length htp]

/-- Injectivity — the direction that makes "same commitment, same
state" sound: two well-formed records with the same canonical bytes
are the same record. (SHA-256 collision resistance then lifts this to
the commitment.) -/
theorem anchor_encode_injective {f g : AnchorFields}
    (hf : f.WF) (hg : g.WF) (h : encode f = encode g) : f = g := by
  have h1 := decode_encode f hf
  have h2 := decode_encode g hg
  rw [h] at h1
  rw [h2] at h1
  exact (Option.some.inj h1).symm
"#;
}

/// Executable mirror of the verified encoder: the exact canonical
/// string `jobs::audit::anchor_commitment` hashes. The parity test
/// proves the two agree by comparing SHA-256 outputs.
pub fn model_commitment_input(
    chain: &str,
    window: u64,
    scores_hex: &str,
    split_hex: &str,
    entities_hex: &str,
    tip: &str,
) -> String {
    format!(
        "{{\"chain\":\"{chain}\",\"window\":{window},\
         \"scores_digest\":\"{scores_hex}\",\
         \"split_digest\":\"{split_hex}\",\
         \"entities_digest\":\"{entities_hex}\",\
         \"tip\":\"{tip}\"}}"
    )
}

/// Executable mirror of the entities-root material: the
/// `entity:hex-digest` lines, sorted, each terminated by a newline.
pub fn model_entities_material(mut lines: Vec<String>) -> String {
    lines.sort();
    let mut material = String::new();
    for line in lines {
        material.push_str(&line);
        material.push('\n');
    }
    material
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::audit::{anchor_commitment, Anchor};
    use crate::jobs::crypto::sha256;
    use crate::jobs::entity::{entities_root, group_legs, record_digest};
    use crate::jobs::payout::PayoutLeg;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn model_encoder_matches_production_commitment() {
        let anchor = Anchor {
            window: 42,
            scores_digest: sha256(b"window-42 scores"),
            split_digest: sha256(b"window-42 split"),
            entities_digest: sha256(b"window-42 entities"),
        };
        let tip = "ab".repeat(32);
        for chain in ["regtest", "testnet5", "signet"] {
            let model = model_commitment_input(
                chain,
                anchor.window,
                &hex(&anchor.scores_digest),
                &hex(&anchor.split_digest),
                &hex(&anchor.entities_digest),
                &tip,
            );
            assert_eq!(
                sha256(model.as_bytes()),
                anchor_commitment(&anchor, chain, &tip),
                "the verified encoding IS the production encoding                  (chain {chain})"
            );
        }
    }

    #[test]
    fn distinct_states_commit_distinctly() {
        // anchor_encode_injective demonstrated on the production
        // commitment: changing any one field changes the commitment.
        let anchor = Anchor {
            window: 42,
            scores_digest: sha256(b"s"),
            split_digest: sha256(b"p"),
            entities_digest: sha256(b"e"),
        };
        let tip = "aa".repeat(32);
        let base = anchor_commitment(&anchor, "signet", &tip);
        let mut other_window = anchor;
        other_window.window = 43;
        assert_ne!(base, anchor_commitment(&other_window, "signet", &tip));
        assert_ne!(base, anchor_commitment(&anchor, "regtest", &tip));
        assert_ne!(
            base,
            anchor_commitment(&anchor, "signet", &"bb".repeat(32))
        );
    }

    fn leg(miner: &str, address: &str, sats: u64) -> PayoutLeg {
        PayoutLeg {
            miner: miner.into(),
            address: address.into(),
            amount_sats: sats,
            pubkey: "ab".repeat(33),
            sighash_all: "cd".repeat(32),
            sighash_single: "ef".repeat(32),
            signature_single: "01".repeat(70),
        }
    }

    #[test]
    fn entities_material_is_permutation_invariant_and_matches_production() {
        // root_perm_invariant + join_injective demonstrated: every
        // ordering of the same records yields the same material and
        // the same root, and the model's material hashes to
        // production's entities_root.
        let legs = vec![
            leg("miner-2", "bcrt1qzzz", 80_000),
            leg("miner-1", "tb1qaaa", 120_000),
            leg("miner-3", "tb1qmmm", 30_000),
        ];
        let by_miner = |l: &PayoutLeg| l.miner.clone();
        let records = group_legs(&legs, 7, &by_miner);
        let lines: Vec<String> = records
            .iter()
            .map(|r| format!("{}:{}", r.entity, hex(&record_digest(r))))
            .collect();
        let production_root = entities_root(&records);
        // All 6 permutations of the lines give the same material/root.
        let perms = [
            [0usize, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ];
        for p in perms {
            let shuffled: Vec<String> =
                p.iter().map(|&i| lines[i].clone()).collect();
            let material = model_entities_material(shuffled);
            assert_eq!(
                sha256(material.as_bytes()),
                production_root,
                "permutation {p:?} must not change the root"
            );
        }
        // Dropping an entity changes the root (the join is injective).
        let fewer = model_entities_material(lines[..2].to_vec());
        assert_ne!(sha256(fewer.as_bytes()), production_root);
    }
}
