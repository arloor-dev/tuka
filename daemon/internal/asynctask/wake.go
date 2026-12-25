package asynctask

import (
	"context"
	"slices"
	"time"
)

type Wake struct {
	Owner     Owner
	Origin    Origin
	UserEvent string
	Wakes     int
}

func (t *task) pending() bool {
	if !t.Background || t.Receipt == "" || t.Passive {
		return false
	}
	for _, n := range t.Notices {
		if !n.Ack && n.Delivery == "" {
			return true
		}
	}
	return false
}
func (m *Manager) Due() []Wake {
	m.lock("Due")
	defer m.mu.Unlock()
	if m.frozen {
		return nil
	}
	seen := map[Owner]bool{}
	var out []Wake
	if time.Now().After(m.nextPrune) {
		m.prune()
	}
	for id, t := range m.pending {
		if t.Wakes >= 4 || !t.pending() {
			delete(m.pending, id)
			continue
		}
		if len(out) >= 16 {
			break
		}
		if !seen[t.Owner] && time.Now().After(t.wakeAt) {
			out = append(out, Wake{t.Owner, t.Origin, t.UserEvent, t.Wakes})
			seen[t.Owner] = true
		}
	}
	return out
}
func (m *Manager) eligible(o Owner, event string, ids []string) bool {
	m.lock("eligible")
	defer m.mu.Unlock()
	for _, t := range m.pending {
		if t.Owner == o && t.UserEvent == event && t.pending() {
			for _, n := range t.Notices {
				if !n.Ack && n.Delivery == "" && slices.Contains(ids, n.ID) {
					return true
				}
			}
		}
	}
	return false
}
func (m *Manager) Claim(w Wake) bool {
	m.lock("Claim")
	defer m.mu.Unlock()
	if m.frozen {
		return false
	}
	found := false
	for _, t := range m.tasks {
		if t.Owner == w.Owner && t.UserEvent == w.UserEvent && t.Wakes == w.Wakes && t.Wakes < 4 && t.pending() && time.Now().After(t.wakeAt) {
			found = true
		}
	}
	if found {
		for _, t := range m.tasks {
			if t.Owner == w.Owner && t.UserEvent == w.UserEvent {
				t.Wakes = w.Wakes + 1
				t.wakeAt = time.Now().Add(time.Second)
			}
		}
	}
	return found
}
func (m *Manager) Passive(o Owner, event string) {
	m.lock("Passive")
	defer m.mu.Unlock()
	for _, t := range m.tasks {
		if t.Owner == o && (event == "" || t.UserEvent == event) {
			t.Passive = true
		}
	}
}
func (m *Manager) Archived(ctx context.Context, o Owner) bool {
	if m.db == nil {
		return false
	}
	var blocked bool
	err := m.db.QueryRowContext(ctx, `SELECT EXISTS(SELECT 1 FROM session_navigation WHERE app_name=? AND user_id=? AND id=? AND archived=1)`, o.App, o.User, o.Session).Scan(&blocked)
	return err != nil || blocked
}
