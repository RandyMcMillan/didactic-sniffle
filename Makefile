# Makefile — build helpers for the gnostr-pool demo stack.
#
# core:        build bitcoind + bitcoin-cli from the pinned Bitcoin Core
#              submodule (rbitcoin/third_party/bitcoin @ v32.1) — the wallet
#              sidecar for fill_mempool/--tx-spam and the script-oracle
#              corpus.
# gui:         same source, BUILD_GUI=ON in a separate build dir — the
#              bitcoin-qt binary used by `gnostr-pool --gui` (needs Qt6:
#              `brew install qt`).
# install-gui: copy bitcoin-qt into ./bin; the orchestrator prefers it over
#              a PATH bitcoin-qt (BITCOIN_QT_BIN still wins).
# rbitcoin:    build the in-tree chain node (rbitcoin-node + rbitcoin-cli).
#
# Binaries land in:
#   Core:     rbitcoin/third_party/bitcoin/build/bin/
#   Core GUI: rbitcoin/third_party/bitcoin/build-gui/bin/bitcoin-qt
#   rbitcoin: the shared cargo target dir (cargo metadata decides).

CORE_DIR      := rbitcoin/third_party/bitcoin
CORE_BUILD    := $(CORE_DIR)/build
CORE_GUI_BUILD:= $(CORE_DIR)/build-gui
# script-oracle pin (v32.1); keep in sync with
# rbitcoin/scripts/core-functional/init-submodule.sh
CORE_PIN      := f0de87f040621468b956f01f526a43a010310501
# Homebrew Qt6 is keg-only; hand cmake its prefix explicitly.
QT_PREFIX     := $(shell brew --prefix qt 2>/dev/null)

.PHONY: all core core-checkout gui install-gui rbitcoin clean-core clean-gui

all: rbitcoin core

# Shallow submodule checkout at the pin, widened to the buildable tree
# (the script-oracle sparse set covers test data only; a build needs all
# of src/ plus cmake/).
core-checkout:
	@test -e $(CORE_DIR)/.git || git submodule update --init $(CORE_DIR)
	@git -C $(CORE_DIR) cat-file -e $(CORE_PIN) 2>/dev/null \
		|| git -C $(CORE_DIR) fetch --depth 1 origin tag v32.1
	@git -C $(CORE_DIR) checkout -q $(CORE_PIN)
	@git -C $(CORE_DIR) sparse-checkout add src cmake 2>/dev/null \
		|| git -C $(CORE_DIR) sparse-checkout disable
	@test -f $(CORE_DIR)/src/script/interpreter.cpp \
		|| { echo "core-checkout: src/ missing"; exit 1; }

core: core-checkout
	cmake -S $(CORE_DIR) -B $(CORE_BUILD) -G Ninja \
		-DCMAKE_BUILD_TYPE=RelWithDebInfo \
		-DBUILD_GUI=OFF -DBUILD_TESTS=OFF -DBUILD_BENCH=OFF \
		-DENABLE_ZMQ=OFF -DWITH_BDB=OFF
	cmake --build $(CORE_BUILD) --parallel --target bitcoind bitcoin-cli
	@echo "core binaries: $(CORE_BUILD)/bin"

gui: core-checkout
	@test -n "$(QT_PREFIX)" || { echo "gui: Qt6 not found — brew install qt"; exit 1; }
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
	@echo "installed: $(CURDIR)/bin/bitcoin-qt"

rbitcoin:
	cargo build --manifest-path rbitcoin/Cargo.toml \
		-p rbitcoin-node -p rbitcoin-cli

clean-core:
	rm -rf $(CORE_BUILD)

clean-gui:
	rm -rf $(CORE_GUI_BUILD)
