package work

import (
	"encoding/json"
	"errors"
	"fmt"
	"maps"
	"path/filepath"
	"strconv"
	"strings"

	"github.com/google/uuid"
	"google.golang.org/adk/v2/session"
)

// Keep one immutable reference per event, so ADK rollback also rewinds the catalog.
const (
	versionKey     = "workArtifactVersionV1"
	legacyStateKey = "activeWorkV1"
)

type entry struct {
	version
	legacyEvent string
	legacyCall  string
}

type catalog []entry

func (c catalog) find(id string, rev int) *entry {
	for i := len(c) - 1; i >= 0; i-- {
		if c[i].ID == id && (rev == 0 || c[i].Revision == rev) {
			return &c[i]
		}
	}
	return nil
}

func (c catalog) latest() *entry {
	if len(c) == 0 {
		return nil
	}
	return &c[len(c)-1]
}

func (c catalog) page(offset int) string {
	seen := map[string]bool{}
	var lines []string
	for i := len(c) - 1; i >= 0; i-- {
		e := c[i]
		if seen[e.ID] {
			continue
		}
		seen[e.ID] = true
		if len(seen) <= offset {
			continue
		}
		if len(lines) == 8 {
			lines = append(lines, fmt.Sprintf("更多：read_artifact(page=%d)", offset/8+2))
			break
		}
		lines = append(lines, fmt.Sprintf("%s v%d %.70q", e.ID, e.Revision, e.Title))
	}
	return strings.Join(lines, "\n")
}

type legacySnapshot struct {
	ID      string    `json:"work_id"`
	Plan    *Document `json:"plan,omitempty"`
	PlanRev int       `json:"plan_revision,omitempty"`
}

type legacyReceipt struct {
	WorkID   string `json:"work_id"`
	Revision int    `json:"revision"`
}

// migrate reconstructs file-backed references for historical pre-versionKey
// SQLite events without restoring any legacy approval or ticket state.
func (f Files) migrate(sid string, ev *session.Event, call string, raw map[string]any, d Document) (entry, bool) {
	if ev == nil || ev.ID == "" {
		return entry{}, false
	}
	b, err := json.Marshal(raw)
	if err != nil {
		return entry{}, false
	}
	var r legacyReceipt
	var s legacySnapshot
	state, _ := ev.Actions.StateDelta[legacyStateKey].(string)
	if json.Unmarshal(b, &r) != nil || r.WorkID == "" || r.Revision < 1 || json.Unmarshal([]byte(state), &s) != nil || s.ID != r.WorkID {
		return entry{}, false
	}
	kind := strings.TrimSpace(d.Type)
	if kind == "" {
		kind = "implementation_plan"
	}
	if kind != "implementation_plan" || s.PlanRev != r.Revision || s.Plan == nil {
		return entry{}, false
	}
	d.Type = kind
	if s.Plan.Title != d.Title || s.Plan.Content != d.Content || d.Content == "" || len(d.Content) > 65536 || len(d.Title) > 512 {
		return entry{}, false
	}
	id := uuid.NewSHA1(uuid.NameSpaceOID, []byte(sid+"\x00"+s.ID+"\x00"+d.Type))
	key := uuid.NewSHA1(id, []byte(ev.ID+"\x00"+call))
	root, err := f.open(id.String(), true)
	if err != nil {
		return entry{}, false
	}
	defer func() { _ = root.Close() }()
	v, err := stageBody(root, id.String(), r.Revision, d, key.String(), ev.Timestamp.UTC())
	if err != nil || f.commit(v) != nil {
		return entry{}, false
	}
	return entry{version: v, legacyEvent: ev.ID, legacyCall: call}, true
}

func (f Files) Catalog(stored session.Session) catalog {
	if stored == nil {
		return nil
	}
	return f.CatalogFromEvents(stored.ID(), stored.Events(), "")
}

// CatalogFromEvents reuses an immutable snapshot, excluding any uncommitted invocation.
func (f Files) CatalogFromEvents(id string, events session.Events, skipInvocation string) catalog {
	var c catalog
	calls := map[string]Document{}
	for ev := range events.All() {
		if (skipInvocation != "" && ev.InvocationID == skipInvocation) || ev.Partial {
			continue
		}
		if f.root != "" && ev.Content != nil {
			for _, part := range ev.Content.Parts {
				if part == nil {
					continue
				}
				if call := part.FunctionCall; call != nil && call.Name == "write_artifact" && call.ID != "" {
					b, err := json.Marshal(call.Args)
					if err != nil {
						continue
					}
					var doc Document
					if json.Unmarshal(b, &doc) == nil {
						calls[ev.InvocationID+"\x00"+call.ID] = doc
					}
				}
				if res := part.FunctionResponse; res != nil && res.Name == "write_artifact" {
					key := ev.InvocationID + "\x00" + res.ID
					doc, ok := calls[key]
					delete(calls, key)
					if !ok || res.Response["artifact_id"] != nil || res.Response["error"] != nil || ev.Actions.StateDelta[versionKey] != nil {
						continue
					}
					if e, ok := f.migrate(id, ev, res.ID, res.Response, doc); ok {
						c = append(c, e)
					}
				}
			}
		}
		if raw, _ := ev.Actions.StateDelta[versionKey].(string); raw != "" {
			var v version
			if json.Unmarshal([]byte(raw), &v) == nil && v.ID != "" {
				_ = f.Confirm(ev)
				c = append(c, entry{version: v})
			}
		}
	}
	return c
}

func latestTodos(events session.Events, skipInvocation string) []Todo {
	calls := map[string][]Todo{}
	var latest []Todo
	for ev := range events.All() {
		if (skipInvocation != "" && ev.InvocationID == skipInvocation) || ev.Partial || ev.Content == nil {
			continue
		}
		for _, part := range ev.Content.Parts {
			if part == nil {
				continue
			}
			if call := part.FunctionCall; call != nil && call.Name == "update_todos" && call.ID != "" {
				b, err := json.Marshal(call.Args)
				if err != nil {
					continue
				}
				var list List
				if json.Unmarshal(b, &list) == nil && len(list.Todos) > 0 {
					calls[ev.InvocationID+"\x00"+call.ID] = list.Todos
				}
			}
			if res := part.FunctionResponse; res != nil && res.Name == "update_todos" {
				key := ev.InvocationID + "\x00" + res.ID
				todos, ok := calls[key]
				delete(calls, key)
				if ok && res.Response["error"] == nil {
					latest = todos
				}
			}
		}
	}
	return latest
}

// Project only persisted responses. Resolve paths here, not in stored model history.
func (f Files) Project(raw map[string]any, c catalog) map[string]any {
	out := maps.Clone(raw)
	delete(out, "approval")
	id, _ := out["artifact_id"].(string)
	file, _ := out["file"].(string)
	if id == "" || file == "" {
		return out
	}
	for _, e := range c {
		if e.ID == id && e.File == file {
			if err := f.commit(e.version); err == nil {
				if r, err := f.read(e.version); err == nil {
					if f.allowPath {
						out["file_path"] = filepath.Join(f.root, id, file)
					}
					if r.Modified {
						out["file_unavailable"] = true
					}
					return out
				}
			}
			break
		}
	}
	out["file_unavailable"] = true
	return out
}

func (f Files) ProjectEvent(raw map[string]any, ev *session.Event) map[string]any {
	text, _ := ev.Actions.StateDelta[versionKey].(string)
	var v version
	if json.Unmarshal([]byte(text), &v) != nil || v.ID == "" {
		out := maps.Clone(raw)
		delete(out, "approval")
		return out
	}
	return f.Project(raw, catalog{{version: v}})
}

func (c catalog) ProjectLegacy(f Files, eventID, callID string, raw map[string]any) map[string]any {
	if raw["artifact_id"] != nil || eventID == "" {
		return raw
	}
	for _, e := range c {
		if e.legacyEvent == eventID && e.legacyCall == callID {
			out := maps.Clone(raw)
			out["artifact_id"] = e.ID
			out["file"] = e.File
			out["sha256"] = e.Hash
			delete(out, "approval")
			return f.Project(out, catalog{e})
		}
	}
	return raw
}

func (f Files) Confirm(ev *session.Event) error {
	if ev == nil || ev.Partial {
		return nil
	}
	raw, _ := ev.Actions.StateDelta[versionKey].(string)
	if raw == "" {
		return nil
	}
	var v version
	if err := json.Unmarshal([]byte(raw), &v); err != nil {
		return err
	}
	if v.ID == "" || v.File == "" {
		return nil
	}
	return f.commit(v)
}

func (t *turn) saveVersion(id string, rev int, doc Document, r *artifactReceipt) (version, error) {
	if doc.Source != "" {
		v, err := t.files.resolve(doc.Source)
		if err != nil {
			return version{}, err
		}
		if _, err = t.files.read(v); err != nil {
			return version{}, err
		}
		doc.Source = v.ID + "/" + v.File
	}
	v, err := t.files.stage(id, rev, doc)
	if err != nil {
		return version{}, err
	}
	r.ID = v.ID
	r.File = v.File
	r.Hash = v.Hash
	r.Source = v.Source
	return v, nil
}

func (t *turn) readVersion(v version) (ReadResult, error) {
	if t.files.root != "" && v.File != "" {
		return t.files.read(v)
	}
	key := v.ID + ":" + strconv.Itoa(v.Revision)
	body, ok := t.memBodies[key]
	if !ok {
		return ReadResult{}, errArtifactUnavailable
	}
	return ReadResult{
		ID:       v.ID,
		Type:     v.Type,
		Revision: v.Revision,
		Title:    v.Title,
		Summary:  v.Summary,
		Content:  body,
	}, nil
}

func (t *turn) lookup(req ReadRequest) (ReadResult, error) {
	if req.Page > 0 && req.ID == "" && req.Path == "" && req.Revision == 0 && req.Type == "" && req.Page <= 100000 {
		return ReadResult{Content: t.docs.page((req.Page - 1) * 8)}, nil
	}
	if req.Page != 0 || (req.Type != "" && req.Type != "implementation_plan") || req.Revision < 0 {
		return ReadResult{}, errors.New("请单独指定 path、id + revision 或 page")
	}
	if req.Path != "" && req.ID == "" && req.Revision == 0 {
		v, err := t.files.resolve(req.Path)
		if err != nil {
			return ReadResult{}, err
		}
		return t.files.read(v)
	}
	if req.Path != "" || req.ID == "" {
		return ReadResult{}, errArtifactUnavailable
	}
	e := t.docs.find(req.ID, req.Revision)
	if e == nil {
		return ReadResult{}, errArtifactUnavailable
	}
	return t.readVersion(e.version)
}

// RestoreCopy publishes only bytes matching an already committed session version.
func (f Files) RestoreCopy(stored session.Session, id, file, body string) (string, error) {
	if !f.allowPath || body == "" || len(body) > 65536 {
		return "", errArtifactUnavailable
	}
	for _, e := range f.Catalog(stored) {
		if e.ID != id || e.File != file {
			continue
		}
		if r, err := f.read(e.version); err == nil && !r.Modified {
			return "", errors.New("文件仍可用，请刷新会话")
		}
		original := body
		if e.Header != 0 {
			original = "# " + e.Title + "\n\n" + body
		}
		if digest([]byte(original)) != e.Hash {
			return "", errArtifactUnavailable
		}
		v, err := f.stage(id, e.Revision, Document{
			Type:    e.Type,
			Title:   e.Title,
			Summary: e.Summary,
			Content: body,
			Source:  id + "/" + file,
		})
		if err != nil || v.Hash != e.Hash || f.commit(v) != nil {
			return "", errArtifactUnavailable
		}
		return filepath.Join(f.root, id, v.File), nil
	}
	return "", errArtifactUnavailable
}
