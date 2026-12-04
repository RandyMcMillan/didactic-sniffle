package libp2p

import (
	"context"
	"errors"
	"log/slog"
	"strings"

	"github.com/ipfs/go-datastore"
	logging "github.com/ipfs/go-log/v2"
	pubsub "github.com/libp2p/go-libp2p-pubsub"
	"github.com/libp2p/go-libp2p/core/discovery"
	"github.com/libp2p/go-libp2p/core/host"
	"github.com/libp2p/go-libp2p/core/peer"
	"go.uber.org/fx"

	"github.com/ipfs/kubo/core/node/helpers"
	"github.com/ipfs/kubo/repo"
)

type pubsubParams struct {
	fx.In

	Repo      repo.Repo
	Host      host.Host
	Discovery discovery.Discovery
}

func FloodSub(pubsubOptions ...pubsub.Option) any {
	return func(mctx helpers.MetricsCtx, lc fx.Lifecycle, params pubsubParams) (service *pubsub.PubSub, err error) {
		return pubsub.NewFloodSub(
			helpers.LifecycleCtx(mctx, lc),
			params.Host,
			append(pubsubOptions,
				pubsub.WithDiscovery(params.Discovery),
				pubsub.WithDefaultValidator(newSeqnoValidator(params.Repo.Datastore())))...,
		)
	}
}

func GossipSub(pubsubOptions ...pubsub.Option) any {
	return func(mctx helpers.MetricsCtx, lc fx.Lifecycle, params pubsubParams) (service *pubsub.PubSub, err error) {
		return pubsub.NewGossipSub(
			helpers.LifecycleCtx(mctx, lc),
			params.Host,
			append(pubsubOptions,
				pubsub.WithDiscovery(params.Discovery),
				pubsub.WithFloodPublish(true), // flood own publications to all peers for reliable IPNS delivery
				pubsub.WithDefaultValidator(newSeqnoValidator(params.Repo.Datastore())))...,
		)
	}
}

func newSeqnoValidator(ds datastore.Datastore) pubsub.ValidatorEx {
	base := pubsub.NewBasicSeqnoValidator(&seqnoStore{ds: ds}, slog.New(logging.SlogHandler()).With("logger", "pubsub"))
	return func(ctx context.Context, src peer.ID, msg *pubsub.Message) pubsub.ValidationResult {
		// The persistent seqno high-water mark assumes publisher seqnos
		// are monotonic across process restarts, but go-libp2p-pubsub
		// assigns them from a per-process counter that resets to zero —
		// after any restart, every message from a known peer fails the
		// stored mark and is rejected ("validation ignored") until the
		// counter climbs past it, which stalls the gnostr-pool
		// share/hashrate quorum on every non---clean boot. This validator
		// exists for IPNS-over-pubsub (time-ordered seqnos) and the
		// flood-publish cycle guard; scope it to /ipns/ topics and leave
		// application topics to stock kubo semantics (signature policy
		// still applies globally).
		if !strings.HasPrefix(msg.GetTopic(), "/ipns/") {
			return pubsub.ValidationAccept
		}
		return base(ctx, src, msg)
	}
}

// SeqnoStorePrefix is the datastore prefix for pubsub seqno validator state.
const SeqnoStorePrefix = "/pubsub/seqno/"

// seqnoStore implements pubsub.PeerMetadataStore using the repo datastore.
// It stores the maximum seen sequence number per peer to prevent message
// cycles when network diameter exceeds the timecache span.
type seqnoStore struct {
	ds datastore.Datastore
}

var _ pubsub.PeerMetadataStore = (*seqnoStore)(nil)

// Get returns the stored seqno for a peer, or (nil, nil) if the peer is unknown.
// Returning (nil, nil) for unknown peers allows BasicSeqnoValidator to accept
// the first message from any peer.
func (s *seqnoStore) Get(ctx context.Context, p peer.ID) ([]byte, error) {
	key := datastore.NewKey(SeqnoStorePrefix + p.String())
	val, err := s.ds.Get(ctx, key)
	if errors.Is(err, datastore.ErrNotFound) {
		return nil, nil
	}
	return val, err
}

// Put stores the seqno for a peer.
func (s *seqnoStore) Put(ctx context.Context, p peer.ID, val []byte) error {
	key := datastore.NewKey(SeqnoStorePrefix + p.String())
	return s.ds.Put(ctx, key, val)
}
