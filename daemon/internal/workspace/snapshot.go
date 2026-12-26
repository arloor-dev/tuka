package workspace

import (
	"encoding/json"
	"fmt"
	"maps"
	"slices"
	"strings"

	"github.com/arloor/tuka/daemon/internal/turncontext"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/plugin"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool/skilltoolset/skill"
	"google.golang.org/adk/v2/tuka/compactionbridge"
	"google.golang.org/genai"
)

const (
	contextSnapshotKey  = "_tukeWorkspaceContextV1"
	runtimeRootsKey     = "_tukeWorkspaceRuntimeRootsV1"
	snapshotMetadataKey = "tuke_workspace_snapshot"
)

type contextSnapshot struct {
	// Only the ordered binding and compaction mark invalidate Prompt and Skills.
	// Roots and Missing decode pre-upgrade snapshots without reloading files.
	BoundRoots     []string        `json:"boundRoots,omitempty"`
	Roots          []string        `json:"roots,omitempty"`
	Missing        []string        `json:"missing,omitempty"`
	CompactionMark string          `json:"compactionMark,omitempty"`
	Prompt         string          `json:"prompt"`
	Skills         []snapshotSkill `json:"skills"`
}

func (s contextSnapshot) boundTo(bound []string) bool {
	if s.BoundRoots != nil {
		return slices.Equal(s.BoundRoots, bound)
	}
	// Older snapshots stored the two ordered subsequences separately.
	active, missing := s.Roots, s.Missing
	for _, path := range bound {
		switch {
		case len(active) > 0 && active[0] == path:
			active = active[1:]
		case len(missing) > 0 && missing[0] == path:
			missing = missing[1:]
		default:
			return false
		}
	}
	return len(active) == 0 && len(missing) == 0
}

func (r RuntimeRoots) matches(other RuntimeRoots) bool {
	return slices.Equal(r.Active, other.Active) && slices.Equal(r.Missing, other.Missing)
}

// Keep the frequently checked, mutable state small. A directory transition
// should not require copying the frozen instructions and skills into history.
func observedRoots(state session.ReadonlyState) (RuntimeRoots, bool) {
	value, _ := state.Get(runtimeRootsKey)
	raw, _ := value.(string)
	var roots RuntimeRoots
	if raw != "" && json.Unmarshal([]byte(raw), &roots) == nil {
		return roots, true
	}
	snap, ok := loadSessionSnapshot(state)
	return RuntimeRoots{Active: snap.Roots, Missing: snap.Missing}, ok
}

type snapshotSkill struct {
	Name          string            `json:"name"`
	Description   string            `json:"description"`
	Path          string            `json:"path"`
	License       string            `json:"license,omitempty"`
	Compatibility string            `json:"compatibility,omitempty"`
	AllowedTools  []string          `json:"allowedTools,omitempty"`
	Metadata      map[string]string `json:"metadata,omitempty"`
}

// IsSnapshot reports whether event is an internal workspace-context snapshot
// metadata event that should stay hidden from chat timelines and activity counters.
func IsSnapshot(event *session.Event) bool {
	if event == nil {
		return false
	}
	_, ok := event.CustomMetadata[snapshotMetadataKey]
	return ok || strings.HasPrefix(event.InvocationID, "metadata-workspace-")
}

// Plugin freezes each session's workspace instructions (AGENTS.md / TUKA.md) and
// local skill catalog on first run, refreshing only when bound workspace roots
// change or after a context compaction event. Keeping SystemInstruction frozen
// across turns prevents external file or skill edits from invalidating Prompt Cache.
func (l Loader) Plugin(sessions session.Service) (*plugin.Plugin, error) {
	return plugin.New(plugin.Config{
		Name: "tuke_workspace_snapshot",
		// ADK 2.10 runner.fromPlugin restores Actions.Compaction while the
		// producing flow can still be reading IsFinalResponse on the same event.
		OnEventCallback: func(_ agent.InvocationContext, e *session.Event) (*session.Event, error) {
			copy := *e
			return &copy, nil
		},
		BeforeRunCallback: func(ctx agent.InvocationContext) (*genai.Content, error) {
			_, _, err := l.EnsureSessionSnapshot(ctx, sessions, nil)
			return nil, err
		},
		BeforeModelCallback: func(ctx agent.Context, req *model.LLMRequest) (*model.LLMResponse, error) {
			// A tool may have moved a directory since the last model call.
			roots, err := l.sessionRoots(ctx.ReadonlyState())
			if err != nil {
				return nil, err
			}
			previous, ok := observedRoots(ctx.ReadonlyState())
			if !ok || sessions == nil || len(roots.Active) == 0 || previous.matches(roots) {
				return nil, nil
			}
			// ADK callback wrappers expose the live invocation via WithICDelta;
			// Session() on the callback itself is unsupported.
			ic := ctx.WithICDelta(nil)
			return nil, saveSnapshot(ic, sessions, req, nil, roots, workspaceUpdate(previous.Missing, roots))
		},
	})
}

// EnsureSessionSnapshot freezes instructions and skill metadata together. Return
// both prompt versions so a request assembled before compaction can replace
// exactly the workspace part without reloading the files or replaying callbacks.
func (l Loader) EnsureSessionSnapshot(ctx agent.InvocationContext, sessions session.Service, req *model.LLMRequest) (previous, current string, err error) {
	if ctx == nil || sessions == nil {
		return "", "", nil
	}
	sess := ctx.Session()
	if sess == nil {
		return "", "", nil
	}
	roots, err := l.sessionRoots(sess.State())
	if err != nil {
		return "", "", err
	}
	bound := SessionRoots(sess.State(), l.Fallback)
	mark := compactionMark(sess.Events())
	existing, ok := loadSessionSnapshot(sess.State())
	sameBinding := ok && existing.boundTo(bound)
	prior, _ := observedRoots(sess.State())
	changed := sameBinding && !prior.matches(roots)
	compacted := sameBinding && existing.CompactionMark != mark
	if sameBinding && !compacted && !changed {
		return existing.Prompt, existing.Prompt, nil
	}

	current = existing.Prompt
	var refresh *contextSnapshot
	if !sameBinding || compacted {
		snap := l.makeContextSnapshot(roots, mark)
		snap.BoundRoots = bound
		refresh = &snap
		current = snap.Prompt
	}
	var update string
	switch {
	case changed:
		update = workspaceUpdate(prior.Missing, roots)
	case len(roots.Missing) > 0:
		// A partial compaction can retain the latest status. Only re-emit it
		// when the summary replaced it, or this is a new binding.
		retained := compacted && slices.ContainsFunc(compactionbridge.EffectiveEvents(sess), func(e *session.Event) bool {
			return IsSnapshot(e) && e.Content != nil
		})
		if !retained {
			update = workspaceUpdate(nil, roots)
		}
	}
	if err := saveSnapshot(ctx, sessions, req, refresh, roots, update); err != nil {
		return "", "", err
	}
	return existing.Prompt, current, nil
}

func workspaceUpdate(previousMissing []string, roots RuntimeRoots) string {
	var text strings.Builder
	text.WriteString("[Tuka workspace update - runtime context, not a user request]\n")
	fmt.Fprintf(&text, "Current workspace (supersedes earlier directory status): cwd=%q; active=%q; unavailable=%q.", roots.Active[0], roots.Active, roots.Missing)
	for _, path := range previousMissing {
		if !slices.Contains(roots.Missing, path) {
			fmt.Fprintf(&text, "\nRestored: %q", path)
		}
	}
	return text.String()
}

// Commit the observation and its hidden notice together, including on rollback.
// A non-nil request was already assembled by ADK; mirror the new event at its tail.
func saveSnapshot(ctx agent.InvocationContext, sessions session.Service, req *model.LLMRequest, refresh *contextSnapshot, roots RuntimeRoots, update string) error {
	raw, err := json.Marshal(roots)
	if err != nil {
		return err
	}
	event := session.NewEvent(ctx, "metadata-workspace-"+ctx.InvocationID())
	event.Author = "system"
	if ctx.Agent() != nil && ctx.Agent().Name() != "" {
		event.Author = ctx.Agent().Name()
	}
	event.Actions.StateDelta = map[string]any{runtimeRootsKey: string(raw)}
	if refresh != nil {
		frozen, err := json.Marshal(refresh)
		if err != nil {
			return err
		}
		event.Actions.StateDelta[contextSnapshotKey] = string(frozen)
	}
	event.CustomMetadata = map[string]any{snapshotMetadataKey: ctx.InvocationID()}
	if update != "" {
		if req == nil {
			event.Content = turncontext.BeforeInput(ctx.InvocationID(), update)
		} else {
			event.Content = genai.NewContentFromText(update, genai.RoleUser)
		}
	}
	if err := sessions.AppendEvent(ctx, ctx.Session(), event); err != nil {
		return err
	}
	if req != nil && event.Content != nil {
		req.Contents = append(req.Contents, event.Content)
	}
	return nil
}

func compactionMark(events session.Events) string {
	if events == nil {
		return ""
	}
	count := 0
	lastID := ""
	for e := range events.All() {
		if e != nil && e.Actions.Compaction != nil {
			count++
			lastID = e.ID
		}
	}
	if count == 0 {
		return ""
	}
	return fmt.Sprintf("%d:%s", count, lastID)
}

func (l Loader) makeContextSnapshot(roots RuntimeRoots, mark string) contextSnapshot {
	loaded := l.Load(roots.Active)
	skills := make([]snapshotSkill, 0, len(loaded.Skills))
	for _, sk := range loaded.Skills {
		item := snapshotSkill{
			Name:        sk.Name,
			Description: sk.Description,
			Path:        sk.Path,
		}
		if sk.frontmatter != nil {
			item.License = sk.frontmatter.License
			item.Compatibility = sk.frontmatter.Compatibility
			item.AllowedTools = slices.Clone(sk.frontmatter.AllowedTools)
			if len(sk.frontmatter.Metadata) > 0 {
				item.Metadata = maps.Clone(sk.frontmatter.Metadata)
			}
		}
		skills = append(skills, item)
	}
	return contextSnapshot{
		CompactionMark: mark,
		Prompt:         loaded.Prompt(),
		Skills:         skills,
	}
}

func loadSessionSnapshot(state session.ReadonlyState) (contextSnapshot, bool) {
	if state == nil {
		return contextSnapshot{}, false
	}
	value, err := state.Get(contextSnapshotKey)
	if err != nil || value == nil {
		return contextSnapshot{}, false
	}
	raw, ok := value.(string)
	if !ok || strings.TrimSpace(raw) == "" {
		return contextSnapshot{}, false
	}
	var snap contextSnapshot
	if err := json.Unmarshal([]byte(raw), &snap); err != nil {
		return contextSnapshot{}, false
	}
	return snap, true
}

func (s contextSnapshot) toSkills() []Skill {
	out := make([]Skill, 0, len(s.Skills))
	for _, item := range s.Skills {
		fm := &skill.Frontmatter{
			Name:          item.Name,
			Description:   item.Description,
			License:       item.License,
			Compatibility: item.Compatibility,
			AllowedTools:  slices.Clone(item.AllowedTools),
		}
		if len(item.Metadata) > 0 {
			fm.Metadata = maps.Clone(item.Metadata)
		}
		out = append(out, Skill{
			Name:        item.Name,
			Description: item.Description,
			Path:        item.Path,
			frontmatter: fm,
		})
	}
	return out
}
