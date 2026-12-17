package work

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"iter"
	"log/slog"
	"maps"
	"path/filepath"
	"slices"
	"strings"

	"github.com/google/uuid"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/artifact"
	"google.golang.org/adk/v2/session"
)

// Keep one immutable reference per event, so ADK rollback also rewinds the catalog.
const (
	versionKey     = "workArtifactVersionV1"
	legacyStateKey = "activeWorkV1"
)

type entry struct {
	tracked   bool
	published bool
	version
	eventID string
	callID  string
}

type catalog []entry

func (c catalog) find(id string, rev *int64) *entry {
	for i := len(c) - 1; i >= 0; i-- {
		if c[i].ID == id && (rev == nil || c[i].Revision == *rev) {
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
	PlanRev int64     `json:"plan_revision,omitempty"`
}

type legacyReceipt struct {
	WorkID   string `json:"work_id"`
	Revision int64  `json:"revision"`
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
	return entry{version: v, eventID: ev.ID, callID: call}, true
}

func (f Files) Catalog(stored session.Session) catalog {
	if stored == nil {
		return nil
	}
	return f.CatalogFromEvents(stored.ID(), stored.Events(), "")
}

// CatalogFromEvents reuses an immutable snapshot, excluding any uncommitted invocation.
func (f Files) CatalogFromEvents(id string, events session.Events, skipInvocation string) catalog {
	return f.collect(id, events.All(), skipInvocation)
}

func (f Files) eventCatalog(sid string, ev *session.Event) catalog {
	return f.collect(sid, slices.Values([]*session.Event{ev}), "")
}

// A receipt alone (especially a missing revision decoded as zero) cannot
// authorize a plan. Bind it to the same event and exact stored file.
func receipt(ev *session.Event) (entry, bool) {
	if ev.ErrorCode != "" || ev.ErrorMessage != "" {
		return entry{}, false
	}
	for res := range ev.FunctionResponses() {
		if res.Name != "write_artifact" || res.Response["error"] != nil || res.Response["revision"] == nil {
			continue
		}
		var r artifactReceipt
		b, err := json.Marshal(res.Response)
		if err != nil || json.Unmarshal(b, &r) != nil || r.ID == "" || r.File == "" || r.Hash == "" || r.Revision < 0 || r.Type != "implementation_plan" {
			continue
		}
		n, ok := ev.Actions.ArtifactDelta[planName(r.ID)]
		if !ok || n != r.Revision {
			continue
		}
		return entry{tracked: true, eventID: ev.ID, callID: res.ID, version: version{ID: r.ID, File: r.File, Revision: n, Hash: r.Hash, Type: r.Type, Source: r.Source}}, true
	}
	return entry{}, false
}

func (f Files) collect(id string, events iter.Seq[*session.Event], skipInvocation string) catalog {
	var c catalog
	var refs []int
	calls := map[string]map[string]any{}
	for ev := range events {
		if ev == nil || ev.Partial || (skipInvocation != "" && ev.InvocationID == skipInvocation) {
			continue
		}
		if len(ev.Actions.ArtifactDelta) > 0 {
			if e, ok := receipt(ev); ok {
				refs = append(refs, len(c))
				c = append(c, e)
				continue
			}
		}
		if raw, _ := ev.Actions.StateDelta[versionKey].(string); raw != "" {
			var v version
			if json.Unmarshal([]byte(raw), &v) == nil && v.ID != "" && v.Revision >= 1 {
				c = append(c, entry{eventID: ev.ID, version: v})
			}
			continue
		}
		// Only pre-versionKey events need a copy of the Markdown. Do not
		// serialize every modern document on each session replay.
		if f.root == "" {
			continue
		}
		for call := range ev.FunctionCalls() {
			if call.Name == "write_artifact" && call.ID != "" {
				calls[ev.InvocationID+"\x00"+call.ID] = call.Args
			}
		}
		if ev.Actions.StateDelta[legacyStateKey] == nil {
			continue
		}
		for res := range ev.FunctionResponses() {
			if res.Name != "write_artifact" || res.Response["artifact_id"] != nil || res.Response["error"] != nil {
				continue
			}
			key := ev.InvocationID + "\x00" + res.ID
			args, ok := calls[key]
			if !ok {
				continue
			}
			delete(calls, key)
			var doc Document
			b, err := json.Marshal(args)
			if err != nil || json.Unmarshal(b, &doc) != nil {
				continue
			}
			if e, ok := f.migrate(id, ev, res.ID, res.Response, doc); ok {
				c = append(c, e)
			}
		}
	}
	if len(refs) != 0 {
		f.resolveRefs(id, c, refs)
		c = slices.DeleteFunc(c, func(e entry) bool { return e.ID == "" })
	}
	for i := range c {
		if err := f.commit(c[i].version); err != nil {
			slog.Warn("artifact unavailable for publication", "event", c[i].eventID)
		} else {
			c[i].published = true
		}
	}
	return c
}

// A single bounded lookup per snapshot (or one row for SSE), never a
// session reload. A failed query leaves the new references unauthorized.
func (f Files) resolveRefs(sid string, c catalog, refs []int) {
	type key struct {
		Name    string
		Version int64
	}
	wanted := make([]key, 0, len(refs))
	for _, i := range refs {
		wanted = append(wanted, key{planName(c[i].ID), c[i].Revision})
		c[i].ID = ""
	}
	if f.service == nil || sid != f.sid {
		return
	}
	encoded, _ := json.Marshal(wanted)
	rows, err := f.service.reader.Query(`
		SELECT v.file_name, v.version, v.metadata
		FROM json_each(?) j CROSS JOIN tuka_artifact_versions v
		  ON v.file_name=json_extract(j.value,'$.Name') AND v.version=json_extract(j.value,'$.Version')
		WHERE v.app_name=? AND v.user_id=? AND v.session_id=? AND v.status='stored'`,
		string(encoded), f.app, f.user, sid)
	if err != nil {
		slog.Warn("artifact metadata unavailable", "error", err)
		return
	}
	defer rows.Close()
	found := map[key]version{}
	for rows.Next() {
		var k key
		var raw string
		var v version
		if rows.Scan(&k.Name, &k.Version, &raw) != nil {
			return
		}
		if json.Unmarshal([]byte(raw), &v) == nil && k.Name == planName(v.ID) && k.Version == v.Revision {
			found[k] = v
		}
	}
	if rows.Err() != nil {
		return
	}
	for n, i := range refs {
		v, ok := found[wanted[n]]
		r := c[i]
		if ok && r.Hash == v.Hash && r.File == v.File && r.Type == v.Type && r.Source == v.Source {
			c[i].version = v
		}
	}
}

func (f Files) ProjectEvent(raw map[string]any, ev *session.Event, callID string) map[string]any {
	return f.eventCatalog(f.sid, ev).ProjectResult(f, ev.ID, callID, raw)
}

func (c catalog) ProjectResult(f Files, eventID, callID string, raw map[string]any) map[string]any {
	out := maps.Clone(raw)
	delete(out, "approval")
	delete(out, "file_path")
	if raw["error"] != nil {
		return out
	}
	for _, e := range c {
		if e.eventID != eventID || (e.callID != "" && e.callID != callID) {
			continue
		}
		if raw["artifact_id"] == nil && raw["work_id"] != nil {
			out["artifact_id"] = e.ID
			out["file"] = e.File
			out["sha256"] = e.Hash
		}
		if out["artifact_id"] == e.ID && out["file"] == e.File {
			if r, err := f.read(e.version); err == nil {
				if f.allowPath && e.published {
					out["file_path"] = filepath.Join(f.root, e.ID, e.File)
				}
				if !r.Modified && e.published {
					return out
				}
			}
			out["file_unavailable"] = true
			return out
		}
	}
	if raw["artifact_id"] != nil {
		return map[string]any{"error": errArtifactUnavailable.Error()}
	}
	return out
}

// Resolve visibility before calling ADK. A nil storage version could reveal
// a withdrawn write or an event that was never committed.
func (t *turn) readVersion(ctx context.Context, e *entry) (ReadResult, error) {
	if !e.tracked {
		return t.files.read(e.version)
	}
	var loaded *artifact.LoadResponse
	var err error
	if ac, ok := ctx.(agent.Context); ok {
		loaded, err = ac.Artifacts().LoadVersion(ctx, planName(e.ID), &e.Revision)
	} else {
		f := t.files
		loaded, err = f.service.Load(ctx, &artifact.LoadRequest{AppName: f.app, UserID: f.user, SessionID: f.sid, FileName: planName(e.ID), Version: &e.Revision})
	}
	if errors.Is(err, errArtifactModified) {
		return t.files.read(e.version)
	}
	if err != nil {
		return ReadResult{}, errArtifactUnavailable
	}
	return ReadResult{ID: e.ID, Revision: e.Revision, Type: e.Type, Title: e.Title, Summary: e.Summary, Content: loaded.Part.Text}, nil
}

func (t *turn) lookup(ctx context.Context, req ReadRequest) (ReadResult, error) {
	if req.Page > 0 && req.ID == "" && req.Path == "" && req.Revision == nil && req.Type == "" && req.Page <= 100000 {
		return ReadResult{Content: t.docs.page((req.Page - 1) * 8)}, nil
	}
	if req.Page != 0 || (req.Type != "" && req.Type != "implementation_plan") || (req.Revision != nil && (req.ID == "" || *req.Revision < 0)) {
		return ReadResult{}, errors.New("请单独指定 path、id + revision 或 page")
	}
	if req.Path != "" && req.ID == "" && req.Revision == nil {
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
	return t.readVersion(ctx, e)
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
