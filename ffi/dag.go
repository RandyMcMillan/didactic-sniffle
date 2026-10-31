package main

/*
#include <stdlib.h>
#include <stdint.h>
*/
import "C"

import (
	"bytes"
	"fmt"
	"io"
	"strings"
	"unsafe"

	"github.com/ipfs/boxo/path"
	"github.com/ipfs/go-cid"
	coreiface "github.com/ipfs/kubo/core/coreiface"
	"github.com/ipfs/kubo/core/coreiface/options"
)

// ---------------------------------------------------------------------------
// DAG / pinning API for content-addressed pool data
//
// dag_put stores raw codec-tagged blocks (e.g. dag-cbor) so CIDs commit to
// the codec — this is what the pool's share and template DAGs are built
// from. dag_get fetches the raw block bytes back (verified against the CID
// by Bitswap on retrieval).
// ---------------------------------------------------------------------------

// parseCIDOrPath accepts a bare CID string or an /ipfs/... path.
func parseCIDOrPath(cidStr string) (path.Path, error) {
	if strings.HasPrefix(cidStr, "/ipfs/") || strings.HasPrefix(cidStr, "/ipns/") {
		return path.NewPath(cidStr)
	}
	c, err := cid.Decode(cidStr)
	if err != nil {
		return nil, err
	}
	return path.FromCid(c), nil
}

// kubo_dag_put stores data as a block with the given multicodec name
// ("dag-cbor", "dag-json", "raw", ...) and returns its CID. When pin != 0
// the block is pinned so GC cannot reclaim it.
//
//export kubo_dag_put
func kubo_dag_put(handle uint64, codec *C.char, data *C.uint8_t, length C.size_t, pin C.uint8_t) *C.char {
	nodesMu.RLock()
	h, ok := nodes[handle]
	nodesMu.RUnlock()

	if !ok {
		setError(fmt.Errorf("invalid handle %d", handle))
		return nil
	}

	codecName := C.GoString(codec)
	if codecName == "" {
		codecName = "dag-cbor"
	}

	goData := C.GoBytes(unsafe.Pointer(data), C.int(length))
	stat, err := h.api.Block().Put(h.ctx, bytes.NewReader(goData),
		options.Block.CidCodec(codecName),
		options.Block.Pin(pin != 0),
	)
	if err != nil {
		setError(fmt.Errorf("dag put: %w", err))
		return nil
	}

	setError(nil)
	return C.CString(stat.Path().RootCid().String())
}

//export kubo_dag_get
func kubo_dag_get(handle uint64, cidStr *C.char, out **C.uint8_t, outLen *C.size_t) int64 {
	nodesMu.RLock()
	h, ok := nodes[handle]
	nodesMu.RUnlock()

	if !ok {
		setError(fmt.Errorf("invalid handle %d", handle))
		return -1
	}

	p, err := parseCIDOrPath(C.GoString(cidStr))
	if err != nil {
		setError(fmt.Errorf("parse path: %w", err))
		return -1
	}

	reader, err := h.api.Block().Get(h.ctx, p)
	if err != nil {
		setError(fmt.Errorf("dag get: %w", err))
		return -1
	}

	buf, err := io.ReadAll(reader)
	if err != nil {
		setError(fmt.Errorf("read block: %w", err))
		return -1
	}

	if len(buf) == 0 {
		*out = nil
		*outLen = 0
		return 0
	}

	cBuf := C.malloc(C.size_t(len(buf)))
	copy((*[1 << 30]byte)(cBuf)[:len(buf):len(buf)], buf)
	*out = (*C.uint8_t)(cBuf)
	*outLen = C.size_t(len(buf))

	setError(nil)
	return 0
}

//export kubo_pin_add
func kubo_pin_add(handle uint64, cidStr *C.char) int64 {
	nodesMu.RLock()
	h, ok := nodes[handle]
	nodesMu.RUnlock()

	if !ok {
		setError(fmt.Errorf("invalid handle %d", handle))
		return -1
	}

	p, err := parseCIDOrPath(C.GoString(cidStr))
	if err != nil {
		setError(fmt.Errorf("parse path: %w", err))
		return -1
	}

	if err := h.api.Pin().Add(h.ctx, p); err != nil {
		setError(fmt.Errorf("pin add: %w", err))
		return -1
	}

	setError(nil)
	return 0
}

//export kubo_pin_rm
func kubo_pin_rm(handle uint64, cidStr *C.char) int64 {
	nodesMu.RLock()
	h, ok := nodes[handle]
	nodesMu.RUnlock()

	if !ok {
		setError(fmt.Errorf("invalid handle %d", handle))
		return -1
	}

	p, err := parseCIDOrPath(C.GoString(cidStr))
	if err != nil {
		setError(fmt.Errorf("parse path: %w", err))
		return -1
	}

	if err := h.api.Pin().Rm(h.ctx, p); err != nil {
		setError(fmt.Errorf("pin rm: %w", err))
		return -1
	}

	setError(nil)
	return 0
}

// kubo_pin_ls lists pinned root CIDs, one per line.
//
//export kubo_pin_ls
func kubo_pin_ls(handle uint64) *C.char {
	nodesMu.RLock()
	h, ok := nodes[handle]
	nodesMu.RUnlock()

	if !ok {
		setError(fmt.Errorf("invalid handle %d", handle))
		return nil
	}

	pinCh := make(chan coreiface.Pin)
	// Ls takes ownership of the channel and closes it when done.
	go func() {
		_ = h.api.Pin().Ls(h.ctx, pinCh)
	}()

	var parts []string
	for pin := range pinCh {
		parts = append(parts, pin.Path().RootCid().String())
	}

	setError(nil)
	return C.CString(strings.Join(parts, "\n"))
}
