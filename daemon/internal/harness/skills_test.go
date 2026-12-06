package harness

import (
	"context"
	"io"
	"iter"
	"path/filepath"
	"slices"
	"strings"
	"testing"

	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/runner"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/skilltoolset/skill"
	"google.golang.org/adk/v2/tool/toolutils"
	"google.golang.org/genai"
)

func TestNewSkillToolsetLoadsBundledSkills(t *testing.T) {
	builtin, names, err := loadBuiltinSkills(
		context.Background(),
		filepath.Join("..", "..", "..", "builtin-skills"),
		[]string{"agent-browser", "computer-use"},
	)
	if err != nil {
		t.Fatalf("loadBuiltinSkills: %v", err)
	}
	wantNames := []string{"agent-browser", "computer-use"}
	if !slices.Equal(names, wantNames) {
		t.Fatalf("built-in skill names = %v, want %v", names, wantNames)
	}
	toolset, err := newSkillToolset(context.Background(), builtin, []tool.Tool{namedTool{name: "inspect_image"}})
	if err != nil {
		t.Fatalf("newSkillToolset: %v", err)
	}
	tools, err := toolset.Tools(nil)
	if err != nil {
		t.Fatalf("Tools: %v", err)
	}
	want := []string{"list_skills", "load_skill", "load_skill_resource", "inspect_image"}
	if len(tools) != len(want) {
		t.Fatalf("tool count = %d, want %d", len(tools), len(want))
	}
	for index, name := range want {
		if tools[index].Name() != name {
			t.Fatalf("tool %d name = %q, want %q", index, tools[index].Name(), name)
		}
	}
}

func TestLoadBuiltinSkillsRejectsMissingDirectory(t *testing.T) {
	_, _, err := loadBuiltinSkills(context.Background(), filepath.Join(t.TempDir(), "missing"), nil)
	if err == nil {
		t.Fatal("loadBuiltinSkills succeeded for a missing directory")
	}
}

func TestLoadBuiltinSkillsFilteredOmitsDisabledDesktopSkills(t *testing.T) {
	skillsDir := filepath.Join("..", "..", "..", "builtin-skills")
	src, names, err := loadBuiltinSkillsFiltered(
		context.Background(),
		skillsDir,
		nil,
		[]string{"agent-browser", "computer-use"},
	)
	if err != nil {
		t.Fatalf("loadBuiltinSkillsFiltered: %v", err)
	}
	if src != nil || len(names) != 0 {
		t.Fatalf("expected empty skill source when all desktop skills are excluded, got src=%v names=%v", src, names)
	}

	onlyBrowser, names, err := loadBuiltinSkillsFiltered(
		context.Background(),
		skillsDir,
		nil,
		[]string{"computer-use"},
	)
	if err != nil {
		t.Fatalf("loadBuiltinSkillsFiltered(computer-use excluded): %v", err)
	}
	if !slices.Equal(names, []string{"agent-browser"}) {
		t.Fatalf("names = %v, want [agent-browser]", names)
	}
	if _, err := onlyBrowser.LoadFrontmatter(context.Background(), "computer-use"); err == nil {
		t.Fatal("excluded computer-use skill remained loadable")
	}
}

func TestLoadBuiltinSkillsRejectsMissingRequiredSkill(t *testing.T) {
	_, _, err := loadBuiltinSkills(context.Background(), filepath.Join("..", "..", ".agents", "skills"), []string{"not-a-real-skill"})
	if err == nil {
		t.Fatal("loadBuiltinSkills succeeded for a missing required skill")
	}
}

func TestValidateConfigAllowsZeroModelsForDesktopOnboarding(t *testing.T) {
	err := validateConfig(Config{AppName: "tuka", Isolation: IsolationConfig{DatabasePath: "db", WorkspaceDir: "ws"}, HTTP: HTTPConfig{InternalAPIKey: "k"}})
	if err != nil {
		t.Fatalf("validateConfig rejected empty models during onboarding: %v", err)
	}
}

func TestSkillToolsetExposesDeclaredAdditionalTools(t *testing.T) {
	source := staticSkillSource{frontmatters: []*skill.Frontmatter{
		{Name: "other-skill", Description: "No extra tools."},
		{
			Name:        "wechat-messages",
			Description: "WeChat history.",
			Metadata:    map[string]string{additionalToolsMetadataKey: "inspect_image, missing_tool, inspect_image"},
		},
	}}
	toolset, err := newSkillToolset(context.Background(), source, []tool.Tool{
		namedTool{name: "zeta_tool"},
		namedTool{name: "inspect_image"},
		namedTool{name: "load_skill"},
	})
	if err != nil {
		t.Fatalf("newSkillToolset: %v", err)
	}
	tools, err := toolset.Tools(nil)
	if err != nil {
		t.Fatalf("Tools: %v", err)
	}
	want := []string{"list_skills", "load_skill", "load_skill_resource", "inspect_image"}
	if len(tools) != len(want) {
		t.Fatalf("tool names = %v, want %v", toolNames(tools), want)
	}
	for index, name := range want {
		if tools[index].Name() != name {
			t.Fatalf("tool %d name = %q, want %q", index, tools[index].Name(), name)
		}
	}
}

func TestSkillToolsetMergesAdditionalToolsInNameOrder(t *testing.T) {
	source := staticSkillSource{frontmatters: []*skill.Frontmatter{
		{Name: "alpha", Description: "A.", Metadata: map[string]string{additionalToolsMetadataKey: "zeta_tool"}},
		{Name: "beta", Description: "B.", Metadata: map[string]string{additionalToolsMetadataKey: "inspect_image"}},
	}}
	toolset, err := newSkillToolset(context.Background(), source, []tool.Tool{
		namedTool{name: "zeta_tool"},
		namedTool{name: "inspect_image"},
	})
	if err != nil {
		t.Fatalf("newSkillToolset: %v", err)
	}
	tools, err := toolset.Tools(nil)
	if err != nil {
		t.Fatalf("Tools: %v", err)
	}
	got := toolNames(tools)
	want := []string{"list_skills", "load_skill", "load_skill_resource", "inspect_image", "zeta_tool"}
	if !slices.Equal(got, want) {
		t.Fatalf("tool names = %v, want %v", got, want)
	}
}

func TestSkillToolsetFallsBackToAllowedTools(t *testing.T) {
	source := staticSkillSource{frontmatters: []*skill.Frontmatter{
		{Name: "wechat-messages", Description: "WeChat history.", AllowedTools: []string{"shell", "inspect_image"}},
	}}
	toolset, err := newSkillToolset(context.Background(), source, []tool.Tool{namedTool{name: "inspect_image"}})
	if err != nil {
		t.Fatalf("newSkillToolset: %v", err)
	}
	tools, err := toolset.Tools(nil)
	if err != nil {
		t.Fatalf("Tools: %v", err)
	}
	got := toolNames(tools)
	want := []string{"list_skills", "load_skill", "load_skill_resource", "inspect_image"}
	if !slices.Equal(got, want) {
		t.Fatalf("tool names = %v, want %v", got, want)
	}
}

func TestAdditionalToolHiddenUntilDeclaringSkillIsLoaded(t *testing.T) {
	source := staticSkillSource{frontmatters: []*skill.Frontmatter{
		{Name: "other-skill", Description: "Other.", Metadata: map[string]string{additionalToolsMetadataKey: "zeta_tool"}},
		{Name: "wechat-messages", Description: "WeChat history.", Metadata: map[string]string{additionalToolsMetadataKey: "inspect_image"}},
	}}
	toolset, err := newSkillToolset(context.Background(), source, []tool.Tool{
		namedTool{name: "zeta_tool"},
		namedTool{name: "inspect_image"},
	})
	if err != nil {
		t.Fatalf("newSkillToolset: %v", err)
	}
	tools, err := toolset.Tools(nil)
	if err != nil {
		t.Fatalf("Tools: %v", err)
	}
	inspect := findTool(t, tools, "inspect_image")
	processor, ok := inspect.(requestProcessor)
	if !ok {
		t.Fatalf("inspect_image type %T does not process requests", inspect)
	}

	loadSkill := findTool(t, tools, "load_skill").(functionTool)
	ctx := newTestAgentContext("invocation-1")
	beforeLoad := &model.LLMRequest{}
	if err := processor.ProcessRequest(ctx, beforeLoad); err != nil {
		t.Fatalf("ProcessRequest before load_skill: %v", err)
	}
	if _, visible := beforeLoad.Tools["inspect_image"]; visible {
		t.Fatal("inspect_image is visible before load_skill")
	}

	if _, err := loadSkill.Run(ctx, map[string]any{"name": "other-skill"}); err != nil {
		t.Fatalf("load other skill: %v", err)
	}
	afterOtherSkill := &model.LLMRequest{}
	if err := processor.ProcessRequest(ctx, afterOtherSkill); err != nil {
		t.Fatalf("ProcessRequest after other skill: %v", err)
	}
	if _, visible := afterOtherSkill.Tools["inspect_image"]; visible {
		t.Fatal("inspect_image is visible after loading an unrelated skill")
	}

	if _, err := loadSkill.Run(ctx, map[string]any{"name": "wechat-messages"}); err != nil {
		t.Fatalf("load declaring skill: %v", err)
	}
	afterDeclaringSkill := &model.LLMRequest{}
	if err := processor.ProcessRequest(ctx, afterDeclaringSkill); err != nil {
		t.Fatalf("ProcessRequest after declaring skill: %v", err)
	}
	if _, visible := afterDeclaringSkill.Tools["inspect_image"]; !visible {
		t.Fatal("inspect_image is hidden after loading wechat-messages")
	}
	if got := functionDeclarationNames(afterDeclaringSkill); !slices.Equal(got, []string{"inspect_image"}) {
		t.Fatalf("function declarations = %v, want [inspect_image]", got)
	}

	repeatedRequest := &model.LLMRequest{}
	if err := processor.ProcessRequest(ctx, repeatedRequest); err != nil {
		t.Fatalf("ProcessRequest after repeated load state: %v", err)
	}
	if got := functionDeclarationNames(repeatedRequest); !slices.Equal(got, []string{"inspect_image"}) {
		t.Fatalf("repeated function declarations = %v, want [inspect_image]", got)
	}
}

func TestFailedLoadSkillDoesNotExposeAdditionalTool(t *testing.T) {
	source := staticSkillSource{frontmatters: []*skill.Frontmatter{
		{Name: "wechat-messages", Description: "WeChat history.", Metadata: map[string]string{additionalToolsMetadataKey: "inspect_image"}},
	}}
	toolset, err := newSkillToolset(context.Background(), source, []tool.Tool{namedTool{name: "inspect_image"}})
	if err != nil {
		t.Fatalf("newSkillToolset: %v", err)
	}
	tools, err := toolset.Tools(nil)
	if err != nil {
		t.Fatalf("Tools: %v", err)
	}
	loadSkill := findTool(t, tools, "load_skill").(functionTool)
	processor := findTool(t, tools, "inspect_image").(requestProcessor)
	ctx := newTestAgentContext("invocation-failed-load")
	if _, err := loadSkill.Run(ctx, map[string]any{"name": "missing-skill"}); err == nil {
		t.Fatal("load_skill unexpectedly loaded a missing skill")
	}
	req := &model.LLMRequest{}
	if err := processor.ProcessRequest(ctx, req); err != nil {
		t.Fatalf("ProcessRequest: %v", err)
	}
	if _, visible := req.Tools["inspect_image"]; visible {
		t.Fatal("inspect_image is visible after a failed load_skill")
	}
}

func TestLoadedAdditionalToolSkillsAcceptsPersistedJSONList(t *testing.T) {
	state := testState{
		loadedAdditionalToolSkillsStateKey: []any{"wechat-messages", " other-skill ", "wechat-messages"},
	}
	loaded, err := loadedAdditionalToolSkills(state)
	if err != nil {
		t.Fatalf("loadedAdditionalToolSkills: %v", err)
	}
	if _, ok := loaded["wechat-messages"]; !ok {
		t.Fatal("persisted wechat-messages skill is missing")
	}
	if _, ok := loaded["other-skill"]; !ok {
		t.Fatal("persisted other-skill is missing")
	}
	if len(loaded) != 2 {
		t.Fatalf("loaded skills = %v, want two unique names", loaded)
	}
}

func TestAdditionalToolAppearsAndRunsAfterLoadSkillInADKLoop(t *testing.T) {
	source := staticSkillSource{frontmatters: []*skill.Frontmatter{
		{Name: "wechat-messages", Description: "WeChat history.", Metadata: map[string]string{additionalToolsMetadataKey: "inspect_image"}},
	}}
	toolset, err := newSkillToolset(context.Background(), source, []tool.Tool{namedTool{name: "inspect_image"}})
	if err != nil {
		t.Fatalf("newSkillToolset: %v", err)
	}
	fixtureModel := &additionalToolSequenceModel{}
	agentValue, err := llmagent.New(llmagent.Config{
		Name: "skill-gate-test", Model: fixtureModel, Toolsets: []tool.Toolset{toolset},
	})
	if err != nil {
		t.Fatalf("llmagent.New: %v", err)
	}
	sessions := session.InMemoryService()
	run, err := runner.New(runner.Config{
		AppName: "skill-gate-test", Agent: agentValue,
		SessionService: sessions, AutoCreateSession: true,
	})
	if err != nil {
		t.Fatalf("runner.New: %v", err)
	}
	for _, runErr := range run.Run(
		context.Background(), "user", "session",
		genai.NewContentFromText("inspect a WeChat image", genai.RoleUser), agent.RunConfig{},
	) {
		if runErr != nil {
			t.Fatal(runErr)
		}
	}
	restoredToolset, err := newSkillToolset(context.Background(), source, []tool.Tool{namedTool{name: "inspect_image"}})
	if err != nil {
		t.Fatalf("restore newSkillToolset: %v", err)
	}
	restoredAgent, err := llmagent.New(llmagent.Config{
		Name: "skill-gate-test", Model: fixtureModel, Toolsets: []tool.Toolset{restoredToolset},
	})
	if err != nil {
		t.Fatalf("restore llmagent.New: %v", err)
	}
	restoredRun, err := runner.New(runner.Config{
		AppName: "skill-gate-test", Agent: restoredAgent,
		SessionService: sessions, AutoCreateSession: true,
	})
	if err != nil {
		t.Fatalf("restore runner.New: %v", err)
	}
	for _, runErr := range restoredRun.Run(
		context.Background(), "user", "session",
		genai.NewContentFromText("start a new turn", genai.RoleUser), agent.RunConfig{},
	) {
		if runErr != nil {
			t.Fatal(runErr)
		}
	}
	for _, runErr := range restoredRun.Run(
		context.Background(), "user", "new-session",
		genai.NewContentFromText("start a separate session", genai.RoleUser), agent.RunConfig{},
	) {
		if runErr != nil {
			t.Fatal(runErr)
		}
	}

	want := [][]string{
		{"list_skills", "load_skill", "load_skill_resource"},
		{"list_skills", "load_skill", "load_skill_resource", "inspect_image"},
		{"list_skills", "load_skill", "load_skill_resource", "inspect_image"},
		{"list_skills", "load_skill", "load_skill_resource", "inspect_image"},
		{"list_skills", "load_skill", "load_skill_resource"},
	}
	if len(fixtureModel.declarations) != len(want) {
		t.Fatalf("model requests = %d, want %d: %v", len(fixtureModel.declarations), len(want), fixtureModel.declarations)
	}
	for index := range want {
		if !slices.Equal(fixtureModel.declarations[index], want[index]) {
			t.Fatalf("request %d declarations = %v, want %v", index+1, fixtureModel.declarations[index], want[index])
		}
	}
	if len(fixtureModel.instructions) != len(want) {
		t.Fatalf("system instructions = %d, want %d", len(fixtureModel.instructions), len(want))
	}
	for index := 1; index < len(fixtureModel.instructions); index++ {
		if fixtureModel.instructions[index] != fixtureModel.instructions[0] {
			t.Fatalf("system instruction changed between requests 1 and %d", index+1)
		}
	}
}

func TestAdditionalToolMetadataParsing(t *testing.T) {
	content := []byte("---\nname: sample-vision\ndescription: Vision helper\nmetadata:\n  adk_additional_tools: inspect_image\n---\nUse inspect_image.\n")
	frontmatter, _, err := skill.ParseBytes(content)
	if err != nil {
		t.Fatalf("parse sample skill: %v", err)
	}
	if !slices.Contains(additionalToolNames(frontmatter), "inspect_image") {
		t.Fatalf("adk_additional_tools = %q, want inspect_image", frontmatter.Metadata[additionalToolsMetadataKey])
	}
}

type namedTool struct{ name string }

func (t namedTool) Name() string        { return t.name }
func (t namedTool) Description() string { return t.name }
func (t namedTool) IsLongRunning() bool { return false }
func (t namedTool) Declaration() *genai.FunctionDeclaration {
	return &genai.FunctionDeclaration{Name: t.name, Description: t.name}
}
func (t namedTool) Run(agent.Context, any) (map[string]any, error) {
	return map[string]any{"name": t.name}, nil
}
func (t namedTool) ProcessRequest(_ agent.Context, req *model.LLMRequest) error {
	return toolutils.PackTool(req, t)
}

type testAgentContext struct {
	agent.ContextMock
	invocationID string
	state        testState
}

func (c *testAgentContext) InvocationID() string { return c.invocationID }
func (c *testAgentContext) ReadonlyState() session.ReadonlyState {
	return c.state
}
func (c *testAgentContext) State() session.State { return c.state }

func newTestAgentContext(invocationID string) *testAgentContext {
	return &testAgentContext{invocationID: invocationID, state: make(testState)}
}

type testState map[string]any

func (s testState) Get(key string) (any, error) {
	value, ok := s[key]
	if !ok {
		return nil, session.ErrStateKeyNotExist
	}
	return value, nil
}

func (s testState) Set(key string, value any) error {
	s[key] = value
	return nil
}

func (s testState) All() iter.Seq2[string, any] {
	return func(yield func(string, any) bool) {
		for key, value := range s {
			if !yield(key, value) {
				return
			}
		}
	}
}

func toolNames(tools []tool.Tool) []string {
	names := make([]string, 0, len(tools))
	for _, candidate := range tools {
		names = append(names, candidate.Name())
	}
	return names
}

func findTool(t *testing.T, tools []tool.Tool, name string) tool.Tool {
	t.Helper()
	for _, candidate := range tools {
		if candidate.Name() == name {
			return candidate
		}
	}
	t.Fatalf("tool %q not found in %v", name, toolNames(tools))
	return nil
}

func functionDeclarationNames(req *model.LLMRequest) []string {
	if req.Config == nil {
		return nil
	}
	var names []string
	for _, candidate := range req.Config.Tools {
		for _, declaration := range candidate.FunctionDeclarations {
			names = append(names, declaration.Name)
		}
	}
	return names
}

type additionalToolSequenceModel struct {
	calls        int
	declarations [][]string
	instructions []string
}

func (*additionalToolSequenceModel) Name() string { return "additional-tool-sequence" }

func (m *additionalToolSequenceModel) GenerateContent(_ context.Context, req *model.LLMRequest, _ bool) iter.Seq2[*model.LLMResponse, error] {
	m.calls++
	m.declarations = append(m.declarations, functionDeclarationNames(req))
	var instruction strings.Builder
	if req.Config != nil && req.Config.SystemInstruction != nil {
		for _, part := range req.Config.SystemInstruction.Parts {
			if part != nil {
				instruction.WriteString(part.Text)
			}
		}
	}
	m.instructions = append(m.instructions, instruction.String())
	call := m.calls
	return func(yield func(*model.LLMResponse, error) bool) {
		switch call {
		case 1:
			yield(&model.LLMResponse{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{
				FunctionCall: &genai.FunctionCall{ID: "load-1", Name: "load_skill", Args: map[string]any{"name": "wechat-messages"}},
			}}}}, nil)
		case 2:
			yield(&model.LLMResponse{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{
				FunctionCall: &genai.FunctionCall{ID: "inspect-1", Name: "inspect_image", Args: map[string]any{}},
			}}}}, nil)
		default:
			yield(&model.LLMResponse{
				Content: genai.NewContentFromText("done", genai.RoleModel), TurnComplete: true,
			}, nil)
		}
	}
}

type staticSkillSource struct {
	frontmatters []*skill.Frontmatter
}

func (s staticSkillSource) ListFrontmatters(context.Context) ([]*skill.Frontmatter, error) {
	return s.frontmatters, nil
}

func (s staticSkillSource) LoadFrontmatter(_ context.Context, name string) (*skill.Frontmatter, error) {
	for _, frontmatter := range s.frontmatters {
		if frontmatter.Name == name {
			return frontmatter, nil
		}
	}
	return nil, skill.ErrSkillNotFound
}

func (s staticSkillSource) LoadInstructions(context.Context, string) (string, error) {
	return "instructions", nil
}

func (s staticSkillSource) ListResources(context.Context, string, string) ([]string, error) {
	return nil, nil
}

func (s staticSkillSource) LoadResource(context.Context, string, string) (io.ReadCloser, error) {
	return nil, skill.ErrResourceNotFound
}
