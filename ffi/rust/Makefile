# ffi/rust/Makefile — build helpers for the gnostr-pool demo stack.
#
# core:     build bitcoind + bitcoin-cli from the pinned Bitcoin Core
#           submodule (rbitcoin/third_party/bitcoin @ v32.1) — the wallet
#           sidecar for fill_mempool/--tx-spam and the script-oracle corpus.
# rbitcoin: build the in-tree chain node (rbitcoin-node + rbitcoin-cli).
#
# Binaries land in:
#   Core:     rbitcoin/third_party/bitcoin/build/bin/
#   rbitcoin: the shared cargo target dir (cargo metadata decides).

CORE_DIR   := rbitcoin/third_party/bitcoin
CORE_BUILD := $(CORE_DIR)/build
# script-oracle pin (v32.1); keep in sync with
# rbitcoin/scripts/core-functional/init-submodule.sh
CORE_PIN   := f0de87f040621468b956f01f526a43a010310501

.PHONY: all core core-checkout rbitcoin clean-core

all: rbitcoin core

# Shallow submodule checkout at the pin, widened to the buildable tree
# (the script-oracle sparse set covers test data only; a build needs all
# of src/ plus cmake/).
core-checkout:
	@test -e $(CORE_DIR)/.git || git submodule update --init $(CORE_DIR)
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

rbitcoin:
	cargo build --manifest-path rbitcoin/Cargo.toml \
		-p rbitcoin-node -p rbitcoin-cli

clean-core:
	rm -rf $(CORE_BUILD)
