package feishu

import (
	"context"
	"io"
	"log/slog"
	"os"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/usermemory"
	channeltypes "github.com/larksuite/oapi-sdk-go/v3/channel/types"
)

type fakeMemoryNote struct {
	entry usermemory.CatalogEntry
	body  string
}

type fakeMemories struct {
	notes         []fakeMemoryNote
	staleCursor   string
	deleteErr     error
	catalogUsers  []string
	catalogCursor []string
	deleted       []string
}

func (f *fakeMemories) Catalog(_ context.Context, userID, cursor string, limit int) (usermemory.CatalogPage, error) {
	f.catalogUsers = append(f.catalogUsers, userID)
	f.catalogCursor = append(f.catalogCursor, cursor)
	if cursor != "" && cursor == f.staleCursor {
		return usermemory.CatalogPage{}, usermemory.ErrConflict
	}
	start := 0
	if cursor == "page-2" {
		start = limit
	}
	page := usermemory.CatalogPage{Index: "MEMORY.md", Total: len(f.notes)}
	for index := start; index < len(f.notes) && len(page.Notes) < limit; index++ {
		page.Notes = append(page.Notes, f.notes[index].entry)
	}
	if start+len(page.Notes) < len(f.notes) {
		page.NextCursor = "page-2"
	}
	return page, nil
}

func (f *fakeMemories) Read(_ context.Context, _ string, name string, _, _ int) (usermemory.File, error) {
	for _, note := range f.notes {
		if note.entry.Path == name {
			content := "---\nname: " + note.entry.Name + "\nsummary: " + note.entry.Summary +
				"\ncategory: " + note.entry.Category + "\nscope: " + note.entry.Scope +
				"\nrevision: stale\nupdated_at: 2026-11-06T08:00:00Z\n---\n\n" + note.body + "\n"
			return usermemory.File{Path: name, Content: content, Revision: note.entry.Revision}, nil
		}
	}
	return usermemory.File{}, os.ErrNotExist
}

func (f *fakeMemories) Delete(_ context.Context, userID, name, expected string) error {
	if f.deleteErr != nil {
		return f.deleteErr
	}
	f.deleted = append(f.deleted, userID+"|"+name+"|"+expected)
	kept := f.notes[:0]
	for _, note := range f.notes {
		if note.entry.Path != name {
			kept = append(kept, note)
		}
	}
	f.notes = kept
	return nil
}

func newMemoryTestPlugin(memories *fakeMemories, binder AccountBinder) (*Plugin, *recordingOutbound, *[]string) {
	outbound := &recordingOutbound{}
	patched := &[]string{}
	plugin := &Plugin{
		outboundChannel: outbound,
		patchCard: func(_ context.Context, _ string, card string) error {
			*patched = append(*patched, card)
			return nil
		},
		cfg: Config{
			Logger:   slog.New(slog.NewTextHandler(io.Discard, nil)),
			Binder:   binder,
			Memories: memories,
		},
	}
	return plugin, outbound, patched
}

func memoryCardEvent(value map[string]any) *channeltypes.CardActionEvent {
	return &channeltypes.CardActionEvent{
		MessageID: "om_memory_card",
		ChatID:    "oc_private",
		Operator:  channeltypes.CardActionOperator{OpenID: "ou_user"},
		Action:    channeltypes.CardActionPayload{Value: value},
	}
}

func TestMemoryCommandRequiresBoundPrivateChat(t *testing.T) {
	memories := &fakeMemories{}
	plugin, outbound, _ := newMemoryTestPlugin(memories, &fakeBinder{})
	group := &channeltypes.NormalizedMessage{
		ChatID: "oc_group", ChatType: "group", MessageID: "om_group", Content: "/memory", UserID: "ou_user",
	}
	private := &channeltypes.NormalizedMessage{
		ChatID: "oc_private", ChatType: "p2p", MessageID: "om_private", Content: "/memory", UserID: "ou_user",
	}
	for _, message := range []*channeltypes.NormalizedMessage{group, private} {
		if err := plugin.handleMessage(context.Background(), message); err != nil {
			t.Fatal(err)
		}
	}
	plugin.cfg.Memories = nil
	plugin.cfg.Binder = &fakeBinder{userID: "demo@arloor.com"}
	private.MessageID = "om_disabled"
	if err := plugin.handleMessage(context.Background(), private); err != nil {
		t.Fatal(err)
	}
	if len(outbound.sent) != 3 ||
		!strings.Contains(outbound.sent[0].Text, "只在私聊") ||
		!strings.Contains(outbound.sent[1].Text, "/bind") ||
		!strings.Contains(outbound.sent[2].Text, "暂未启用") {
		t.Fatalf("memory command notices = %#v", outbound.sent)
	}
	if len(memories.catalogUsers) != 0 {
		t.Fatalf("ineligible chats read memory as %v", memories.catalogUsers)
	}

	// A card left in a chat cannot be replayed once the operator is unbound.
	plugin.cfg.Memories = memories
	plugin.cfg.Binder = &fakeBinder{}
	if err := plugin.handleCardAction(context.Background(), memoryCardEvent(map[string]any{
		"action": memoryActionDelete, "path": "notes/a.md", "revision": "r1", "scope_kind": string(conversationPrivate),
	})); err != nil {
		t.Fatal(err)
	}
	if len(memories.deleted) != 0 || !strings.Contains(outbound.sent[3].Text, "/bind") {
		t.Fatalf("unbound card delete = %v, reply %#v", memories.deleted, outbound.sent[3])
	}
}

func TestMemoryCardListsViewsAndDeletesForBoundUser(t *testing.T) {
	memories := &fakeMemories{}
	for index := 0; index < memoryPageSize+2; index++ {
		name := string(rune('a' + index))
		memories.notes = append(memories.notes, fakeMemoryNote{
			entry: usermemory.CatalogEntry{
				Path: "notes/" + name + ".md", Name: "主题" + name, Summary: "摘要" + name,
				Category: "preference", Scope: "global", Revision: "rev-" + name,
			},
			body: "正文 **" + name + "**",
		})
	}
	plugin, outbound, patched := newMemoryTestPlugin(memories, &fakeBinder{userID: "demo@arloor.com"})
	message := &channeltypes.NormalizedMessage{
		ChatID: "oc_private", ChatType: "p2p", MessageID: "om_private", Content: "/memory", UserID: "ou_user",
	}
	if err := plugin.handleMessage(context.Background(), message); err != nil {
		t.Fatal(err)
	}
	if len(outbound.sent) != 1 || outbound.sent[0].Card == "" || !strings.Contains(outbound.sent[0].Markdown, "主题a") {
		t.Fatalf("/memory reply = %#v", outbound.sent)
	}
	if memories.catalogUsers[0] != "demo@arloor.com" {
		t.Fatalf("catalog owner = %q", memories.catalogUsers[0])
	}
	list := outbound.sent[0].Card
	if !strings.Contains(list, "共 12 条") {
		t.Fatalf("list card omitted total: %s", list)
	}
	view := findCardAction(t, list, memoryActionView, "path", "notes/b.md")
	if view["scope_kind"] != string(conversationPrivate) {
		t.Fatalf("view action scope = %#v", view)
	}
	next := findCardAction(t, list, memoryActionPage, "cursor", "page-2")

	if err := plugin.handleCardAction(context.Background(), memoryCardEvent(next)); err != nil {
		t.Fatal(err)
	}
	if len(*patched) != 1 || !strings.Contains((*patched)[0], "主题k") || strings.Contains((*patched)[0], "主题a") {
		t.Fatalf("second page = %v", *patched)
	}

	if err := plugin.handleCardAction(context.Background(), memoryCardEvent(view)); err != nil {
		t.Fatal(err)
	}
	detail := (*patched)[1]
	if !strings.Contains(detail, "正文 **b**") || !strings.Contains(detail, "更新于 2026-11-06 16:00") {
		t.Fatalf("view card = %s", detail)
	}
	remove := findCardAction(t, detail, memoryActionDelete, "revision", "rev-b")
	if !strings.Contains(detail, "删除记忆") {
		t.Fatalf("delete button lacks confirmation: %s", detail)
	}

	if err := plugin.handleCardAction(context.Background(), memoryCardEvent(remove)); err != nil {
		t.Fatal(err)
	}
	if len(memories.deleted) != 1 || memories.deleted[0] != "demo@arloor.com|notes/b.md|rev-b" {
		t.Fatalf("deleted = %v", memories.deleted)
	}
	refreshed := (*patched)[2]
	if !strings.Contains(refreshed, "已删除「主题b」") || strings.Contains(refreshed, "notes/b.md") {
		t.Fatalf("list after delete = %s", refreshed)
	}
	if len(outbound.sent) != 1 {
		t.Fatalf("card actions sent extra messages: %#v", outbound.sent[1:])
	}
}

func TestMemoryCardRecoversFromStaleCursorAndReportsConflicts(t *testing.T) {
	memories := &fakeMemories{
		staleCursor: "stale",
		notes: []fakeMemoryNote{{
			entry: usermemory.CatalogEntry{
				Path: "notes/a.md", Name: "主题", Summary: "摘要", Category: "fact", Scope: "global", Revision: "r1",
			},
			body: "正文",
		}},
	}
	plugin, outbound, patched := newMemoryTestPlugin(memories, &fakeBinder{userID: "demo@arloor.com"})
	if err := plugin.handleCardAction(context.Background(), memoryCardEvent(map[string]any{
		"action": memoryActionPage, "cursor": "stale", "scope_kind": string(conversationPrivate),
	})); err != nil {
		t.Fatal(err)
	}
	if len(*patched) != 1 || !strings.Contains((*patched)[0], "已回到第一页") {
		t.Fatalf("stale cursor card = %v", *patched)
	}
	if got := strings.Join(memories.catalogCursor, ","); got != "stale," {
		t.Fatalf("catalog cursors = %q", got)
	}

	memories.deleteErr = usermemory.ErrConflict
	if err := plugin.handleCardAction(context.Background(), memoryCardEvent(map[string]any{
		"action": memoryActionDelete, "path": "notes/a.md", "revision": "old", "scope_kind": string(conversationPrivate),
	})); err != nil {
		t.Fatal(err)
	}
	if err := plugin.handleCardAction(context.Background(), memoryCardEvent(map[string]any{
		"action": memoryActionView, "path": "notes/missing.md", "scope_kind": string(conversationPrivate),
	})); err != nil {
		t.Fatal(err)
	}
	if len(outbound.sent) != 2 ||
		!strings.Contains(outbound.sent[0].Text, "已被修改") ||
		!strings.Contains(outbound.sent[1].Text, "不存在或已被删除") {
		t.Fatalf("memory error notices = %#v", outbound.sent)
	}
}

func TestMemoryViewCardTruncatesLongBodyOnRuneBoundary(t *testing.T) {
	note := usermemory.Note{
		Path: "notes/long.md", Name: "长笔记", Summary: "摘要", Category: "fact", Scope: "global",
		Revision: "r1", Body: strings.Repeat("记", memoryBodyPreviewBytes),
	}
	card, err := buildMemoryViewCard(scopeForMessage(&channeltypes.NormalizedMessage{ChatType: "p2p", UserID: "ou"}), note)
	if err != nil {
		t.Fatal(err)
	}
	if len(card) > 8<<10 || !strings.Contains(card, "完整内容请在网页或 App") {
		t.Fatalf("long body card: %d bytes", len(card))
	}
}
