package usermemory

import (
	"sort"
	"time"
)

const stateRetention = 30 * 24 * time.Hour

func (s *userState) initMaps() {
	if s.Jobs == nil {
		s.Jobs = make(map[string]job)
	}
	if s.Completed == nil {
		s.Completed = make(map[string]bool)
	}
	if s.CompletedAt == nil {
		s.CompletedAt = make(map[string]time.Time)
	}
	if s.Deleted == nil {
		s.Deleted = make(map[string]time.Time)
	}
	if s.ManualWrites == nil {
		s.ManualWrites = make(map[string]time.Time)
	}
	if s.DeletedSessions == nil {
		s.DeletedSessions = make(map[string]bool)
	}
	if s.DeletedSessionAt == nil {
		s.DeletedSessionAt = make(map[string]time.Time)
	}
}

func (s *userState) complete(id string, now time.Time) {
	delete(s.Jobs, id)
	s.Completed[id] = true
	s.CompletedAt[id] = now
}

func pruneState(s *userState, now time.Time) bool {
	cutoff := now.Add(-stateRetention)
	changed := false
	for id := range s.Completed {
		if s.CompletedAt[id].IsZero() {
			s.CompletedAt[id] = now
			changed = true
		}
	}
	for id := range s.DeletedSessions {
		if s.DeletedSessionAt[id].IsZero() {
			s.DeletedSessionAt[id] = now
			changed = true
		}
	}
	for _, id := range pruneTimes(s.CompletedAt, cutoff, 2048, func(id string, _ time.Time) bool {
		_, queued := s.Jobs[id]
		return !queued
	}) {
		delete(s.Completed, id)
		changed = true
	}
	oldest := now
	for _, j := range s.Jobs {
		if j.CreatedAt.Before(oldest) {
			oldest = j.CreatedAt
		}
	}
	canPruneBarrier := func(_ string, at time.Time) bool { return len(s.Jobs) == 0 || oldest.After(at) }
	for _, id := range pruneTimes(s.DeletedSessionAt, cutoff, 1024, canPruneBarrier) {
		delete(s.DeletedSessions, id)
		changed = true
	}
	changed = len(pruneTimes(s.Deleted, cutoff, 1024, canPruneBarrier)) > 0 || changed
	changed = len(pruneTimes(s.ManualWrites, cutoff, 1024, canPruneBarrier)) > 0 || changed

	recent := s.RecentDeleted[:0]
	for _, n := range s.RecentDeleted {
		if !n.DeletedAt.Before(cutoff) {
			recent = append(recent, n)
		}
	}
	if len(recent) > 64 {
		recent = recent[len(recent)-64:]
	}
	if len(recent) != len(s.RecentDeleted) {
		s.RecentDeleted = recent
		changed = true
	}
	if len(s.FailedJobs) > 64 {
		s.FailedJobs = s.FailedJobs[len(s.FailedJobs)-64:]
		changed = true
	}
	return changed
}

func pruneTimes(times map[string]time.Time, cutoff time.Time, limit int, eligible func(string, time.Time) bool) []string {
	var removed []string
	for id, at := range times {
		if at.Before(cutoff) && eligible(id, at) {
			delete(times, id)
			removed = append(removed, id)
		}
	}
	if len(times) <= limit {
		return removed
	}
	var candidates []string
	for id, at := range times {
		if eligible(id, at) {
			candidates = append(candidates, id)
		}
	}
	sort.Slice(candidates, func(i, j int) bool {
		a, b := times[candidates[i]], times[candidates[j]]
		if a.Equal(b) {
			return candidates[i] < candidates[j]
		}
		return a.Before(b)
	})
	for _, id := range candidates[:min(len(candidates), len(times)-limit)] {
		delete(times, id)
		removed = append(removed, id)
	}
	return removed
}
