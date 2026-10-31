package main

/*
#include <stdlib.h>
#include <stdint.h>
*/
import "C"

import (
	"context"
	"fmt"
	"strings"
	"sync"
	"time"
	"unsafe"

	coreiface "github.com/ipfs/kubo/core/coreiface"
	"github.com/ipfs/kubo/core/coreiface/options"
)

// ---------------------------------------------------------------------------
// PubSub (GossipSub) API
//
// PubSub is only available on nodes whose repo config sets Pubsub.Enabled
// (see startNodeInternal). Subscriptions run a pump goroutine that forwards
// messages into a bounded queue; callers poll kubo_pubsub_next. The queue
// drops the oldest message on overflow so a slow consumer cannot block the
// pubsub router.
// ---------------------------------------------------------------------------

const pubsubQueueCap = 8192

type pubsubMessage struct {
	from string
	data []byte
	seq  []byte
}

type pubsubSubHandle struct {
	sub    coreiface.PubSubSubscription
	cancel context.CancelFunc
	msgs   chan pubsubMessage
	done   chan struct{}
}

var (
	pubsubMu   sync.Mutex
	pubsubSubs        = make(map[uint64]*pubsubSubHandle)
	pubsubNext uint64 = 1
)

//export kubo_pubsub_publish
func kubo_pubsub_publish(handle uint64, topic *C.char, data *C.uint8_t, length C.size_t) int64 {
	nodesMu.RLock()
	h, ok := nodes[handle]
	nodesMu.RUnlock()

	if !ok {
		setError(fmt.Errorf("invalid handle %d", handle))
		return -1
	}

	goData := C.GoBytes(unsafe.Pointer(data), C.int(length))
	if err := h.api.PubSub().Publish(h.ctx, C.GoString(topic), goData); err != nil {
		setError(fmt.Errorf("pubsub publish: %w", err))
		return -1
	}

	setError(nil)
	return 0
}

//export kubo_pubsub_subscribe
func kubo_pubsub_subscribe(handle uint64, topic *C.char) uint64 {
	nodesMu.RLock()
	h, ok := nodes[handle]
	nodesMu.RUnlock()

	if !ok {
		setError(fmt.Errorf("invalid handle %d", handle))
		return 0
	}

	sub, err := h.api.PubSub().Subscribe(h.ctx, C.GoString(topic))
	if err != nil {
		setError(fmt.Errorf("pubsub subscribe: %w", err))
		return 0
	}

	ctx, cancel := context.WithCancel(context.Background())
	sh := &pubsubSubHandle{
		sub:    sub,
		cancel: cancel,
		msgs:   make(chan pubsubMessage, pubsubQueueCap),
		done:   make(chan struct{}),
	}

	go func() {
		defer close(sh.done)
		for {
			msg, err := sh.sub.Next(ctx)
			if err != nil {
				return // cancelled or subscription closed
			}
			m := pubsubMessage{
				from: msg.From().String(),
				data: msg.Data(),
				seq:  msg.Seq(),
			}
			select {
			case sh.msgs <- m:
			default:
				// Queue full: drop the oldest message to make room.
				select {
				case <-sh.msgs:
				default:
				}
				select {
				case sh.msgs <- m:
				case <-ctx.Done():
					return
				}
			}
		}
	}()

	pubsubMu.Lock()
	handleID := pubsubNext
	pubsubNext++
	pubsubSubs[handleID] = sh
	pubsubMu.Unlock()

	setError(nil)
	return handleID
}

// kubo_pubsub_next waits up to timeoutMs for the next message on a
// subscription. Returns 1 when a message was delivered, 0 on timeout, -1 on
// error. On success *out/*outLen carry the payload (nil/0 for empty
// payloads) and *fromOut carries the sender peer ID.
//
//export kubo_pubsub_next
func kubo_pubsub_next(subHandle uint64, timeoutMs C.int64_t, out **C.uint8_t, outLen *C.size_t, fromOut **C.char) int64 {
	pubsubMu.Lock()
	sh, ok := pubsubSubs[subHandle]
	pubsubMu.Unlock()

	if !ok {
		setError(fmt.Errorf("invalid subscription handle %d", subHandle))
		return -1
	}

	var timer <-chan time.Time
	if timeoutMs >= 0 {
		t := time.NewTimer(time.Duration(timeoutMs) * time.Millisecond)
		defer t.Stop()
		timer = t.C
	}

	select {
	case m := <-sh.msgs:
		if len(m.data) == 0 {
			*out = nil
			*outLen = 0
		} else {
			cBuf := C.malloc(C.size_t(len(m.data)))
			copy((*[1 << 30]byte)(cBuf)[:len(m.data):len(m.data)], m.data)
			*out = (*C.uint8_t)(cBuf)
			*outLen = C.size_t(len(m.data))
		}
		if fromOut != nil {
			*fromOut = C.CString(m.from)
		}
		setError(nil)
		return 1
	case <-timer:
		setError(nil)
		return 0
	case <-sh.done:
		setError(fmt.Errorf("subscription closed"))
		return -1
	}
}

//export kubo_pubsub_unsubscribe
func kubo_pubsub_unsubscribe(subHandle uint64) int64 {
	pubsubMu.Lock()
	sh, ok := pubsubSubs[subHandle]
	if ok {
		delete(pubsubSubs, subHandle)
	}
	pubsubMu.Unlock()

	if !ok {
		setError(fmt.Errorf("invalid subscription handle %d", subHandle))
		return -1
	}

	sh.cancel()
	sh.sub.Close()
	<-sh.done

	setError(nil)
	return 0
}

//export kubo_pubsub_peers
func kubo_pubsub_peers(handle uint64, topic *C.char) *C.char {
	nodesMu.RLock()
	h, ok := nodes[handle]
	nodesMu.RUnlock()

	if !ok {
		setError(fmt.Errorf("invalid handle %d", handle))
		return nil
	}

	peers, err := h.api.PubSub().Peers(h.ctx, options.PubSub.Topic(C.GoString(topic)))
	if err != nil {
		setError(fmt.Errorf("pubsub peers: %w", err))
		return nil
	}

	var parts []string
	for _, p := range peers {
		parts = append(parts, p.String())
	}

	setError(nil)
	return C.CString(strings.Join(parts, "\n"))
}

//export kubo_pubsub_ls
func kubo_pubsub_ls(handle uint64) *C.char {
	nodesMu.RLock()
	h, ok := nodes[handle]
	nodesMu.RUnlock()

	if !ok {
		setError(fmt.Errorf("invalid handle %d", handle))
		return nil
	}

	topics, err := h.api.PubSub().Ls(h.ctx)
	if err != nil {
		setError(fmt.Errorf("pubsub ls: %w", err))
		return nil
	}

	setError(nil)
	return C.CString(strings.Join(topics, "\n"))
}
