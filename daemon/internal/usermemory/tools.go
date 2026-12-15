package usermemory

import (
	"github.com/arloor/tuka/daemon/internal/sessioncatalog"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
	"google.golang.org/adk/v2/tool/loadmemorytool"
)

type listInput struct {
	Cursor string `json:"cursor,omitempty"`
	Limit  int    `json:"limit,omitempty"`
}
type readInput struct {
	Path   string `json:"path"`
	Offset int    `json:"offset,omitempty"`
	Limit  int    `json:"limit,omitempty"`
}
type writeInput struct {
	Path             string `json:"path"`
	Content          string `json:"content"`
	ExpectedRevision string `json:"expected_revision"`
}
type deleteInput struct {
	Path             string `json:"path"`
	ExpectedRevision string `json:"expected_revision"`
}

func (s *Service) Tools() ([]tool.Tool, error) {
	load := loadmemorytool.New()
	list, err := functiontool.New(functiontool.Config{Name: "memory_list", Description: "Browse your memory topic catalog in filename order, without keyword filtering. Returns names, brief summaries, scopes and revisions, not full notes. Default 20 topics, limit 1-50, response at most 8 KiB. Pass nextCursor as cursor for more; an empty nextCursor means complete. If the catalog changed, restart without cursor. Use memory_read for full details."}, func(ctx agent.Context, in listInput) (CatalogPage, error) {
		if ctx.AppName() != s.cfg.AppName {
			return CatalogPage{}, ErrIdentity
		}
		return s.Catalog(ctx, ctx.UserID(), in.Cursor, in.Limit)
	})
	if err != nil {
		return nil, err
	}
	read, err := functiontool.New(functiontool.Config{Name: "memory_read", Description: "Read a saved memory Markdown file by relative path. Offset and limit are UTF-8 byte counts (default 32 KiB). MEMORY.md is a generated index."}, func(ctx agent.Context, in readInput) (File, error) {
		if ctx.AppName() != s.cfg.AppName {
			return File{}, ErrIdentity
		}
		return s.Read(ctx, ctx.UserID(), in.Path, in.Offset, in.Limit)
	})
	if err != nil {
		return nil, err
	}
	write, err := functiontool.New(functiontool.Config{Name: "memory_write", Description: `Save or update a durable memory note at notes/name.md, when requested by the user or when you learn lasting preferences, corrections, project decisions, or non-obvious lessons worth keeping across sessions (skip secrets, guesses, and transient task state). Format: YAML frontmatter with name, summary (one concise Simplified Chinese sentence), category (preference/feedback/fact/project), scope (global or specific project name; category=project cannot use global), and Simplified Chinese Markdown body (keep code, tickers, URLs, and proper nouns as-is; keep category values and "global" in English). Empty expected_revision creates; updates require reading the current revision first.`}, func(ctx agent.Context, in writeInput) (Note, error) {
		if ctx.AppName() != s.cfg.AppName {
			return Note{}, ErrIdentity
		}
		// ADK's tool context deliberately does not expose Session(). Use its
		// supported state/identity accessors and the persistent Session Service.
		source, _ := ctx.ReadonlyState().Get("source")
		if source == "schedule" {
			return Note{}, ErrReadOnly
		}
		if !Eligible(ctx.UserID()) {
			return Note{}, ErrIdentity
		}
		var sources []Source
		if lookup := s.cfg.SessionLookup; lookup != nil {
			ids, err := lookup.UserEventIDs(ctx, ctx.AppName(), ctx.UserID(), ctx.SessionID(), ctx.InvocationID())
			if err != nil {
				return Note{}, err
			}
			for _, id := range ids {
				sources = append(sources, Source{SessionID: ctx.SessionID(), EventID: id})
			}
		} else {
			stored, err := s.cfg.Sessions.Get(sessioncatalog.WithReadSource(ctx, "memory"), &session.GetRequest{AppName: ctx.AppName(), UserID: ctx.UserID(), SessionID: ctx.SessionID()})
			if err != nil {
				return Note{}, err
			}
			for e := range stored.Session.Events().All() {
				if e.Author == "user" && e.InvocationID == ctx.InvocationID() {
					sources = append(sources, Source{SessionID: ctx.SessionID(), EventID: e.ID})
				}
			}
		}
		return s.Write(ctx, ctx.UserID(), in.Path, in.Content, in.ExpectedRevision, sources)
	})
	if err != nil {
		return nil, err
	}
	del, err := functiontool.New(functiontool.Config{Name: "memory_delete", Description: "Forget a saved note by its relative path and current expected_revision. Old learning tasks cannot restore deleted information."}, func(ctx agent.Context, in deleteInput) (map[string]bool, error) {
		if ctx.AppName() != s.cfg.AppName {
			return nil, ErrIdentity
		}
		source, _ := ctx.ReadonlyState().Get("source")
		if source == "schedule" {
			return nil, ErrReadOnly
		}
		err := s.Delete(ctx, ctx.UserID(), in.Path, in.ExpectedRevision)
		return map[string]bool{"deleted": err == nil}, err
	})
	if err != nil {
		return nil, err
	}
	return []tool.Tool{load, list, read, write, del}, nil
}
