// Package work provides static work-mode instructions, versioned Markdown
// artifact files, and an independent Todo progress tool for interactive chats.
package work

import (
	"context"
	"errors"
	"strings"
	"sync"

	"github.com/google/uuid"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/artifact"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
	"google.golang.org/genai"
)

type Todo struct {
	ID      string `json:"id" jsonschema:"Stable item ID"`
	Content string `json:"content"`
	Status  string `json:"status" jsonschema:"pending, in_progress, completed, blocked or cancelled"`
	Reason  string `json:"reason,omitempty" jsonschema:"Required for blocked or cancelled"`
}

type List struct {
	Todos []Todo `json:"todos"`
}

type Document struct {
	ID      string `json:"id,omitempty" jsonschema:"Optional existing artifact ID to create a new revision; omit to create a new document"`
	Source  string `json:"source_path,omitempty" jsonschema:"Optional absolute Tuka artifact path when explicitly importing or referencing a plan from another session"`
	Type    string `json:"type,omitempty" jsonschema:"implementation_plan (default)"`
	Title   string `json:"title"`
	Content string `json:"content" jsonschema:"Markdown implementation plan grounded in verified file paths, symbols, constraints, module-level changes, and concrete verification steps"`
	Summary string `json:"summary,omitempty" jsonschema:"Key decisions, constraints, and verification criteria"`
}

type ReadRequest struct {
	ID       string `json:"id,omitempty"`
	Revision *int64 `json:"revision,omitempty"`
	Path     string `json:"path,omitempty"`
	Page     int    `json:"page,omitempty"`
	Type     string `json:"type,omitempty" jsonschema:"Artifact to read: implementation_plan (default)"`
}

type ReadResult struct {
	ID       string `json:"artifact_id,omitempty"`
	Modified bool   `json:"externally_modified,omitempty"`
	Type     string `json:"type"`
	Revision int64  `json:"revision"`
	Title    string `json:"title"`
	Summary  string `json:"summary,omitempty"`
	Content  string `json:"content"`
}

type artifactReceipt struct {
	ID       string `json:"artifact_id"`
	Type     string `json:"type,omitempty"`
	File     string `json:"file,omitempty"`
	Hash     string `json:"sha256,omitempty"`
	Source   string `json:"source,omitempty"`
	Revision int64  `json:"revision"`
}

// TurnModeKey records immutable per-user-event mode metadata ("plan") on the
// persisted user event for UI badges, retry, and rollback. It is never read
// from session state to drive subsequent turns.
const TurnModeKey = "workTurnModeV1"

type todoReceipt struct {
	Count     int  `json:"count"`
	Completed int  `json:"completed"`
	Active    bool `json:"active"`
}

// A turn is scoped to a single interactive chat turn. ADK may execute sibling
// tools in parallel and merge their deltas in call order: allow one artifact
// version delta per model response.
type turn struct {
	files        Files
	docs         catalog
	live         session.Session
	seen         int
	pending      bool
	mu           sync.Mutex
	docWritten   bool
	todosWritten bool
}

type turnKey struct{}

func current(ctx context.Context) *turn { t, _ := ctx.Value(turnKey{}).(*turn); return t }

// IsPlanMessage returns true when the user explicitly prefixed their message with /plan.
func IsPlanMessage(message string) bool {
	fields := strings.Fields(message)
	return len(fields) > 0 && fields[0] == "/plan"
}

// Begin restores the artifact catalog for an interactive turn.
func Begin(ctx context.Context, stored session.Session) context.Context {
	return (Files{}).Begin(ctx, stored)
}

func (f Files) Begin(ctx context.Context, stored session.Session) context.Context {
	ctx = f.BeginPending(ctx)
	current(ctx).restore(stored, "")
	return ctx
}

// BeginPending attaches the turn before tool discovery. The runner already
// loads full history; defer work recovery until that snapshot is available.
func (f Files) BeginPending(ctx context.Context) context.Context {
	return context.WithValue(ctx, turnKey{}, &turn{files: f, pending: true})
}

// BeforeRun never changes model inputs. Skip the just-appended (or staged)
// invocation and preserve the same turn across subsequent Steer invocations.
func BeforeRun(ctx agent.InvocationContext) (*genai.Content, error) {
	if t := current(ctx); t != nil {
		t.restore(ctx.Session(), ctx.InvocationID())
		t.mu.Lock()
		t.captureWrites()
		t.live = ctx.Session()
		t.seen = t.live.Events().Len()
		t.mu.Unlock()
	}
	return nil, nil
}

func (t *turn) restore(stored session.Session, skipInvocation string) {
	t.mu.Lock()
	defer t.mu.Unlock()
	if !t.pending {
		return
	}
	t.pending = false
	if stored != nil {
		events := stored.Events()
		t.docs = t.files.CatalogFromEvents(stored.ID(), events, skipInvocation)
	}
}

const workPrompt = `工作模式：默认 Auto 模式；仅当本轮独立用户请求以独立命令 ` + "`/plan`" + ` 开头时进入 Plan 模式。工具调用与回执、实时引导和上下文压缩不改变本轮模式；下一轮独立用户请求重新判定，不继承上一轮模式。

工作产物：默认不主动建卡片/清单。仅在 ≥3 个实质阶段（或用户要求）时用 update_todos；Auto 模式直接回答或执行，不主动写 implementation_plan（除非用户明确要求写方案/设计文档）。

Plan 模式硬约束（仅当本轮用户请求以 ` + "`/plan`" + ` 开头时生效；Auto 模式不适用）：
- 只读不改：仅做调研、澄清与方案编写，禁止对工作区文件、系统环境或外部状态做任何实际变更。
- 先核实再落笔：充分只读排查相关代码、配置、调用链与测试，不得凭猜测写方案；影响架构或行为的关键歧义用 ask_user 澄清，常规可逆细节按仓库约定自行敲定。
- 写完即停：用 write_artifact 写入完整方案后立即结束本轮；聊天正文仅用 1–3 句简述核心思路，并邀请用户审阅方案卡片、提出修改或确认开始执行。

实施方案质量标准（调用 write_artifact 写入 implementation_plan 时适用）：
- 若修订本会话已有方案，传入对应文档的 id 以递增版本号（不确定时可用 read_artifact(page=1) 查目录）；新建方案则留空 id。
- 以可直接评审并照单实施为标准，信息密集、克制准确，不写空泛套话，也不粘贴大段完整实现代码。
- 按任务性质组织清晰结构（简单任务可精简，复杂改动推荐包含以下部分）：
  1. 背景与现状/根因：基于已核实的代码事实说明问题链路或现状，用反引号锚定具体文件路径、关键符号或行号（如 ` + "`path/to/file.go:42`" + `），必要时说明为何某些部分不应改动。
  2. 目标与约束：列出预期行为、范围边界、兼容性要求及不可破坏的不变量。
  3. 详细改动设计：按模块/文件分节，明确新增或修改的文件、核心类型/函数/字段签名、关键分支与边界处理（仅在接口或数据结构需要明确时附简短代码片段）。
  4. 验证与回归清单：列出需新增或更新的测试文件、核心用例场景，以及具体的构建/测试验证命令。
- 同时在 summary 中提炼关键决策、硬约束与验收标准，便于后续执行与恢复。`

// Only inspect the Runner's committed events after the tool group has
// finished. A parallel read in that group must see the previous snapshot.
func (t *turn) captureWrites() {
	if !t.docWritten || t.live == nil {
		return
	}
	events := t.live.Events()
	for ; t.seen < events.Len(); t.seen++ {
		ev := events.At(t.seen)
		if len(ev.Actions.ArtifactDelta) > 0 {
			t.docs = append(t.docs, t.files.eventCatalog(t.live.ID(), ev)...)
		}
	}
}

func BeforeModel(ctx agent.Context, req *model.LLMRequest) (*model.LLMResponse, error) {
	t := current(ctx)
	if t == nil {
		return nil, nil
	}
	t.mu.Lock()
	t.captureWrites()
	t.docWritten = false
	t.todosWritten = false
	t.mu.Unlock()

	if req.Config == nil {
		req.Config = &genai.GenerateContentConfig{}
	}
	// The user event carries /plan. Every tool step replays the same instructions
	// and user input, without a transient suffix on the last tool response.
	if req.Config.SystemInstruction == nil {
		req.Config.SystemInstruction = &genai.Content{Role: genai.RoleUser}
	}
	req.Config.SystemInstruction.Parts = append(req.Config.SystemInstruction.Parts, genai.NewPartFromText(workPrompt))
	return nil, nil
}

func hasOpenTodos(todos []Todo) bool {
	for _, item := range todos {
		if item.Status != "completed" && item.Status != "cancelled" {
			return true
		}
	}
	return false
}

func validateTodos(todos []Todo) (completed int, err error) {
	if len(todos) == 0 || len(todos) > 24 {
		return 0, errors.New("expected 1–24 todos")
	}
	seen := map[string]bool{}
	active := 0
	size := 0
	for _, item := range todos {
		size += len(item.Content) + len(item.Reason)
		if strings.TrimSpace(item.ID) == "" || len(item.ID) > 48 || seen[item.ID] || strings.TrimSpace(item.Content) == "" || size > 8192 {
			return 0, errors.New("invalid, duplicate or oversized task")
		}
		seen[item.ID] = true
		switch item.Status {
		case "pending":
		case "completed":
			completed++
		case "in_progress":
			active++
			if active > 1 {
				return 0, errors.New("only one task may be in progress")
			}
		case "blocked", "cancelled":
			if strings.TrimSpace(item.Reason) == "" {
				return 0, errors.New("reason required")
			}
		default:
			return 0, errors.New("invalid status")
		}
	}
	return completed, nil
}

func validDocument(doc Document) bool {
	return strings.TrimSpace(doc.Title) != "" && strings.TrimSpace(doc.Content) != "" && len(doc.Title) <= 512 && len(doc.Content) <= 65536 && len(doc.Summary) <= 2048
}

func writeArtifact(ctx agent.Context, doc Document) (artifactReceipt, error) {
	t := current(ctx)
	if t == nil {
		return artifactReceipt{}, errors.New("work artifacts require an interactive chat")
	}
	doc.Type = strings.TrimSpace(doc.Type)
	if doc.Type == "" {
		doc.Type = "implementation_plan"
	}
	if doc.Type != "implementation_plan" {
		return artifactReceipt{}, errors.New("unsupported document type")
	}
	if !validDocument(doc) {
		return artifactReceipt{}, errors.New("invalid title, summary or content length")
	}

	t.mu.Lock()
	defer t.mu.Unlock()
	if t.docWritten {
		return artifactReceipt{}, errors.New("retry separately; at most one write_artifact per model response")
	}
	t.docWritten = true

	f := t.files
	if f.service == nil || ctx.AppName() != f.app || ctx.UserID() != f.user || ctx.SessionID() != f.sid || ctx.Artifacts() == nil {
		return artifactReceipt{}, errArtifactUnavailable
	}
	doc.ID = strings.TrimSpace(doc.ID)
	floor := int64(-1)
	if doc.ID != "" {
		for _, e := range t.docs {
			if e.ID == doc.ID {
				floor = max(floor, e.Revision)
			}
		}
		if floor < 0 {
			return artifactReceipt{}, errors.New("未找到对应文档 ID，请留空 id 以新建文档")
		}
	} else {
		doc.ID = uuid.NewString()
	}
	if doc.Source != "" {
		v, err := f.resolve(doc.Source)
		if err != nil {
			return artifactReceipt{}, err
		}
		if _, err = f.read(v); err != nil {
			return artifactReceipt{}, err
		}
		doc.Source = v.ID + "/" + v.File
	}
	name := planName(doc.ID)
	saveCtx := context.WithValue(ctx, saveKey{}, planSave{app: f.app, user: f.user, sid: f.sid, doc: doc, floor: floor})
	saved, err := ctx.Artifacts().Save(saveCtx, name, genai.NewPartFromText(doc.Content))
	if err != nil {
		return artifactReceipt{}, err
	}
	meta, err := f.service.GetArtifactVersion(ctx, &artifact.GetArtifactVersionRequest{AppName: f.app, UserID: f.user, SessionID: f.sid, FileName: name, Version: &saved.Version})
	if err != nil {
		return artifactReceipt{}, err
	}
	m := meta.ArtifactVersion.CustomMetadata
	return artifactReceipt{ID: doc.ID, Type: doc.Type, Revision: saved.Version, File: m["file"].(string), Hash: m["sha256"].(string), Source: doc.Source}, nil
}

func updateTodos(ctx agent.Context, list List) (todoReceipt, error) {
	t := current(ctx)
	if t == nil {
		return todoReceipt{}, errors.New("update_todos requires an interactive chat")
	}
	completed, err := validateTodos(list.Todos)
	if err != nil {
		return todoReceipt{}, err
	}
	t.mu.Lock()
	defer t.mu.Unlock()
	if t.todosWritten {
		return todoReceipt{}, errors.New("retry separately; at most one update_todos per model response")
	}
	t.todosWritten = true
	return todoReceipt{
		Count:     len(list.Todos),
		Completed: completed,
		Active:    hasOpenTodos(list.Todos),
	}, nil
}

// ReadPlan resolves only revisions committed to this interactive turn's catalog.
func ReadPlan(ctx agent.Context, id string, revision *int64) (ReadResult, error) {
	if id == "" {
		return ReadResult{}, errArtifactUnavailable
	}
	result, err := readArtifact(ctx, ReadRequest{ID: id, Revision: revision})
	if result.Modified {
		return ReadResult{}, errArtifactModified
	}
	return result, err
}

func readArtifact(ctx agent.Context, req ReadRequest) (ReadResult, error) {
	t := current(ctx)
	if t == nil {
		return ReadResult{}, errors.New("work artifacts require an interactive chat")
	}
	t.mu.Lock()
	defer t.mu.Unlock()
	if req.ID != "" || req.Path != "" || req.Page != 0 || req.Revision != nil {
		return t.lookup(ctx, req)
	}
	kind := strings.TrimSpace(req.Type)
	if kind != "" && kind != "implementation_plan" {
		return ReadResult{}, errors.New("unsupported artifact type")
	}
	v := t.docs.latest()
	if v == nil {
		return ReadResult{}, errors.New("当前会话没有实施方案")
	}
	return t.readVersion(ctx, v)
}

// Do not advertise interactive chat tools to scheduled jobs or channel agents.
type Toolset []tool.Tool

func (Toolset) Name() string { return "work" }

func (tools Toolset) Tools(ctx agent.ReadonlyContext) ([]tool.Tool, error) {
	if current(ctx) == nil {
		return nil, nil
	}
	return tools, nil
}

func NewToolset() (Toolset, error) {
	doc, err := functiontool.New(functiontool.Config{
		Name: "write_artifact",
		Description: "Save a versioned Markdown implementation_plan file in the private Tuka data directory (not the workspace). " +
			"Do NOT use for normal Q&A, explanations, lookups, or routine small edits—reply directly in chat instead. " +
			"In Auto mode, skip implementation_plan unless the user explicitly asks for a written plan or design doc. " +
			"Pass id to create a new revision of an existing document, or omit id to create a new one; at most one write_artifact per model response.",
	}, writeArtifact)
	if err != nil {
		return nil, err
	}
	list, err := functiontool.New(functiontool.Config{
		Name: "update_todos",
		Description: "Replace the full progress checklist (3–8 coarse stages) ONLY when committed to multi-stage execution (3+ substantial steps) or explicitly asked by the user. " +
			"Skip for Q&A, lookups, open-ended exploration, single-issue debugging, or 1–2 step / small edits. " +
			"Never invent steps just to fill a list, and never backfill a list right before finishing. " +
			"Use stable IDs; at most one in_progress item.",
	}, updateTodos)
	if err != nil {
		return nil, err
	}
	read, err := functiontool.New(functiontool.Config{
		Name:        "read_artifact",
		Description: "Read saved Markdown: use path for an explicit absolute Tuka artifact path (also from another chat, instead of Read), id with optional revision for this chat, page (1-based) for catalog, or omit arguments for the latest implementation_plan.",
	}, readArtifact)
	return Toolset{doc, list, read}, err
}
