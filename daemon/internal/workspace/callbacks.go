package workspace

import (
	"encoding/json"
	"path/filepath"
	"strings"

	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/genai"
)

func (l Loader) BeforeModel(ctx agent.Context, req *model.LLMRequest) (*model.LLMResponse, error) {
	roots, err := ResolveRoots(SessionRoots(ctx.ReadonlyState(), l.Fallback), l.Denied)
	if err != nil {
		return nil, err
	}
	var prompt string
	if snap, ok := loadSessionSnapshot(ctx.ReadonlyState()); ok {
		// A tool may have moved a root since BeforeRun. Freeze the new view
		// once instead of rediscovering instructions and skills on every step.
		if !snap.matches(roots) {
			snap = l.makeContextSnapshot(roots, snap.CompactionMark)
			raw, err := json.Marshal(snap)
			if err != nil {
				return nil, err
			}
			if err := ctx.State().Set(contextSnapshotKey, string(raw)); err != nil {
				return nil, err
			}
		}
		prompt = snap.Prompt
	} else {
		prompt = l.LoadResolved(roots).Prompt()
	}
	if req.Config == nil {
		req.Config = &genai.GenerateContentConfig{}
	}
	if req.Config.SystemInstruction == nil {
		req.Config.SystemInstruction = genai.NewContentFromText(prompt, genai.RoleUser)
	} else {
		req.Config.SystemInstruction.Parts = append(req.Config.SystemInstruction.Parts, genai.NewPartFromText(prompt))
	}
	return nil, nil
}

// Resolve invocation arguments without changing process cwd or shared services.
func (l Loader) BeforeTool(ctx agent.Context, t tool.Tool, args map[string]any) (map[string]any, error) {
	if args == nil {
		return nil, nil
	}
	key := ""
	switch t.Name() {
	case "shell":
		key = "working_directory"
	case "Read", "Write", "Edit", "Grep", "Glob", "inspect_image":
		key = "path"
	default:
		return nil, nil
	}
	roots, err := l.sessionRoots(ctx.ReadonlyState())
	if err != nil || len(roots.Active) == 0 {
		return nil, err
	}
	cwd := roots.Active[0]
	if t.Name() == "inspect_image" {
		resolve := func(item map[string]any) {
			if value, _ := item["path"].(string); strings.TrimSpace(value) != "" {
				l.resolvePath(item, "path", cwd)
			}
		}
		resolve(args)
		switch images := args["images"].(type) {
		case []any:
			for _, item := range images {
				m, _ := item.(map[string]any)
				resolve(m)
			}
		case []map[string]any:
			for _, m := range images {
				resolve(m)
			}
		}
		return nil, nil
	}
	value, _ := args[key].(string)
	if value == "" && (t.Name() == "Read" || t.Name() == "Write" || t.Name() == "Edit") {
		return nil, nil
	}
	l.resolvePath(args, key, cwd)
	return nil, nil
}

func (l Loader) resolvePath(args map[string]any, key, root string) {
	value, _ := args[key].(string)
	if l.Home != "" {
		switch {
		case value == "~":
			value = l.Home
			args[key] = value
		case strings.HasPrefix(value, "~/"):
			value = filepath.Join(l.Home, strings.TrimPrefix(value, "~/"))
			args[key] = value
		case strings.HasPrefix(value, `~\`):
			value = filepath.Join(l.Home, strings.TrimPrefix(value, `~\`))
			args[key] = value
		}
	}
	if !filepath.IsAbs(value) {
		args[key] = filepath.Join(root, value)
	}
}
