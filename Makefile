# Makefile — build helpers for the gnostr-pool demo stack.
#
# core:        build bitcoind + bitcoin-cli from the pinned Bitcoin Core
#              submodule (rbitcoin/third_party/bitcoin @ v31.3) — the wallet
#              sidecar for fill_mempool/--tx-spam and the script-oracle
#              corpus.
# gui:         same source, BUILD_GUI=ON in a separate build dir — the
#              bitcoin-qt binary used by `gnostr-pool --gui` (needs Qt6:
#              `brew install qt`).
# install-gui: copy bitcoin-qt into ./bin; the orchestrator prefers it over
#              a PATH bitcoin-qt (BITCOIN_QT_BIN still wins).
# rbitcoin:    build the in-tree chain node (rbitcoin-node + rbitcoin-cli).
# testnet5:    build the BIP95 draft build (testnet5/ submodule: bitcoind,
#              bitcoin-cli, bitcoin-gui) — REQUIRED binaries for
#              `--chain testnet5 --gui` (stock Core v32 dies on the unknown
#              chain), plus the orchestrator and rbitcoin-node.
# spec:        regenerate the Lean 4 verification modules under spec/lean/
#              and machine-check them (scripts/verify-spec.sh; needs
#              elan/Lean — the proof check skips cleanly without it).
# spec-verbose: same modules, watching the checker work — per-tactic
#              timings (omega/simp) and kernel type-checks for each.
#
# Binaries land in:
#   Core:     rbitcoin/third_party/bitcoin/build/bin/
#   Core GUI: rbitcoin/third_party/bitcoin/build-gui/bin/bitcoin-qt
#   rbitcoin: the shared cargo target dir (cargo metadata decides).
#   testnet5: testnet5/build/bin/

CORE_DIR      := rbitcoin/third_party/bitcoin
CORE_BUILD    := $(CORE_DIR)/build
CORE_GUI_BUILD:= $(CORE_DIR)/build-gui
# Core submodule pin (v31.3) — keep in sync with the rbitcoin
# third_party/bitcoin gitlink. (rbitcoin's script-oracle CORPUS pin in
# rbitcoin/scripts/core-functional/init-submodule.sh is a separate pin
# for a separate purpose and does not follow this one.)
CORE_PIN      := 107ecee166a4ddf7acb8d9cc9b8627888becea91
# Homebrew Qt6 is keg-only; hand cmake its prefix explicitly.
QT_PREFIX     := $(shell brew --prefix qt 2>/dev/null)
# BIP95 draft build: the testnet5 submodule (gnostr-org/testnet5 @ the
# recorded gitlink). bitcoind/bitcoin-gui here are what `--chain testnet5`
# requires; see the testnet5 target.
T5_DIR        := testnet5
T5_BUILD      := $(T5_DIR)/build

# elan-installed Lean toolchain for the spec targets; harmless when absent
# (verify-spec.sh skips the proof check cleanly).
ELAN_BIN      := $(HOME)/.elan/bin

# Wipe a cmake build dir whose cached generator is not Ninja: a stale
# "Unix Makefiles" configure (an old manual cmake run) makes cmake
# refuse to reconfigure with -G Ninja ("generator does not match").
define wipe-stale-generator
	@if [ -f $(1)/CMakeCache.txt ] && \
	    ! grep -q 'CMAKE_GENERATOR:INTERNAL=Ninja' $(1)/CMakeCache.txt; then \
		echo "$(1): stale non-Ninja generator — wiping the build dir"; \
		rm -rf $(1); \
	fi
endef

.PHONY: all help core core-checkout gui install-gui rbitcoin clean-core \
        clean-gui testnet5 testnet5-checkout clean-testnet5 spec \
        spec-verbose vocab signet-test testnet5-test smoke

# Bare `make` prints the target list (designer ask); building stays an
# explicit choice.
.DEFAULT_GOAL := help

help:
	@echo "gnostr-pool make targets:"
	@echo ""
	@echo "  core           bitcoind + bitcoin-cli from the pinned Core"
	@echo "                 submodule (wallet sidecar, script oracle)"
	@echo "  gui            bitcoin-qt (separate build dir; needs Qt6)"
	@echo "  install-gui    copy bitcoin-qt into ./bin (ad-hoc re-signed)"
	@echo "  rbitcoin       the chain node (rbitcoin-node + rbitcoin-cli)"
	@echo "  testnet5       the BIP95 draft build (testnet5/ submodule) —"
	@echo "                 required for --chain testnet5 --gui"
	@echo "  spec           regenerate + machine-check the Lean 4 specs"
	@echo "  spec-verbose   same, watching the checker (per-tactic timings)"
	@echo "  vocab          the vocabulary gate (scripts/vocab-lint.sh)"
	@echo "  signet-test    the canonical private-signet demo run — full"
	@echo "                 economy, GUI; keeps the chain by"
	@echo "                 default (CLEAN=true WIPES it); knobs are env"
	@echo "                 overrides, e.g. make signet-test GUI=false BLOCK_TIME=30"
	@echo "  testnet5-test  the testnet5 mining demo (BIP95 draft chain) —"
	@echo "                 GUI + OPEN on by default (CLEAN=true WIPES); needs make testnet5"
	@echo "  smoke          per-network smoke (NET=regtest|signet-custom|"
	@echo "                 signet-global|testnet5; testnet5 skips w/o build;"
	@echo "                 GUI=true boots the Qt wallet mirror)"
	@echo "  all            rbitcoin + core + testnet5"
	@echo "  clean-core     remove the Core build trees"
	@echo "  clean-gui      remove the GUI build tree"
	@echo "  clean-testnet5 remove the testnet5 build tree"
	@echo ""
	@echo "  Bare 'make' prints this help; builds are explicit."
	@echo "  Live test (standing order): see AGENTS.md, Testing — the"
	@echo "  canonical custom-signet command."

all: rbitcoin core testnet5

# Shallow submodule checkout at the pin, widened to the buildable tree
# (the script-oracle sparse set covers test data only; a build needs all
# of src/ plus cmake/).
core-checkout:
	@test -e $(CORE_DIR)/.git || git submodule update --init $(CORE_DIR)
	@git -C $(CORE_DIR) cat-file -e $(CORE_PIN) 2>/dev/null \
		|| git -C $(CORE_DIR) fetch --depth 1 origin tag v31.3
	@git -C $(CORE_DIR) checkout -q $(CORE_PIN)
	@git -C $(CORE_DIR) sparse-checkout add src cmake 2>/dev/null \
		|| git -C $(CORE_DIR) sparse-checkout disable
	@test -f $(CORE_DIR)/src/script/interpreter.cpp \
		|| { echo "core-checkout: src/ missing"; exit 1; }

core: core-checkout
	$(call wipe-stale-generator,$(CORE_BUILD))
	cmake -S $(CORE_DIR) -B $(CORE_BUILD) -G Ninja \
		-DCMAKE_BUILD_TYPE=RelWithDebInfo \
		-DBUILD_GUI=OFF -DBUILD_TESTS=OFF -DBUILD_BENCH=OFF \
		-DENABLE_ZMQ=OFF -DWITH_BDB=OFF
	cmake --build $(CORE_BUILD) --parallel --target bitcoind bitcoin-cli
	@echo "core binaries: $(CORE_BUILD)/bin"

gui: core-checkout
	@test -n "$(QT_PREFIX)" || { echo "gui: Qt6 not found — brew install qt"; exit 1; }
	$(call wipe-stale-generator,$(CORE_GUI_BUILD))
	cmake -S $(CORE_DIR) -B $(CORE_GUI_BUILD) -G Ninja \
		-DCMAKE_BUILD_TYPE=RelWithDebInfo \
		-DBUILD_GUI=ON -DBUILD_TESTS=OFF -DBUILD_BENCH=OFF \
		-DENABLE_ZMQ=OFF -DWITH_BDB=OFF \
		-DCMAKE_PREFIX_PATH=$(QT_PREFIX)
	cmake --build $(CORE_GUI_BUILD) --parallel --target bitcoin-qt
	@echo "gui binary: $(CORE_GUI_BUILD)/bin/bitcoin-qt"

# Local install, no sudo; the plain binary is enough (the .app bundle comes
# from Core's separate deploy tooling, which we don't need).
install-gui: gui
	@mkdir -p $(CURDIR)/bin
	ditto $(CORE_GUI_BUILD)/bin/bitcoin-qt $(CURDIR)/bin/bitcoin-qt
	# The build tree's bitcoin-qt is ad-hoc linker-signed; the copied
	# binary's stale cdhash gets it SIGKILLed at exec ("Taskgated
	# Invalid Signature" — the --gui-not-starting bug of 2026-11-29).
	# Re-sign ad-hoc after the copy so the installed binary always
	# launches.
	codesign --force --sign - $(CURDIR)/bin/bitcoin-qt
	@echo "installed: $(CURDIR)/bin/bitcoin-qt"

rbitcoin:
	cargo build --manifest-path rbitcoin/Cargo.toml \
		-p rbitcoin-node -p rbitcoin-cli

# The BIP95 draft build: bitcoind + bitcoin-gui from the testnet5 submodule.
# --chain testnet5 hard-requires these (src/chain.rs start_gui and
# core_bin refuse to fall back to stock Core on this chain).
testnet5-checkout:
	@test -e $(T5_DIR)/.git || git submodule update --init $(T5_DIR)
	@test -f $(T5_DIR)/CMakeLists.txt \
		|| { echo "testnet5-checkout: $(T5_DIR) has no CMakeLists.txt"; exit 1; }

testnet5: testnet5-checkout rbitcoin
	@test -n "$(QT_PREFIX)" || { echo "testnet5: Qt6 not found — brew install qt (needed for bitcoin-gui)"; exit 1; }
	$(call wipe-stale-generator,$(T5_BUILD))
	cmake -S $(T5_DIR) -B $(T5_BUILD) -G Ninja \
		-DCMAKE_BUILD_TYPE=RelWithDebInfo \
		-DBUILD_GUI=ON -DBUILD_TESTS=OFF -DBUILD_BENCH=OFF \
		-DENABLE_ZMQ=OFF -DWITH_BDB=OFF \
		-DCMAKE_PREFIX_PATH=$(QT_PREFIX)
	cmake --build $(T5_BUILD) --parallel --target bitcoind bitcoin-cli bitcoin-gui
	cargo build --bin gnostr-pool-orchestrator
	@echo "testnet5 binaries: $(T5_BUILD)/bin (run: cargo run --bin gnostr-pool-orchestrator -- --chain testnet5 --gui --dashboard --debug-quorum)"

clean-testnet5:
	rm -rf $(T5_BUILD)

clean-core:
	rm -rf $(CORE_BUILD)

clean-gui:
	rm -rf $(CORE_GUI_BUILD)

# Lean 4 verification of the machine-checked specs (spec/lean/). Run from
# spec/lean so elan picks up the pinned toolchain (lean-toolchain file).
spec:
	PATH="$(ELAN_BIN):$$PATH" scripts/verify-spec.sh

# The vocabulary gate (scripts/vocab-lint.sh): the banned-word list and
# the allowed exceptions live in the script. Also runs as the tracked
# pre-commit hook (git config core.hooksPath .githooks).
vocab:
	scripts/vocab-lint.sh

# signet-test: the canonical private-signet demo run — the full economy
# (CoinJoins with sealed memos, tx spam, dashboard, Qt GUI). The chain
# PERSISTS by default; CLEAN=true wipes the
# custom-signet datadir first (safe only because the test keys are
# deterministic — never on a network you care about). Every knob is an
# env override. Flag knobs accept BOTH conventions: boolean
# (GUI=true / GUI=false) and the bare-flag form (GUI=--gui / GUI=
# empty) — true/1/yes/--flag enable, anything else disables:
#
#   make signet-test                          the canonical command (keeps chain)
#   make signet-test CLEAN=true               fresh chain (WIPES the datadir)
#   make signet-test GUI=false                headless (no Qt)
#   make signet-test POOLS=4 MINERS=20        bigger mesh
#   make signet-test BLOCK_TIME=30            30s blocks (E1 race window)
#
# Needs bin/bitcoin-qt for the GUI (make install-gui) unless GUI=false.
# ---- shared knobs (both demo targets; env-overridable) -----------------
LOGGING          ?= debug
POOLS            ?= 2
MINERS           ?= 10
GAPS             ?= false   # GAPS=true: miners mine only the gap ranges
DASHBOARD        ?= true
# flag knobs (true/false or bare-flag — see `flag` below):
DEBUG_QUORUM     ?= false    # --debug-quorum: fast demo quorum
NO_MINE          ?= false    # --no-mine: mesh up, no block production
PUBLIC           ?= false    # --public: join the public IPFS DHT
# value knobs (empty = the flag is absent):
PROTOCOL         ?=          # --protocol <STRING>: private mesh namespace
CONNECT          ?=          # --connect <multiaddr>: join a running mesh
CPU_PERCENT      ?=          # --cpu-percent <N>: cap the grinding CPU

# ---- signet-test knobs -------------------------------------------------
CHAIN            ?= signet
# the custom-signet challenge: both spellings work —
# SIGNET_CHALLENGE=51 (readable) or SIGNETCHALLENGE=51 (the CLI flag's
# spelling); the underscore form wins when both are set.
SIGNET_CHALLENGE ?= 51
SIGNETCHALLENGE  ?= $(SIGNET_CHALLENGE)
BLOCK_TIME       ?= 1
TX_SPAM          ?= 1
COINJOIN_SPAM    ?= true
TX_NOTES         ?=          # --tx-notes <secs>: labeled-flows demo
signet-test: GUI ?= true
signet-test: CLEAN ?= false   # CLEAN=true WIPES the datadir (opt-in)
signet-test: OPEN ?= false

# ---- testnet5-test knobs -----------------------------------------------
# GUI + OPEN on by default; CLEAN=true WIPES the datadir (safe only
# because the draft chain's keys are deterministic).
# --tx-spam/--coinjoin-spam/--tx-notes are regtest/signet only
# (tx_demo_chains) — absent here.
testnet5-test: GUI ?= true
testnet5-test: CLEAN ?= false
testnet5-test: OPEN ?= true

# flag-knob normalization: $(call flag,--flag,$(VALUE)) -> --flag when
# VALUE is true/1/yes/--flag, empty otherwise.
flag = $(if $(filter true 1 yes $(1),$(2)),$(1),)

signet-test:
	cargo run -- --logging $(LOGGING) --pools $(POOLS) --miners $(MINERS) --chain $(CHAIN) --signetchallenge $(SIGNETCHALLENGE) --signet-block-time $(BLOCK_TIME) --tx-spam $(TX_SPAM) $(call flag,--coinjoin-spam,$(COINJOIN_SPAM)) $(call flag,--dashboard,$(DASHBOARD)) $(call flag,--gui,$(GUI)) $(call flag,--gaps,$(GAPS)) $(call flag,--clean,$(CLEAN)) $(call flag,--debug-quorum,$(DEBUG_QUORUM)) $(call flag,--no-mine,$(NO_MINE)) $(call flag,--public,$(PUBLIC)) $(call flag,--open,$(OPEN)) $(if $(PROTOCOL),--protocol $(PROTOCOL),) $(if $(CONNECT),--connect $(CONNECT),) $(if $(CPU_PERCENT),--cpu-percent $(CPU_PERCENT),) $(if $(TX_NOTES),--tx-notes $(TX_NOTES),)

testnet5-test:
	@test -x testnet5/build/bin/bitcoind || { echo "testnet5-test: build missing — run: make testnet5"; exit 1; }
	cargo run -- --logging $(LOGGING) --pools $(POOLS) --miners $(MINERS) --chain testnet5 $(call flag,--dashboard,$(DASHBOARD)) $(call flag,--gui,$(GUI)) $(call flag,--gaps,$(GAPS)) $(call flag,--clean,$(CLEAN)) $(call flag,--debug-quorum,$(DEBUG_QUORUM)) $(call flag,--no-mine,$(NO_MINE)) $(call flag,--public,$(PUBLIC)) $(call flag,--open,$(OPEN)) $(if $(PROTOCOL),--protocol $(PROTOCOL),) $(if $(CONNECT),--connect $(CONNECT),) $(if $(CPU_PERCENT),--cpu-percent $(CPU_PERCENT),)

# smoke: the per-network end-to-end smoke (scripts/smoke.sh). NET picks
# the network: regtest (default), signet-custom, signet-global,
# testnet5 (skips loudly without the testnet5 build). GUI=true boots
# the Qt wallet mirror (needs bin/bitcoin-qt via make install-gui;
# testnet5 uses its own build's bitcoin-gui).
NET ?= regtest
smoke: GUI ?= false
SIGNET_CHALLENGE ?= 51
smoke:
	GUI=$(GUI) SIGNET_CHALLENGE=$(SIGNET_CHALLENGE) scripts/smoke.sh $(NET)

spec-verbose:
	@for m in spec/lean/*.lean; do \
		echo "=== $$m ==="; \
		( cd spec/lean && PATH="$(ELAN_BIN):$$PATH" \
			lean -D profiler=true -D profiler.threshold=1 \
			$$(basename $$m) ) || exit 1; \
	done
