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
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/skilltoolset/skill"
	"google.golang.org/adk/v2/tool/toolutils"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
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
	toolset, err := newSkillToolset(context.Background(), builtin)
	if err != nil {
		t.Fatalf("newSkillToolset: %v", err)
	}
	tools, err := toolset.Tools(nil)
	if err != nil {
		t.Fatalf("Tools: %v", err)
	}
	want := []string{"list_skills", "load_skill", "load_skill_resource"}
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

// Prompt-cache invariant: tool declarations (including inspect_image) must stay
// identical before and after load_skill across turns and sessions.
func TestSkillLoadKeepsToolDeclarationsStable(t *testing.T) {
	source := staticSkillSource{frontmatters: []*skill.Frontmatter{
		{
			Name:        "wechat-messages",
			Description: "WeChat history.",
			Metadata:    map[string]string{"adk_additional_tools": "inspect_image"},
		},
	}}
	toolset, err := newSkillToolset(context.Background(), source)
	if err != nil {
		t.Fatalf("newSkillToolset: %v", err)
	}
	fixtureModel := &stableToolsSequenceModel{}
	agentValue, err := llmagent.New(llmagent.Config{
		Name:     "skill-stable-tools-test",
		Model:    fixtureModel,
		Tools:    []tool.Tool{namedTool{name: "inspect_image"}},
		Toolsets: []tool.Toolset{toolset},
	})
	if err != nil {
		t.Fatalf("llmagent.New: %v", err)
	}
	sessions := session.InMemoryService()
	run, err := runner.New(runner.Config{
		AppName: "skill-stable-tools-test", Agent: agentValue,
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
	for _, runErr := range run.Run(
		context.Background(), "user", "session",
		genai.NewContentFromText("start a new turn", genai.RoleUser), agent.RunConfig{},
	) {
		if runErr != nil {
			t.Fatal(runErr)
		}
	}

	want := []string{"inspect_image", "list_skills", "load_skill", "load_skill_resource"}
	if len(fixtureModel.declarations) != 4 {
		t.Fatalf("model requests = %d, want 4: %v", len(fixtureModel.declarations), fixtureModel.declarations)
	}
	for index, got := range fixtureModel.declarations {
		if !slices.Equal(got, want) {
			t.Fatalf("request %d declarations = %v, want %v", index+1, got, want)
		}
	}
	for index := 1; index < len(fixtureModel.instructions); index++ {
		if fixtureModel.instructions[index] != fixtureModel.instructions[0] {
			t.Fatalf("system instruction changed between requests 1 and %d", index+1)
		}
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

type stableToolsSequenceModel struct {
	calls        int
	declarations [][]string
	instructions []string
}

func (*stableToolsSequenceModel) Capabilities() model.Capabilities { return model.Capabilities{} }

func (*stableToolsSequenceModel) Name() string { return "stable-tools-sequence" }

func (m *stableToolsSequenceModel) GenerateContent(_ context.Context, req *model.LLMRequest, _ bool) iter.Seq2[*model.LLMResponse, error] {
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
