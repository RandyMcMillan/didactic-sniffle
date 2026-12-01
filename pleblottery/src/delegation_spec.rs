//! Lean 4 verification spec for the anchor-nonce delegation's merkle
//! fold (`delegation::merkle_root` / `delegation::block_root` /
//! `delegation::anchor_share_root`'s extranonce split;
//! docs/ANCHOR_NONCE.md, E3).
//!
//! The hash is a PARAMETER (`H`), not a model: sha256d's collision
//! resistance is assumed, and the TREE SHAPE — the thing the pool's
//! share verification and the miner's re-rooting must agree on exactly —
//! is what is proven, over ALL inputs. Proved in Lean 4:
//!
//!   1. CONSENSUS PINS (`fold_single`, `fold_pair`,
//!      `fold_odd_duplicates_last`, `fold_four`, `fold_five`) — the
//!      fold's exact shape on 1..5 leaves, including duplicate-last on
//!      EVERY odd level, not just the leaves. These are computational
//!      (`rfl`): any change to the fold breaks them at compile time.
//!   2. LIVENESS (`merkleFold_some`) — every non-empty leaf list has a
//!      root; the fuel in the model is sufficient by `pairUp_shrinks`
//!      (each round at least halves a layer of two or more).
//!   3. ONLY THE ANCHOR LEAF CHANGES (`blockRoot_only_anchor_changes`)
//!      — the pool's reconstruction of the block root after a nonce bump
//!      has the template's leaf count, holds exactly the mutated anchor
//!      at the anchor's position, and leaves every other template
//!      transaction committed unchanged. A delegated gaps miner can
//!      re-root the anchor and NOTHING else.
//!   4. THE COINBASE IS UNTOUCHABLE (`blockRoot_coinbase_untouched`) —
//!      the anchor's leaf is never position 0, so the delegation can
//!      never rewrite the coinbase commitment (the coinbase commits the
//!      full extranonce — the pool's own territory).
//!   5. THE EXTRANONCE SPLIT LOSES NOTHING (`splitExtranonce_spec`) —
//!      coinbase part ++ anchor nonce IS the full extranonce and the
//!      anchor nonce is exactly 8 bytes: the coinbase commits the whole
//!      extranonce (a well-formed coinbase) with the anchor nonce as its
//!      tail. This is the regression 4627e47aa fixed, pinned as a
//!      theorem.
//!
//! Model vs production: the Lean fold is fueled (structural recursion on
//! a Nat) where production loops; `pairUp_shrinks` is the proof that
//! `xs.length` fuel always suffices, so the two compute the same root.
//! Production's `merkle_root` panics on an empty leaf list; the model
//! returns `none` there — unreachable from `block_root`, whose leaf list
//! always starts with the coinbase. The byte-level pieces (sha256d,
//! witness serialization, the memo-section scan) are outside the model;
//! `delegation.rs`'s unit tests cover them against real transactions.
//!
//! Checking: `scripts/verify-spec.sh` emits the module via
//! `gnostr-delegation-spec-emit` and runs `lean` on it when a toolchain
//! is installed.

use lean_spec::lean_spec;

lean_spec! {
    emit_delegation_lean;

    raw: r#"/- The anchor-nonce delegation's merkle fold, stated and proven over ALL
inputs. H is an abstract pair hash (production: sha256d of the
concatenated children); the tree SHAPE is what is proven, the hash is a
parameter. -/

/-- One tree round: hash adjacent pairs; on odd length the last leaf is
duplicated (Bitcoin consensus). -/
def pairUp (H : α → α → α) : List α → List α
  | [] => []
  | [a] => [H a a]
  | a :: b :: rest => H a b :: pairUp H rest

/-- The merkle fold, fueled by the layer length: every round at least
halves a layer of two or more (`pairUp_shrinks`), so `xs.length` fuel
always suffices. -/
def merkleFoldFuel (H : α → α → α) : Nat → List α → Option α
  | _, [x] => some x
  | 0, _ => none
  | fuel + 1, xs => merkleFoldFuel H fuel (pairUp H xs)

/-- The consensus merkle root of a leaf list. The empty list has no root
(production's `merkle_root` would panic; its only callers always pass at
least the coinbase leaf). -/
def merkleFold (H : α → α → α) (xs : List α) : Option α :=
  merkleFoldFuel H xs.length xs

/-- CONSENSUS PIN, one leaf: the root is the leaf itself. -/
theorem fold_single (H : α → α → α) (a : α) :
    merkleFold H [a] = some a := rfl

/-- CONSENSUS PIN, two leaves: the root is their pair hash. -/
theorem fold_pair (H : α → α → α) (a b : α) :
    merkleFold H [a, b] = some (H a b) := rfl

/-- CONSENSUS PIN, odd level: the last leaf is duplicated before
hashing. -/
theorem fold_odd_duplicates_last (H : α → α → α) (a b c : α) :
    merkleFold H [a, b, c] = some (H (H a b) (H c c)) := rfl

/-- CONSENSUS PIN, even level: plain pairwise reduction. -/
theorem fold_four (H : α → α → α) (a b c d : α) :
    merkleFold H [a, b, c, d] = some (H (H a b) (H c d)) := rfl

/-- CONSENSUS PIN, two odd levels: duplication applies at EVERY odd
level, not just the leaves. -/
theorem fold_five (H : α → α → α) (a b c d e : α) :
    merkleFold H [a, b, c, d, e] =
      some (H (H (H a b) (H c d)) (H (H e e) (H e e))) := rfl

/-- The empty list has no root (model totality; unreachable from
`blockRoot`, whose leaf list always starts with the coinbase). -/
theorem fold_empty (H : α → α → α) :
    merkleFold H ([] : List α) = none := rfl

/-- One round halves the layer (rounding up). -/
theorem pairUp_length (H : α → α → α) (xs : List α) :
    (pairUp H xs).length = (xs.length + 1) / 2 := by
  fun_induction pairUp H xs with
  | case1 => simp
  | case2 a => simp
  | case3 a b rest ih =>
    simp only [List.length_cons]
    omega

/-- One round strictly shrinks any layer of two or more — the fold's
termination measure. -/
theorem pairUp_shrinks (H : α → α → α) (xs : List α)
    (h : 2 ≤ xs.length) : (pairUp H xs).length < xs.length := by
  rw [pairUp_length]; omega

/-- The fold never exhausts its fuel on a non-empty list. -/
theorem merkleFoldFuel_some (H : α → α → α) :
    ∀ (fuel : Nat) (xs : List α), xs ≠ [] → xs.length ≤ fuel →
      (merkleFoldFuel H fuel xs).isSome := by
  intro fuel
  induction fuel with
  | zero =>
    intro xs hne hlen
    cases xs with
    | nil => exact absurd rfl hne
    | cons a rest => simp at hlen
  | succ fuel ih =>
    intro xs hne hlen
    cases xs with
    | nil => exact absurd rfl hne
    | cons a rest =>
      cases rest with
      | nil => rfl
      | cons b rest' =>
        have h2 : 2 ≤ (a :: b :: rest').length := by simp
        have hlen' : (pairUp H (a :: b :: rest')).length ≤ fuel := by
          have := pairUp_shrinks H _ h2; omega
        have hne' : pairUp H (a :: b :: rest') ≠ [] := by
          have hlen0 : (pairUp H (a :: b :: rest')).length ≠ 0 := by
            have := pairUp_length H (a :: b :: rest'); omega
          intro h
          rw [h] at hlen0
          simp at hlen0
        exact ih _ hne' hlen'

/-- LIVENESS: every non-empty leaf list has a root. -/
theorem merkleFold_some (H : α → α → α) (xs : List α) (h : xs ≠ []) :
    (merkleFold H xs).isSome :=
  merkleFoldFuel_some H xs.length xs h (Nat.le_refl _)

/-- Replace the i-th element (0-based); out-of-range is the identity. -/
def setAt : Nat → α → List α → List α
  | _, _, [] => []
  | 0, v, _ :: rest => v :: rest
  | i + 1, v, x :: rest => x :: setAt i v rest

/-- Replacement preserves length. -/
theorem setAt_length (i : Nat) (v : α) (xs : List α) :
    (setAt i v xs).length = xs.length := by
  induction i generalizing xs with
  | zero => cases xs <;> simp [setAt]
  | succ i ih =>
    cases xs with
    | nil => simp [setAt]
    | cons x rest => simp [setAt, ih]

/-- In range, the replaced position holds exactly the new value. -/
theorem setAt_getElem_self (i : Nat) (v : α) (xs : List α)
    (h : i < xs.length) : (setAt i v xs)[i]? = some v := by
  induction i generalizing xs with
  | zero =>
    cases xs with
    | nil => simp at h
    | cons x rest => rfl
  | succ i ih =>
    cases xs with
    | nil => simp at h
    | cons x rest =>
      have h' : i < rest.length := by simpa using h
      simp [setAt, ih rest h']

/-- Every other position is untouched. -/
theorem setAt_getElem_other (i j : Nat) (v : α) (xs : List α)
    (h : j ≠ i) : (setAt i v xs)[j]? = xs[j]? := by
  induction i generalizing j xs with
  | zero =>
    cases xs with
    | nil => rfl
    | cons x rest =>
      cases j with
      | zero => exact absurd rfl h
      | succ j => rfl
  | succ i ih =>
    cases xs with
    | nil => rfl
    | cons x rest =>
      cases j with
      | zero => rfl
      | succ j =>
        have h' : j ≠ i := by omega
        simp [setAt, ih j rest h']

/-- The pool's share-verification basis (model of
`delegation::block_root`): the tree over [coinbase_txid, ...template
txids] with the anchor's leaf — at position `anchorIndex + 1`, right
after the coinbase — replaced by `mutated`. -/
def blockRoot (H : α → α → α) (coinbaseTxid : α) (txids : List α)
    (anchorIndex : Nat) (mutated : α) : Option α :=
  merkleFold H (setAt (anchorIndex + 1) mutated (coinbaseTxid :: txids))

/-- ONLY THE ANCHOR LEAF CHANGES: the reconstruction has the template's
leaf count, the anchor's position holds exactly the mutated anchor, and
every other leaf is the template's own. A delegated gaps miner can
re-root the anchor and NOTHING else — every other template transaction
stays committed unchanged in the root it grinds. -/
theorem blockRoot_only_anchor_changes (cb : α)
    (txids : List α) (anchorIndex : Nat) (mutated : α)
    (h : anchorIndex < txids.length) :
    let recon := setAt (anchorIndex + 1) mutated (cb :: txids)
    recon.length = (cb :: txids).length ∧
    recon[anchorIndex + 1]? = some mutated ∧
    (∀ j, j ≠ anchorIndex + 1 → recon[j]? = (cb :: txids)[j]?) := by
  intro recon
  refine ⟨setAt_length _ _ _,
    ?_, fun j hj => setAt_getElem_other _ _ _ _ hj⟩
  exact setAt_getElem_self _ _ _
    (by simp only [List.length_cons]; omega)

/-- The coinbase leaf (position 0) is never the anchor's: the delegation
can never rewrite the coinbase commitment — the coinbase commits the
full extranonce, which is the pool's own signed territory. -/
theorem blockRoot_coinbase_untouched (cb : α)
    (txids : List α) (anchorIndex : Nat) (mutated : α) :
    (setAt (anchorIndex + 1) mutated (cb :: txids))[0]? = some cb := by
  rw [setAt_getElem_other _ _ _ _ (by omega : 0 ≠ anchorIndex + 1)]
  simp

/-- The full-extranonce split (model of `delegation::anchor_share_root`'s
split): the anchor nonce is the LAST 8 bytes; the coinbase part is
everything before them. None when the extranonce is too short. -/
def splitExtranonce (en : List α) : Option (List α × List α) :=
  if 8 ≤ en.length then
    some (en.take (en.length - 8), en.drop (en.length - 8))
  else none

/-- The split loses nothing and the nonce is exactly 8 bytes: coinbase
part ++ anchor nonce IS the full extranonce — the coinbase commits the
whole extranonce (a well-formed coinbase), and the anchor nonce is its
tail. -/
theorem splitExtranonce_spec (en : List α) (cbPart nonce : List α)
    (h : splitExtranonce en = some (cbPart, nonce)) :
    en = cbPart ++ nonce ∧ nonce.length = 8 := by
  unfold splitExtranonce at h
  split at h
  · rename_i hle
    simp only [Option.some.injEq, Prod.mk.injEq] at h
    obtain ⟨h1, h2⟩ := h
    subst h1; subst h2
    refine ⟨?_, ?_⟩
    · exact (List.take_append_drop _ _).symm
    · rw [List.length_drop]; omega
  · simp at h
"#;
}
