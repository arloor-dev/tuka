// Package work provides stateless per-turn plan prompting, versioned Markdown
// artifact files, and an independent Todo progress tool for interactive chats.
package work

import (
	"context"
	"encoding/json"
	"errors"
	"strconv"
	"strings"
	"sync"

	"github.com/google/uuid"
	"google.golang.org/adk/v2/agent"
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
	Revision int    `json:"revision,omitempty"`
	Path     string `json:"path,omitempty"`
	Page     int    `json:"page,omitempty"`
	Type     string `json:"type,omitempty" jsonschema:"Artifact to read: implementation_plan (default)"`
}

type ReadResult struct {
	ID       string `json:"artifact_id,omitempty"`
	Modified bool   `json:"externally_modified,omitempty"`
	Type     string `json:"type"`
	Revision int    `json:"revision"`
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
	Revision int    `json:"revision"`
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
	memBodies    map[string]string
	todos        []Todo
	planMode     bool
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

// Begin attaches per-turn work context (stateless planMode flag, read-only
// artifact catalog, and latest open todos) for an interactive chat turn.
func Begin(ctx context.Context, stored session.Session, planMode bool) context.Context {
	return (Files{}).Begin(ctx, stored, planMode)
}

func (f Files) Begin(ctx context.Context, stored session.Session, planMode bool) context.Context {
	ctx = f.BeginPending(ctx, planMode)
	current(ctx).restore(stored, "")
	return ctx
}

// BeginPending attaches the turn before tool discovery. The runner already
// loads full history; defer work recovery until that snapshot is available.
func (f Files) BeginPending(ctx context.Context, planMode bool) context.Context {
	return context.WithValue(ctx, turnKey{}, &turn{files: f, memBodies: map[string]string{}, planMode: planMode, pending: true})
}

// BeforeRun never changes model inputs. Skip the just-appended (or staged)
// invocation and preserve the same turn across subsequent Steer invocations.
func BeforeRun(ctx agent.InvocationContext) (*genai.Content, error) {
	if t := current(ctx); t != nil {
		t.restore(ctx.Session(), ctx.InvocationID())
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
		t.todos = latestTodos(events, skipInvocation)
	}
}

const workPrompt = `工作产物：默认直接回答或执行，不主动建卡片/清单。仅在 ≥3 个实质阶段（或用户要求）时用 update_todos；Auto 模式不主动写 implementation_plan（除非用户明确要求写方案/设计文档）。`

const planModePrompt = `当前为本轮 Plan 模式：仅做调研、澄清与方案编写，不要对工作区文件、系统环境或外部状态做任何实际变更。

调研与决策：
- 落笔前先充分只读排查相关代码、配置、调用链与测试，不得凭猜测写方案；存在影响架构或行为的关键歧义时先用 ask_user 澄清，常规可逆细节按仓库约定自行敲定。

实施方案质量标准（通过 write_artifact 写入 implementation_plan）：
- 若是在修订本会话已有方案，传入对应文档的 id 以递增版本号；新建方案则留空 id。
- 以可直接评审并照单实施为标准，信息密集、克制准确，不写空泛套话，也不粘贴大段完整实现代码。
- 按任务性质组织清晰结构（简单任务可精简，复杂改动推荐包含以下部分）：
  1. 背景与现状/根因：基于已核实的代码事实说明问题链路或现状，用反引号锚定具体文件路径、关键符号或行号（如 ` + "`path/to/file.go:42`" + `），必要时说明为何某些部分不应改动。
  2. 目标与约束：列出预期行为、范围边界、兼容性要求及不可破坏的不变量。
  3. 详细改动设计：按模块/文件分节，明确新增或修改的文件、核心类型/函数/字段签名、关键分支与边界处理（仅在接口或数据结构需要明确时附简短代码片段）。
  4. 验证与回归清单：列出需新增或更新的测试文件、核心用例场景，以及具体的构建/测试验证命令。
- 同时在 summary 中提炼关键决策、硬约束与验收标准，便于后续执行与恢复。

结束本轮：
- 用 write_artifact 写入完整方案后立即结束本轮；聊天正文仅用 1–3 句简述核心思路，并邀请用户审阅方案卡片、提出修改或确认开始执行。禁止在本轮执行实际变更。`

func BeforeModel(ctx agent.Context, req *model.LLMRequest) (*model.LLMResponse, error) {
	t := current(ctx)
	if t == nil {
		return nil, nil
	}
	t.mu.Lock()
	t.docWritten = false
	t.todosWritten = false
	planMode := t.planMode
	directory := t.docs.page(0)
	var openTodos []Todo
	if hasOpenTodos(t.todos) {
		openTodos = append([]Todo(nil), t.todos...)
	}
	t.mu.Unlock()

	if req.Config == nil {
		req.Config = &genai.GenerateContentConfig{}
	}
	// Keep SystemInstruction 100% static across Auto and Plan turns so prefix
	// caches stay warm; attach per-turn dynamic context at the tail of req.Contents.
	if req.Config.SystemInstruction == nil {
		req.Config.SystemInstruction = &genai.Content{Role: genai.RoleUser}
	}
	req.Config.SystemInstruction.Parts = append(req.Config.SystemInstruction.Parts, genai.NewPartFromText(workPrompt))

	var tailNotes []string
	if directory != "" {
		tailNotes = append(tailNotes, "会话文档目录（用 read_artifact(id) 读取）：\n"+directory)
	}
	if planMode {
		tailNotes = append(tailNotes, planModePrompt)
	}
	if len(openTodos) > 0 {
		raw, _ := json.Marshal(openTodos)
		tailNotes = append(tailNotes, "当前未完成任务清单（供参考，更新请调用 update_todos）：\n"+string(raw))
	}
	if len(tailNotes) > 0 {
		appendTailContext(req, "[当前工作上下文 — 仅作本轮状态参考]\n"+strings.Join(tailNotes, "\n"))
	}

	// Never change the declaration prefix.
	return nil, nil
}

// appendTailContext attaches ephemeral per-request work context to the tail of
// req.Contents without mutating SystemInstruction or persisted session history.
// Merging into a trailing RoleUser content keeps alternating-role rules intact
// across Gemini, OpenAI, Grok, and DeepSeek.
func appendTailContext(req *model.LLMRequest, text string) {
	if req == nil || text == "" {
		return
	}
	if n := len(req.Contents); n > 0 && req.Contents[n-1] != nil && req.Contents[n-1].Role == genai.RoleUser {
		cloned := *req.Contents[n-1]
		prefix := ""
		for _, part := range cloned.Parts {
			if part != nil && !part.Thought && part.FunctionCall == nil && part.FunctionResponse == nil && part.Text != "" {
				prefix = "\n\n"
				break
			}
		}
		parts := make([]*genai.Part, len(cloned.Parts), len(cloned.Parts)+1)
		copy(parts, cloned.Parts)
		parts = append(parts, genai.NewPartFromText(prefix+text))
		cloned.Parts = parts
		req.Contents[n-1] = &cloned
		return
	}
	req.Contents = append(req.Contents, genai.NewContentFromText(text, genai.RoleUser))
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
	if strings.TrimSpace(doc.Title) == "" || strings.TrimSpace(doc.Content) == "" || len(doc.Title) > 512 || len(doc.Content) > 65536 || len(doc.Summary) > 2048 {
		return artifactReceipt{}, errors.New("invalid title, summary or content length")
	}

	t.mu.Lock()
	defer t.mu.Unlock()
	if t.docWritten {
		return artifactReceipt{}, errors.New("retry separately; at most one write_artifact per model response")
	}
	t.docWritten = true

	id := strings.TrimSpace(doc.ID)
	rev := 1
	if id != "" {
		prev := t.docs.find(id, 0)
		if prev == nil {
			return artifactReceipt{}, errors.New("未找到对应文档 ID，请留空 id 以新建文档")
		}
		rev = prev.Revision + 1
	} else {
		id = uuid.NewString()
	}

	r := artifactReceipt{ID: id, Type: doc.Type, Revision: rev}
	var v version
	if t.files.root != "" {
		var err error
		v, err = t.saveVersion(id, rev, doc, &r)
		if err != nil {
			return artifactReceipt{}, err
		}
		meta, err := json.Marshal(v)
		if err != nil {
			return artifactReceipt{}, err
		}
		if err = ctx.State().Set(versionKey, string(meta)); err != nil {
			return artifactReceipt{}, err
		}
	} else {
		if doc.Source != "" {
			return artifactReceipt{}, errArtifactUnavailable
		}
		v = version{
			ID:       id,
			Revision: rev,
			Type:     doc.Type,
			Title:    doc.Title,
			Summary:  doc.Summary,
		}
		t.memBodies[id+":"+strconv.Itoa(rev)] = doc.Content
	}
	t.docs = append(t.docs, entry{version: v})
	return r, nil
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
	t.todos = append([]Todo(nil), list.Todos...)
	return todoReceipt{
		Count:     len(list.Todos),
		Completed: completed,
		Active:    hasOpenTodos(list.Todos),
	}, nil
}

func readArtifact(ctx agent.Context, req ReadRequest) (ReadResult, error) {
	t := current(ctx)
	if t == nil {
		return ReadResult{}, errors.New("work artifacts require an interactive chat")
	}
	t.mu.Lock()
	defer t.mu.Unlock()
	if req.ID != "" || req.Path != "" || req.Page != 0 || req.Revision != 0 {
		return t.lookup(req)
	}
	kind := strings.TrimSpace(req.Type)
	if kind != "" && kind != "implementation_plan" {
		return ReadResult{}, errors.New("unsupported artifact type")
	}
	v := t.docs.latest()
	if v == nil {
		return ReadResult{}, errors.New("当前会话没有实施方案")
	}
	return t.readVersion(v.version)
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
