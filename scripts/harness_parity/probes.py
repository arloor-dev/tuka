"""Test-only observations in a disposable copy. Never patch the working tree."""
from pathlib import Path

# (package/file, exact parent test, insertion anchor, Go observations).
# Values must be synthetic, not request/session dumps. Parent test assertions
# continue to run. A missing/ambiguous anchor is a baseline change.
PROBES = {
    "text": [
        ("api/harness_text", "TestHarnessText", "if finals != 1",
         """traceHarness(t,"answer",map[string]any{"calls":b.calls,"finals":finals,"tool_calls":calls,"bytes":size})"""),
        ("api/session_runs_fixture", "TestSessionRunQueueClients", 't.Run("Q04_empty',
         '''traceHarness(t, "completed", map[string]any{"turns":n,"extra":len(calls)})'''),
    ],
    "tools": [
        ("model/provider/openairesponses/backend_apply_patch", "TestOAuthApplyPatchRunsAndReplaysInBoundWorkspace",
         'if got := requests.Load(); got != 2', '''
         data, err := os.ReadFile(filepath.Join(project,"hello.txt"))
         if err != nil { t.Fatal(err) }
         traceHarness(t, "patch", map[string]any{"requests":requests.Load(),"bytes":len(data),"edits":strings.Count(string(data),"你好")})'''),
        ("model/provider/openairesponses/backend_apply_patch", "TestOAuthMixedToolResultReplay", 'if len(items) != 4',
         '''traceHarness(t, "results", map[string]any{"first":items[2].OfCustomToolCallOutput.CallID, "second":items[3].OfFunctionCallOutput.CallID.Value})'''),
        ("model/provider/gemini/gemini", "TestSignedPartBoundariesSurviveStreamReplay", "if len(parts) != 6",
         '''for i,p := range parts { traceHarness(t, "part", map[string]any{"studio":studio,"index":i,"signature":string(p.ThoughtSignature),"thought":p.Thought,"empty":p.Text==""}) }'''),
    ],
    "reset": [
        ("api/stream_retry_e2e", "TestStreamRetryRetractsPreviewEndToEnd", "if failedPartial == nil",
         '''for i := range projected { v:=projected[i]
         if v.Author=="user" {continue}
         kind:="answer"
         if v.Reset { kind="reset" } else if v.Partial { kind="preview" }
         size:=0
         for _,p:=range v.Parts {size+=len(p.Text)}
         traceHarness(t,kind,map[string]any{"bytes":size,"same_response":v.ResponseID==failedPartial.ResponseID})
         }'''),
    ],
    "steer": [
        ("api/questions_bridge", "TestQuestionReservationLosesToQueuedSteer", "if got := steer.Drain",
         '''traceHarness(t,"reservation",map[string]any{"interrupted":context.Cause(ctx)==hitl.ErrSteerInterrupted})'''),
        ("api/questions_bridge", "TestQuestionReservationLosesToQueuedSteer", 't.Fatal("lost the winning steer")',
         '''t.Fatal("lost the winning steer")
         } else {
         traceHarness(t,"drain",map[string]any{"count":len(got),"same":got[0].ID==msg.ID})''', True),
    ],
    "question": [
        ("api/questions_restart", "TestQuestionRecoverySQLiteCheckpoint", "if m.calls != 1",
         '''traceHarness(t,"checkpoint",map[string]any{"parallel":parallel,"round":round,"calls":m.calls,"asked":asks,"resumed":resumed,"siblings":siblings,"pending":confirmationID!="","finished":finished})'''),
    ],
    "compact": [
        ("model/adkbridge/compaction", "TestFullRewriteCacheSafeForkMatchesMainPrefixAndHostedTools",
         "if !sawSummaryInMain", '''
         traceHarness(t,"fork",map[string]any{"tools":len(sumReq.Tools),"hosted":len(sumReq.HostedTools),"same_key":sumReq.PromptCacheKey==mainReq.PromptCacheKey,"live":sawLiveHead,"disabled":sumReq.ToolChoice==tukamodel.ToolChoiceNone})
         traceHarness(t,"resume",map[string]any{"summary":sawSummaryInMain,"live":sawLiveHeadInMain,"old":sawOldTurnInMain})'''),
        ("model/adkbridge/bridge", "TestBridgeUsesPrivacySafeStableSessionModelAgentPromptCacheKey",
         'if promptCacheKey(otherAgent', '''
         traceHarness(t,"identity",map[string]any{"shared_agent":promptCacheKey(otherAgent,"fixture-model")==key, "shared_session":promptCacheKey(other,"fixture-model")==key})'''),
    ],
    "detached": [
        ("api/async_tasks", "TestAsyncReceiptInTurnDeliveryAndFork", "// Finish the task while idle",
         '''traceHarness(t,"receipt",map[string]any{"calls":b.calls,"cards":len(views),"finished":views[0].Finished!=0})'''),
        ("api/async_tasks", "TestAsyncReceiptInTurnDeliveryAndFork", "// On the next user turn",
         '''snapshot:=m.Snapshot(o)
         traceHarness(t,"idle",map[string]any{"calls":b.calls,"cards":len(snapshot),"finished":snapshot[0].Finished!=0,"same":snapshot[0].ID==views[0].ID})'''),
        ("api/async_tasks", "TestAsyncReceiptInTurnDeliveryAndFork", "// Verify both SQLite",
         '''traceHarness(t,"next",map[string]any{"calls":b.calls,"notices":notices,"acks":acks})'''),
    ],
}

HELPER = '''
import ("testing";"encoding/json")
func traceHarness(t *testing.T, kind string, payload map[string]any) {
 t.Helper()
 b,err:=json.Marshal(payload)
 if err!=nil { t.Fatal(err) }
 t.Logf("HARNESS_V1 %s %s",kind,b)
}
'''


def inject(root: Path):
    (root / "api/harness_text_test.go").write_text(TEXT)
    for probes in PROBES.values():
        for file, test, needle, obs, *replace in probes:
            path = root / (file + "_test.go")
            code = path.read_text()
            start = code.index("func " + test + "(")
            end = code.index("\n}", start)
            body = code[start:end]
            if body.count(needle) != 1:
                raise ValueError(f"{file}/{test}: review probe anchor")
            body = body.replace(needle, obs + "\n" + ("" if replace else needle))
            path.write_text(code[:start] + body + code[end:])
            (path.parent / "harness_probe_test.go").write_text(
                code[code.index("package "):].splitlines()[0] + "\n" + HELPER)

PROBES.update({
    "repair": [
        ("model/adkbridge/bridge","TestNormalizeToolHistoryParallelRepair","if string(before)",
         '''traceHarness(t,"repair",map[string]any{"events":len(got),"same":string(before)==string(after),"missing":got[1].Parts[2].FunctionResponse.ID,"aborted":got[1].Parts[2].FunctionResponse.Response["error"]==abortedToolCallMessage})'''),
        ("model/adkbridge/bridge","TestNormalizeToolHistoryLateAndCurrentResults","if len(got) < 3",
         '''traceHarness(t,"orphan",map[string]any{"native":native,"events":len(got),"label":got[2].Parts[0].FunctionCall==nil})'''),
    ],
    "abort":[
        ("model/resilience/retry","TestRetryBackendHonorsCancellationDuringBackoff","if contracts.CodeOf(err)",
         '''traceHarness(t,"cancel",map[string]any{"cancelled":contracts.CodeOf(err)==contracts.ErrCancelled,"calls":fixture.calls})'''),
    ],
    "continuation":[
        ("api/empty_continuation","TestResponsesEmptyContinuation","<-inputs // initial",
         '''traceHarness(t,"empty",map[string]any{"side":tc.side,"empty":tc.empty,"calls":calls.Load(),"tools":tools.Load(),"outcome":st.Outcome})'''),
        ("api/doubao_continuation","TestDoubaoSearchContinuation","if e != nil || st.Outcome != want",
         '''traceHarness(t,"search",map[string]any{"name":tc.name,"calls":calls.Load(),"outcome":st.Outcome})'''),
    ],
    "budget":[
        ("model/adkbridge/compaction","TestF2ThresholdBoundaries","if sum.calls != tc.wantCalls",
         '''traceHarness(t,"threshold",map[string]any{"calls":sum.calls,"budget":budget,"threshold":tc.threshold})'''),
    ],
    "post_write":[
        ("model/adkbridge/compaction","TestF7PostWriteCallbackFailureDoesNotDuplicateCheckpoint","if checkpoints != 1",
         '''traceHarness(t,"reload",map[string]any{"calls":sum.calls,"callback":cbCalls,"checkpoints":checkpoints,"error":gotErr!=nil})'''),
    ],
    "branch":[
        ("model/adkbridge/compaction","TestFullRewriteSummarizesOnlyTheSelectedBranch","if !slices.ContainsFunc(sumMessages",
         '''traceHarness(t,"branch",map[string]any{"branch":selectedBranch,"live":slices.ContainsFunc(sumMessages,func(m tukamodel.Message)bool{return strings.Contains(m.Content,"live head")}),"sibling":slices.ContainsFunc(sumMessages,func(m tukamodel.Message)bool{return strings.Contains(m.Content,"excluded branch text")})})'''),
    ],
})

TEXT = '''
package api

import (
    "testing"
    "github.com/arloor/tuka/daemon/internal/agentapp"
    "github.com/arloor/tuka/daemon/internal/model/adkbridge"
    "google.golang.org/adk/v2/agent"
    "google.golang.org/adk/v2/runner"
    "google.golang.org/adk/v2/session"
    "google.golang.org/genai"
)
func TestHarnessText(t *testing.T) {
    b:=&metadataLoopBackend{}
    a,err:=agentapp.New(agentapp.Config{Model:&adkbridge.Bridge{Backend:b,DefaultModel:"fixture"}})
    if err!=nil {t.Fatal(err)}
    r,err:=runner.New(runner.Config{Agent:a,AppName:"fixture",SessionService:session.InMemoryService(),AutoCreateSession:true})
    if err!=nil {t.Fatal(err)}
    finals,calls,size:=0,0,0
    for e,err:=range r.Run(t.Context(),"owner","fixed",genai.NewContentFromText("test",genai.RoleUser),agent.RunConfig{}) {
        if err!=nil {t.Fatal(err)}
        if e.Partial || e.Content==nil {continue}
        if e.IsFinalResponse(){finals++}
        for _,p:=range e.Content.Parts {
            if p.FunctionCall!=nil {calls++}
            size+=len(p.Text)
        }
    }
    if finals != 1 || calls!=0 || size!=4 || b.calls!=1 {t.Fatal("text turn")}
}
'''
