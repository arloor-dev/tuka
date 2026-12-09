package usermemory

import (
	"strings"
	"time"

	"github.com/google/uuid"
)

func missingFullTexts(changes []proposal, catalog map[string]Note, fullPaths map[string]bool) (map[string]bool, error) {
	missing := map[string]bool{}
	for _, c := range changes {
		if !notePath(c.Path) {
			return nil, &extractionError{"invalid_path", ErrPath}
		}
		if _, exists := catalog[c.Path]; exists && c.Expected != "" && !fullPaths[c.Path] {
			missing[c.Path] = true
		}
		for _, src := range c.MergeFrom {
			if !notePath(src.Path) || src.Path == c.Path {
				return nil, &extractionError{"invalid_path", ErrPath}
			}
			if _, exists := catalog[src.Path]; exists && src.Expected != "" && !fullPaths[src.Path] {
				missing[src.Path] = true
			}
		}
	}
	if len(missing) > 10 {
		return nil, &extractionError{"missing_full_text", ErrConflict}
	}
	return missing, nil
}

func evidenceError(change proposal, sources map[Source]time.Time, state userState) *extractionError {
	if len(change.Sources) == 0 {
		return &extractionError{"invalid_schema", ErrInvalid}
	}
	// Check every citation for authenticity even if another citation is stale.
	for _, source := range change.Sources {
		if _, ok := sources[source]; !ok || state.DeletedSessions[source.SessionID] {
			return &extractionError{"revision_conflict", ErrConflict}
		}
	}
	barrier := maxTime(state.ManualBarrier, state.ManualWrites[change.Path], state.Deleted[change.Path])
	for _, src := range change.MergeFrom {
		barrier = maxTime(barrier, state.ManualWrites[src.Path], state.Deleted[src.Path])
	}
	if len(state.RecentDeleted) != 0 {
		n, err := parseNote(change.Path, change.Content)
		if err == nil {
			for _, deleted := range state.RecentDeleted {
				if strings.EqualFold(strings.TrimSpace(n.Name), strings.TrimSpace(deleted.Name)) ||
					strings.EqualFold(strings.TrimSpace(n.Summary), strings.TrimSpace(deleted.Summary)) {
					barrier = maxTime(barrier, deleted.DeletedAt)
				}
			}
		}
	}
	for _, source := range change.Sources {
		if !sources[source].After(barrier) {
			return &extractionError{"stale_source", ErrConflict}
		}
	}
	return nil
}

func maxTime(times ...time.Time) time.Time {
	var latest time.Time
	for _, t := range times {
		if t.After(latest) {
			latest = t
		}
	}
	return latest
}

func filterStaleProposals(changes []proposal, sources map[Source]time.Time, state userState) ([]proposal, int) {
	kept := make([]proposal, 0, len(changes))
	for _, c := range changes {
		if err := evidenceError(c, sources, state); err != nil && err.reason == "stale_source" {
			continue
		}
		kept = append(kept, c)
	}
	return kept, len(changes) - len(kept)
}

func validateProposals(notes []Note, changes []proposal, sources map[Source]time.Time, state userState) (map[string]*string, error) {
	files := map[string]*string{}
	count := len(notes)
	for _, change := range changes {
		if !notePath(change.Path) {
			return nil, &extractionError{"invalid_path", ErrPath}
		}
		if _, ok := files[change.Path]; ok {
			return nil, &extractionError{"revision_conflict", ErrConflict}
		}
		if err := evidenceError(change, sources, state); err != nil {
			return nil, err
		}
		if err := checkRevision(notes, change.Path, change.Expected); err != nil {
			return nil, &extractionError{"revision_conflict", err}
		}
		n, err := parseNote(change.Path, change.Content)
		if err != nil {
			return nil, &extractionError{"invalid_note", err}
		}
		n.Revision = uuid.NewString()
		n.UpdatedAt = time.Now().UTC()
		n.Sources = change.Sources
		content := n.markdown()
		if len(content) > MaxFileBytes {
			return nil, &extractionError{"invalid_note", ErrLimit}
		}
		files[change.Path] = &content
		if change.Expected == "" {
			count++
		}
		for _, src := range change.MergeFrom {
			if !notePath(src.Path) || src.Path == change.Path {
				return nil, &extractionError{"invalid_path", ErrPath}
			}
			if _, ok := files[src.Path]; ok || src.Expected == "" {
				return nil, &extractionError{"revision_conflict", ErrConflict}
			}
			if err := checkRevision(notes, src.Path, src.Expected); err != nil {
				return nil, &extractionError{"revision_conflict", err}
			}
			files[src.Path] = nil
			count--
		}
	}
	if count > MaxFiles {
		return nil, &extractionError{"file_quota", ErrLimit}
	}
	return files, nil
}
