package harness

import (
	"context"
	"sync"
	"sync/atomic"
	"time"

	"github.com/arloor/tuka/daemon/internal/channels/feishu"
	tukaruntime "github.com/arloor/tuka/daemon/internal/runtime"
)

// Exactly one supervisor owns Start/Stop. Settings writes only publish the
// desired connection; they never wait for the SDK while holding the store lock.
type feishuManager struct {
	cfg     feishu.Config
	live    *atomic.Pointer[generation]
	observe tukaruntime.ChannelRunObserver
	mu      sync.Mutex
	wake    chan struct{}
	cancel  context.CancelFunc
	done    chan struct{}
	closed  bool
}

func (m *feishuManager) prepare(old, next *generation) error {
	c := next.channel
	if c.AppID == "" || c.AppSecret == "" || len(next.Models) == 0 {
		next.feishu = nil
		return nil
	}
	if old != nil && old.feishu != nil && old.channel.AppID == c.AppID && old.channel.AppSecret == c.AppSecret {
		next.feishu = old.feishu
		return nil
	}
	cfg := m.cfg
	cfg.AppID, cfg.AppSecret = c.AppID, c.AppSecret
	cfg.DefaultModel, cfg.Runtimes = next.DefaultModel, next.feishuModels
	cfg.ObserveRun = m.observe
	var bot *feishu.Plugin
	cfg.LiveAccess = func() (bool, bool, []string) {
		current := m.live.Load()
		return current.feishu == bot, current.channel.AllowUnboundDM, current.channel.AllowedGroupChatIDs
	}
	cfg.OnStatus = func(state, msg string) {
		if m.live.Load().feishu == bot {
			m.cfg.OnStatus(state, msg)
		}
	}
	var err error
	bot, err = feishu.New(cfg)
	next.feishu = bot
	return err
}

func (m *feishuManager) status() (string, string) {
	if bot := m.live.Load().feishu; bot != nil {
		return bot.Status()
	}
	return "disabled", ""
}

func (m *feishuManager) changed() {
	m.mu.Lock()
	defer m.mu.Unlock()
	select {
	case m.wake <- struct{}{}:
	default:
	}
}

func (m *feishuManager) start(parent context.Context) {
	m.mu.Lock()
	defer m.mu.Unlock()
	if m.closed || m.cancel != nil {
		return
	}
	ctx, cancel := context.WithCancel(parent)
	m.cancel = cancel
	m.wake = make(chan struct{}, 1)
	m.done = make(chan struct{})
	go m.run(ctx)
}

func (m *feishuManager) run(ctx context.Context) {
	defer close(m.done)
	var running *feishu.Plugin
	var cancel context.CancelFunc
	var stopped chan struct{}
	for {
		desired := m.live.Load().feishu
		if running != nil && (running != desired || ctx.Err() != nil) {
			cancel()
			stop, finish := context.WithTimeout(context.Background(), 5*time.Second)
			if err := running.Stop(stop); err != nil {
				m.cfg.Logger.Warn("stop Feishu bot", "error", err)
			}
			select {
			case <-stopped:
			case <-stop.Done():
				m.cfg.Logger.Warn("timed out waiting for Feishu bot")
			}
			finish()
			running = nil
			if m.live.Load().feishu == nil && m.cfg.OnStatus != nil {
				m.cfg.OnStatus("disabled", "")
			}
			continue
		}
		if ctx.Err() != nil {
			return
		}
		if running != desired {
			running = desired
			runCtx, stop := context.WithCancel(ctx)
			cancel = stop
			stopped = make(chan struct{})
			go func(bot *feishu.Plugin, done chan struct{}) {
				defer close(done)
				if runCtx.Err() != nil {
					return
				}
				if err := bot.Start(runCtx); err != nil && runCtx.Err() == nil {
					m.cfg.Logger.Warn("Feishu connection stopped", "error", err)
				}
			}(running, stopped)
		}
		select {
		case <-ctx.Done():
		case <-m.wake:
		}
	}
}

func (m *feishuManager) close(ctx context.Context) {
	m.mu.Lock()
	m.closed = true
	cancel, done := m.cancel, m.done
	m.mu.Unlock()
	if cancel != nil {
		cancel()
		select {
		case <-ctx.Done():
		case <-done:
		}
	}
}
