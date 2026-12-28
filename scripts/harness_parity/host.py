"""Paired runs of the frozen ADK binary and the Rust-backed Go host."""

import hashlib
import json
import re
import shutil
import subprocess
from pathlib import Path
from tempfile import TemporaryDirectory

from . import oracle
from .probes import PROBES, inject

SDK = "google.golang.org/adk/v2/runner"
KERNEL = "google.golang.org/adk/v2/tuka/compactionbridge/runner"
SHARED = (
    "api/harness_routes_test.go",
    "harness/kernel_wire_test.go",
    "harness/kernel_tools_test.go",
    "model/adkbridge/history_compat_test.go",
    "model/adkbridge/recorded_session_test.go",
    "model/adkbridge/recorded_wire_test.go",
    "model/adkbridge/recorded_chain_test.go",
)
WIRE = ("harness", "TestHarnessWireRoundTrip")
CODING = ("harness", "TestHarnessIsolatedCodingTurn")
HISTORY = ("model/adkbridge", "TestHarnessHistoryRepair")
MIXED = ("agentapp", "TestHarnessMixedSession")
CHANNELS = {
    "CH-001": {("channels/feishu", "TestHarnessFeishuTurn")},
    "CH-002": {("channels/weixin", "TestHarnessWeixinTurn")},
    "CH-003": {
        ("channels/feishu", "TestHarnessFeishuSchedule"),
        ("harness", "TestHarnessLocalSchedule"),
    },
}
EXTRA = {
    "WIRE-001": [
        "TestOAuthApplyPatchRunsAndReplaysInBoundWorkspace",
        "TestOpenAILocalCompactionOnWire",
    ],
    "WIRE-002": ["TestGeminiSubagentReplaysToolSignatures"],
    "WIRE-003": ["TestResponsesSubagentToolContinuation"],
    "WIRE-004": [
        "TestThirdPartyWire",
        "TestThirdPartyPromptCacheKeyNegotiation",
        "TestCatalogEffortOnWire",
        "TestChatJSONResponseFormatOnWire",
    ],
    "NET-001": [
        "TestRetryBackendHonorsCancellationDuringBackoff",
        "TestRetryBackendStopsAfterConfiguredAttempts",
        "TestRetryBackendResetsAndRetriesEstablishedStream",
        "TestRetryBackendDoesNotResetNonRetryableEstablishedStream",
        "TestRetryBackendUsesRelaxedPolicyForRateLimitedFailures",
        "TestProxyFromEnvironmentTracksRuntimeEnvChanges",
        "TestResponsesRequestTimeout",
        "TestRepetitionGuardAbortsSentenceLoopAndCancelsUpstream",
    ],
    "MODEL-001": [
        "TestChatModelSwitchEndToEnd",
        "TestIdleCompactionUsesSwitchedModelAndSharedCatalog",
        "TestSubagentModelRoutingAndFallback",
        "TestSubagentImageBudgetFollowsSelectedBridge",
        "TestCatalogBudgetRestrictsWireOutputWithoutShrinkingInputWindow",
    ],
    "TOOL-001": [
        "TestHarnessIsolatedCodingTurn",
        "TestNewFileToolsNamesAndGrepSchema",
        "TestSkillLoadKeepsToolDeclarationsStable",
    ],
    "TOOL-002": [
        "TestApplyPatchPreflightRejectsUnsafeOrInvalidChanges",
        "TestApplyPatchExecutionFailureRetainsAppliedPrefix",
        "TestGrepAndGlobExcludeDeniedDescendants",
        "TestWriteAndEditRejectSensitiveFiles",
        "TestEditRejectsStaleReadAndAtomicallyReplaces",
        "TestShellRunTimesOutProcessGroup",
        "TestShellRunHonorsCallerCancellation",
        "TestSteerImmediatelyKillsRealShellProcessAndPreservesPartialOutput",
    ],
    "TOOL-003": [
        "TestAsyncReceiptInTurnDeliveryAndFork",
        "TestAsyncExplicitBackgroundAndZeroDBForSync",
        "TestFetchHTMLRedirectPinnedDNSExtractionAndCache",
        "TestFetchRedirectRevalidatesDNSAndBlocksPrivateTarget",
        "TestFetchLimitsEncodingMediaAndTruncation",
        "TestDeepSeekSearchTypedErrorsAndNoSecretLeak",
    ],
    "MCP-001": [
        "TestMCPChatRoundTrip",
        "TestMCPManagementScope",
        "TestHTTPRefusalAndUnknownOutcome",
        "TestSnapshotEligibilityAndCompaction",
    ],
    "MEDIA-001": [
        "TestInspectImageRejectsOversizedFile",
        "TestInspectImageFetchesPixels",
        "TestSubagentEphemeralVisionAndCropWorkflow",
    ],
    "DB-002": [
        "TestOfflineRoundTrip",
        "TestCredentialEnvelope",
        "TestSessionRunDispatcherLock",
    ],
    "DB-003": ["TestSessionRunStaleWriterAndLimit", "TestSessionRunRollbackCAS"],
    "RUN-001": [
        "TestSessionRunQueueAdmission",
        "TestSessionRunQuestionAndResume",
        "TestSessionRunRollbackAndVersionedDelete",
        "TestSessionRunStaleRemoteAndDowngrade",
        "TestSessionRunCrashMatrix",
        "TestSessionRunAuthorityAndTailReplay",
        "TestSessionRunConcurrent",
        "TestSessionRunCancel",
        "TestSessionRunPrecommitOutcomes",
        "TestSessionRunQueueConversionAndFairness",
        "TestSessionRunStaleEditAndPriority",
        "TestSessionRunQueueRestartBeforeCreate",
        "TestSessionRunStateSequence",
        "TestSessionRunItemActions",
    ],
    "HITL-002": [
        "TestQuestionRecoveryIncompleteBatchAndHistoryMutations",
        "TestQuestionRecoveryProcessCrashes",
        "TestQuestionRecoveryOverHTTP",
        "TestQuestionRecoverySQLiteCheckpoint",
        "TestAskUserEarlyResultWhileParallelToolIsRunning",
    ],
    "ASYNC-001": [
        "TestAsyncDeliveryCrashMatrix",
        "TestAsyncSessionBoundaries",
        "TestAsyncRevokedWhileQueued",
        "TestAsyncClientsReconnectAndStop",
        "TestAsyncLegacyPreparationIsNotDelivery",
        "TestAsyncOutputCursorsAndSanitization",
        "TestAsyncSubagentLiveEventsAndSessionProjection",
        "TestAsyncReceiptInTurnDeliveryAndFork",
        "TestSubagentModelCompletionFields",
        "TestAsyncSubagentKeepsAllScreenshots",
        "TestAsyncShellCrossTurnAndCompaction",
        "TestAsyncExplicitBackgroundAndZeroDBForSync",
    ],
    "SUB-001": [
        "TestSubagentContextIsolationAndBrowserReuse",
        "TestBrowserSubagentReceivesMidRunSteering",
        "TestBrowserSubagentStopsImmediatelyOnCancel",
        "TestBrowserSubagentCompactionPreservesEphemeralVision",
        "TestGeminiSubagentReplaysToolSignatures",
    ],
    "SUB-002": [
        "TestComputerAgentSubagentEndToEnd",
        "TestComputerSubagentRetinaCropMapsLogicalCoordsWindowsAndMacOS",
        "TestComputerSubagentEphemeralVisionAttachment",
    ],
    "SNAP-001": [
        "TestSideChatPluginInjectsBoundaryOnceAndKeepsPrefixStable",
        "TestSideChatPluginEmptyParentUsesReminder",
        "TestSkillLoadKeepsToolDeclarationsStable",
        "TestMemoryToolPermissions",
        "TestMemorySnapshotHiddenInDetails",
    ],
    "WORK-001": [
        "TestReceiptRequiresCommittedMatchingDelta",
        "TestPlanWireReplayAfterTrackedSave",
    ],
    "API-001": [
        "TestHarnessRouteBoundaries",
        "TestSessionRunAuthorityAndTailReplay",
        "TestSideChatsForkProjectionAndCascadeDelete",
        "TestSideChatBoundaryRollbackReinjects",
        "TestAsyncClientsReconnectAndStop",
        "TestSessionRenameDeleteAndUserIsolation",
        "TestSideChatManualCompactionPublishesParentIDAndPreservesProjection",
        "TestSessionRunRollbackAndVersionedDelete",
        "TestSessionRunQueue",
        "TestRunSSETerminalErrorIsPublishedAndClearedOnNextRun",
        "TestSessionRunQueueClients",
        "TestSessionRunBootstrapCapabilities",
        "TestChatModelSwitchEndToEnd",
        "TestProjectorPreservesToolTurnPartTypesAndOrder",
    ],
    "API-002": [
        "TestHarnessRouteBoundaries",
        "TestSessionRunStreamClosing",
        "TestRunEventsReturnsActivePartialStreamWithCursor",
        "TestInstanceAccess",
        "TestInternalAPIAuthentication",
        "TestCapabilitiesAndRemoteScopeIsolation",
        "TestSteerInterruptsStreamingModelAndResetsUnfinalizedPartial",
        "TestCancelRunStopsActiveRun",
        "TestCORSAndPrivateNetworkAccessHeaders",
        "TestSessionRunStaleRemoteAndDowngrade",
        "TestStreamRetryRetractsPreviewEndToEnd",
        "TestSessionRunQueueRestartBeforeCreate",
        "TestSessionRunStaleLeaseAndMissingMedia",
    ],
    "API-003": [
        "TestQuestionRecoveryIncompleteBatchAndHistoryMutations",
        "TestQuestionRecoveryProcessCrashes",
        "TestSessionRunQuestionAndResume",
        "TestSessionRunCrashMatrix",
        "TestQuestionRecoveryOverHTTP",
    ],
    "CH-001": [
        "TestPluginEmptyRuntimesImageFallbackAndQuotedHITL",
        "TestRunAgentStoresImagePartsInUserContent",
        "TestRunScheduledStreamsToOpenIDAndIsolatesSession",
        "TestScheduledSessionReservedDuringFeishuCardSetup",
        "TestSessionRunChannelRouteAndRecovery",
        "TestSharedChannelRunStatusAndCancellation",
    ],
    "CH-002": [
        "TestDeliverMarkdownAndImagesPreservesImageOrder",
        "TestPluginStaleTokenCooldownAndHITL",
        "TestWeixinGeneratedTitleSkipsHistoryAndStaleNotifications",
    ],
    "CH-003": [
        "TestSessionRunLateAndFailedSchedule",
        "TestSQLiteScheduleLifecycleAndLocalRun",
        "TestCurrentTimeServiceUsesRuntimeClockAndTimezone",
        "TestHybridScheduleRunnerLocalMirrorsEventsToRunEventsEndpoint",
    ],
    "OPS-001": [
        "TestRemoteListenerManagerHotLifecycle",
        "TestHeadlessBootstrapRestoresPersistedDefaultModelAcrossRestart",
        "TestBootstrapRelayIdentityBeforeConfiguration",
        "TestRemoteTokenRevealAndRotateReturnIndependentRelayAndLANPairingURIs",
        "TestRelayPairedManagement",
        "TestTunnelSettingsAPIAndRedaction",
        "TestSanitizeDetailRedactsRelayAccessToken",
        "TestRemovedTunnelRoutesAndRemoteScope",
        "TestSessionRunDispatcherLock",
        "TestSessionRunBootstrapCapabilities",
    ],
    "OPS-002": [
        "TestRuntimeReuseAndSearchDependencies",
        "TestRemoteAndHeadlessDefaultModelUpdateAndBroadcast",
        "TestProxyFromEnvironmentTracksRuntimeEnvChanges",
        "TestRuntimeCatalogKeepsStalePickerSnapshot",
    ],
    "OPS-003": [
        "TestMCPChatRoundTrip",
        "TestMCPManagementScope",
        "TestInspectImageOnWireWithoutAutomation",
    ],
    "TERM-001": [
        "TestTerminalShutdownDrainsHTTPBeforeCancel",
        "TestTerminalAccessAndLimits",
        "TestTerminalHTTPStream",
        "TestTerminalStreamClosure",
        "TestTerminalReplayAfterDetachedExit",
        "TestOrphanAndResume",
        "TestDetachedOverflowKeepsProcessAndFencesInput",
        "TestShellRunTimesOutProcessGroup",
        "TestShellRunHonorsCallerCancellation",
    ],
}
EXTERNAL = {"PERF-001", "PLAT-001", "CUT-001"}


def matrix():
    data = {}
    index = {}
    for path in (oracle.ROOT / "daemon/internal").rglob("*_test.go"):
        pkg = path.parent.relative_to(oracle.ROOT / "daemon/internal").as_posix()
        for name in re.findall(r"^func (Test\w+)\(", path.read_text(), re.MULTILINE):
            index.setdefault(name, set()).add(pkg)
    for line in (oracle.CRATE / "docs/GO-PARITY.md").read_text().splitlines():
        columns = line.split(" | ")
        if len(columns) != 12 or not re.match(r"\[P(0[6-9]|1[012])\]", columns[1]):
            continue
        case, suite = columns[0][2:], columns[1][1:4]
        targets = set()
        for name, source in re.findall(
            r"\[(Test\w+)\]\(\.\./\.\./\.\./daemon/internal/(.*?)\)", columns[2]
        ):
            targets.add((Path(source).parent.as_posix(), name))
        for name in EXTRA.get(case, []):
            if name not in index:
                raise ValueError(f"missing test {name}")
            targets.update((pkg, name) for pkg in index[name])
        if case.startswith("WIRE-"):
            targets.add(WIRE)
        if case == "TOOL-003":
            targets.add(MIXED)
        targets.update(CHANNELS.get(case, ()))
        if case not in EXTERNAL and not targets:
            raise ValueError("no checks for " + case)
        data.setdefault(suite, {})[case] = targets
    if sum(len(c) for c in data.values()) != 37:
        raise ValueError("host matrix changed")
    return data


def reference_test(source):
    # The old projection returns only a slice. Give the same assertion a nil
    # adapter error without changing the reference implementation.
    call = "projected, err := normalizeToolHistory(ordered, native)"
    return source.replace(KERNEL, SDK).replace(call, call + ", error(nil)")


def prepare(directory, candidate, revision=oracle.SHA, *, cross_build=False):
    if not cross_build:
        oracle.prepare_local()
    directory.mkdir()
    src = oracle.snapshot(directory, revision)
    inventory = directory / "testdata/harness/v1/routes.tsv"
    inventory.parent.mkdir(parents=True)
    shutil.copyfile(oracle.BASE / "routes.tsv", inventory)
    if candidate:
        # Overlay every current source and remove files deleted from the
        # checkout. Never copy the user's daemon binary or any local DB.
        for name in ("cmd", "internal", "adkcontextcompact"):
            shutil.rmtree(src / name)
            shutil.copytree(
                oracle.ROOT / "daemon" / name,
                src / name,
                # Keep modes but not old atimes/mtimes in temporary storage.
                copy_function=shutil.copy,
                ignore=shutil.ignore_patterns(
                    "*.db",
                    "*.log",
                    "*.exe",
                    "*.db-*",
                    "*.sqlite*",
                    ".env",
                    "__pycache__",
                ),
            )
        for name in ("go.mod", "go.sum"):
            shutil.copyfile(oracle.ROOT / "daemon" / name, src / name)
        target = directory / "crates/tuka-harness/target"
        for path in oracle.TARGET.glob("*/release/libtuka_harness_ffi.a"):
            out = target / path.relative_to(oracle.TARGET)
            out.parent.mkdir(exist_ok=True, parents=True)
            shutil.copyfile(path, out)
    else:
        for path in SHARED:
            p = src / "internal" / path
            if p.exists():
                raise ValueError("would overwrite reference code")
            p.write_text(
                reference_test((oracle.ROOT / "daemon/internal" / path).read_text())
            )
    inject(src / "internal")
    if candidate:
        path = src / "internal/api/harness_text_test.go"
        path.write_text(path.read_text().replace(SDK, KERNEL))
    env = oracle.environment(directory)
    deps = subprocess.check_output(
        ["go", "list", "-deps", "./cmd/tukad"], cwd=src, env=env, text=True
    ).splitlines()
    if (SDK in deps) == candidate or (KERNEL in deps) != candidate:
        raise ValueError("unexpected runner dependency")
    return src, env


def inputs(src):
    return {
        path.relative_to(src): oracle.sha(path)
        for folder in ("internal", "cmd", "adkcontextcompact")
        for path in (src / folder).rglob("*")
        if path.is_file()
    }


def install_channel_tests(src, candidate):
    # Keep the original queue fixtures intact. The additional tests use
    # the real app runner with a scripted model, tool and local inboxes.
    fixtures = Path(__file__).parent / "fixtures/channels"
    for name, package in (
        ("turn.go", "channeltest"),
        ("feishu_test.go", "channels/feishu"),
        ("weixin_test.go", "channels/weixin"),
        ("schedule_test.go", "harness"),
    ):
        target = src / "internal" / package / ("paired_" + name)
        target.parent.mkdir(exist_ok=True)
        code = (fixtures / name).read_text()
        with target.open("x") as out:
            out.write(code if candidate else reference_test(code))


def compare_host(suite, case_id, expected, compare, revision=oracle.SHA):
    print("ADK reference", revision, flush=True)
    suites = matrix()
    if suite not in suites and suite != "host":
        raise ValueError("unknown host suite")
    cases = {
        key: value
        for phase, rows in suites.items()
        if phase == suite or suite == "host"
        for key, value in rows.items()
        if not case_id or key == case_id
    }
    if not cases:
        raise ValueError("no matching case")
    if case_id in EXTERNAL:
        raise ValueError("this case has a separate drill, see evidence: " + case_id)
    targets = {pair for entries in PROBES.values() for pair in oracle.tests(entries)}
    for case, checks in cases.items():
        if case not in EXTERNAL:
            targets.update(checks)
    targets.update(
        [
            WIRE,
            CODING,
            HISTORY,
            ("model/adkbridge", "TestHarnessRecordedSessions"),
            ("model/adkbridge", "TestHarnessRecordedWireProfiles"),
        ]
    )
    observed = []
    channel_checks = {
        key for case in CHANNELS.keys() & cases.keys() for key in CHANNELS[case]
    }
    with TemporaryDirectory(prefix="tuka-pair-") as tmp:
        tmp = Path(tmp).resolve()
        for name in ("reference", "candidate"):
            src, env = prepare(tmp / name, name == "candidate", revision)
            if MIXED in targets:
                fixture = Path(__file__).parent / "fixtures/mixed_session_test.go"
                code = fixture.read_text()
                with (src / "internal/agentapp" / fixture.name).open("x") as out:
                    out.write(code if name == "candidate" else reference_test(code))
            if channel_checks:
                install_channel_tests(src, name == "candidate")
            before = inputs(src)
            actual = oracle.run_tests(src, env, sorted(targets))
            if inputs(src) != before:
                raise ValueError(f"{name} temporary sources changed during tests")
            exported = oracle.traces(actual)
            for seed, rows in expected.items():
                compare("BASE-001", seed, rows, exported[seed])
            print(
                f"{name} {len(targets)} exact Go tests, {len(exported)} traces, {sum(map(len, exported.values()))} observations",
                flush=True,
            )
            observed.append(actual)
        if {
            "DB-001",
            "DB-002",
            "DB-003",
            "HITL-002",
            "ASYNC-001",
            "CUT-002",
        } & cases.keys():
            from .storage import roundtrip

            roundtrip(tmp)
    for key, kind, count in (
        (WIRE, "wire", 8),
        (CODING, "coding", 2),
        (HISTORY, "history", 2),
        (MIXED, "mixed", 4096),
    ):
        if key not in targets:
            continue
        lhs, rhs = [data.get(key, []) for data in observed]
        for rows in (lhs, rhs):
            if len(rows) != count or any(name != kind for name, _ in rows):
                raise ValueError("missing observations for " + kind)
        # Lists preserve request order, explicit nulls and all batch slots.
        a, b = [[row for _, row in rows] for rows in (lhs, rhs)]
        compare(kind, "host", a, b)
        if key == MIXED:
            if any(row["trial"] != i for i, row in enumerate(a)):
                raise ValueError("missing or repeated mixed session")
            fields = (
                "turns",
                "steps",
                "events",
                "previews",
                "receipts",
                "failures",
                "unknown",
            )
            print("MIXED", {field: sum(row[field] for row in a) for field in fields})
        digest = hashlib.sha256(json.dumps(a, sort_keys=True).encode()).hexdigest()
        print("MATCH", kind, count, digest)
    for key in sorted(channel_checks):
        left, right = [data.get(key, []) for data in observed]
        for rows in (left, right):
            if len(rows) != 1 or rows[0][0] != "channel":
                raise ValueError("missing channel turn " + key[1])
        compare("channel", key[1], left[0][1], right[0][1])
        print("MATCH channel", key[1], json.dumps(left[0][1], sort_keys=True))
    for case, checks in cases.items():
        if case == "CUT-001":
            from .review import self_test

            self_test()
        elif case in EXTERNAL:
            print("SEPARATE DRILL", case)
        else:
            print("PAIRED", case, len(checks), "test contracts")
