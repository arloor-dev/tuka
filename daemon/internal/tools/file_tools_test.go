package tools

import (
	"context"
	"encoding/json"
	"errors"
	"os"
	"os/exec"
	"path/filepath"
	"reflect"
	"runtime"
	"strings"
	"testing"
	"time"

	"google.golang.org/genai"
)

func newTestFileService(t *testing.T) (*FileService, string) {
	t.Helper()
	workspace := t.TempDir()
	service, err := NewFileService(FileServiceConfig{WorkingDirectory: workspace})
	if err != nil {
		t.Fatalf("NewFileService: %v", err)
	}
	return service, workspace
}

func TestFileServiceUsesBundledRipgrepWithoutPATH(t *testing.T) {
	if os.Getenv("TUKA_TEST_BUNDLED_RG") == "1" {
		service, workspace := newTestFileService(t)
		executable, err := os.Executable()
		if err != nil {
			t.Fatal(err)
		}
		if filepath.Dir(service.ripgrepExecutable) != filepath.Dir(executable) {
			t.Fatalf("ripgrep resolved outside bundle: %s", service.ripgrepExecutable)
		}
		writeTestFile(t, filepath.Join(workspace, "sample.txt"), "bundled ripgrep works\n")
		result, err := service.Grep(context.Background(), GrepInput{Pattern: "bundled ripgrep", OutputMode: "content"})
		if err != nil || !strings.Contains(result.Content, "bundled ripgrep works") {
			t.Fatalf("Grep without PATH: %+v, %v", result, err)
		}
		if _, err := NewFileService(FileServiceConfig{
			WorkingDirectory: workspace, RipgrepExecutable: filepath.Join(workspace, "missing-rg"),
		}); err == nil {
			t.Fatal("explicit invalid ripgrep override must not silently use bundled binary")
		}
		return
	}

	rgPath, err := exec.LookPath("rg")
	if err != nil {
		t.Fatal(err)
	}
	executable, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	suffix := ""
	if runtime.GOOS == "windows" {
		suffix = ".exe"
	}
	bundle := t.TempDir()
	helper := filepath.Join(bundle, "file-tools-test"+suffix)
	for source, destination := range map[string]string{
		executable: helper,
		rgPath:     filepath.Join(bundle, "rg"+suffix),
	} {
		data, err := os.ReadFile(source)
		if err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(destination, data, 0o700); err != nil {
			t.Fatal(err)
		}
	}
	t.Setenv("PATH", t.TempDir())
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, helper, "-test.run=^TestFileServiceUsesBundledRipgrepWithoutPATH$")
	cmd.Env = append(os.Environ(), "TUKA_TEST_BUNDLED_RG=1")
	if output, err := cmd.CombinedOutput(); err != nil {
		t.Fatalf("bundled file tool subprocess failed: %v\n%s", err, output)
	}
}

func writeTestFile(t *testing.T, path, content string) {
	t.Helper()
	if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(path, []byte(content), 0o600); err != nil {
		t.Fatal(err)
	}
}

func fileIntPointer(value int) *int    { return &value }
func fileBoolPointer(value bool) *bool { return &value }

type fileIdentityTestContext struct {
	context.Context
	userID    string
	sessionID string
}

func (c fileIdentityTestContext) UserID() string    { return c.userID }
func (c fileIdentityTestContext) SessionID() string { return c.sessionID }

func TestReadSupportsPagingTailAndLimits(t *testing.T) {
	service, workspace := newTestFileService(t)
	path := filepath.Join(workspace, "sample.txt")
	writeTestFile(t, path, "alpha\nbeta\ngamma\ndelta\n")

	page, err := service.Read(context.Background(), ReadInput{
		Path: "sample.txt", LineOffset: fileIntPointer(2), NLines: fileIntPointer(2),
	})
	if err != nil {
		t.Fatalf("Read page: %v", err)
	}
	if page.Content != "2\tbeta\n3\tgamma" || page.TotalLines != 4 || page.LineCount != 2 {
		t.Fatalf("page = %#v", page)
	}

	tail, err := service.Read(context.Background(), ReadInput{
		Path: path, LineOffset: fileIntPointer(-2), NLines: fileIntPointer(1),
	})
	if err != nil {
		t.Fatalf("Read tail: %v", err)
	}
	if tail.Content != "3\tgamma" {
		t.Fatalf("tail content = %q", tail.Content)
	}

	longLines := strings.Repeat(strings.Repeat("界", MaxReadLineLength+10)+"\n", 80)
	writeTestFile(t, filepath.Join(workspace, "large.txt"), longLines)
	large, err := service.Read(context.Background(), ReadInput{Path: "large.txt"})
	if err != nil {
		t.Fatalf("Read large: %v", err)
	}
	if !large.Truncated || len(large.Content) > MaxReadBytes || !strings.Contains(large.Message, "bytes reached") {
		t.Fatalf("large result not bounded: bytes=%d result=%#v", len(large.Content), large)
	}
}

func TestReadRejectsSensitiveMediaAndBinaryFiles(t *testing.T) {
	service, workspace := newTestFileService(t)
	writeTestFile(t, filepath.Join(workspace, ".env"), "TOKEN=secret\n")
	writeTestFile(t, filepath.Join(workspace, "image.dat"), "\x89PNG\r\n\x1a\nrest")
	writeTestFile(t, filepath.Join(workspace, "blob.bin"), "plain-looking binary")
	writeTestFile(t, filepath.Join(workspace, "bm-notes.txt"), "BM25 algorithm notes are text\n")
	validBMPHeader := []byte{'B', 'M', 14, 0, 0, 0, 0, 0, 0, 0, 14, 0, 0, 0}
	if err := os.WriteFile(filepath.Join(workspace, "valid-bmp.dat"), validBMPHeader, 0o600); err != nil {
		t.Fatal(err)
	}
	writeTestFile(t, filepath.Join(workspace, ".env.example"), "TOKEN=example\n")

	for _, test := range []struct {
		path string
		code ErrorCode
	}{
		{path: ".env", code: ErrorPermissionDenied},
		{path: "image.dat", code: ErrorUnsupportedMedia},
		{path: "valid-bmp.dat", code: ErrorUnsupportedMedia},
		{path: "blob.bin", code: ErrorUnsupportedEncoding},
	} {
		_, err := service.Read(context.Background(), ReadInput{Path: test.path})
		if code, ok := ErrorCodeOf(err); !ok || code != test.code {
			t.Fatalf("Read(%q) error = %v, code = %q", test.path, err, code)
		}
	}
	if _, err := service.Read(context.Background(), ReadInput{Path: ".env.example"}); err != nil {
		t.Fatalf("Read template: %v", err)
	}
	if result, err := service.Read(context.Background(), ReadInput{Path: "bm-notes.txt"}); err != nil || !strings.Contains(result.Content, "BM25") {
		t.Fatalf("Read BM-prefixed text = %#v, %v", result, err)
	}
}

func TestWriteCreatesParentsAppendsAndEditIsExact(t *testing.T) {
	service, workspace := newTestFileService(t)
	created, err := service.Write(context.Background(), WriteInput{
		Path: "nested/file.txt", Content: "first\r\nsecond\r\n",
	})
	if err != nil {
		t.Fatalf("Write: %v", err)
	}
	if created.BytesWritten != len("first\r\nsecond\r\n") {
		t.Fatalf("write output = %#v", created)
	}
	if _, err := service.Write(context.Background(), WriteInput{
		Path: "nested/file.txt", Content: "third\r\n", Mode: "append",
	}); err != nil {
		t.Fatalf("Append: %v", err)
	}

	if _, err := service.Read(context.Background(), ReadInput{Path: "nested/file.txt"}); err != nil {
		t.Fatalf("Read before edit: %v", err)
	}
	edited, err := service.Edit(context.Background(), EditInput{
		Path: "nested/file.txt", OldString: "second\n", NewString: "changed\n",
	})
	if err != nil {
		t.Fatalf("Edit: %v", err)
	}
	if edited.Replacements != 1 {
		t.Fatalf("edit output = %#v", edited)
	}
	raw, err := os.ReadFile(filepath.Join(workspace, "nested", "file.txt"))
	if err != nil {
		t.Fatal(err)
	}
	if string(raw) != "first\r\nchanged\r\nthird\r\n" {
		t.Fatalf("edited content = %q", raw)
	}

	writeTestFile(t, filepath.Join(workspace, "duplicates.txt"), "same same")
	if _, err := service.Read(context.Background(), ReadInput{Path: "duplicates.txt"}); err != nil {
		t.Fatalf("Read duplicates: %v", err)
	}
	_, err = service.Edit(context.Background(), EditInput{
		Path: "duplicates.txt", OldString: "same", NewString: "new",
	})
	if code, ok := ErrorCodeOf(err); !ok || code != ErrorInvalidArgument || !strings.Contains(err.Error(), "not unique") {
		t.Fatalf("non-unique edit error = %v", err)
	}
	result, err := service.Edit(context.Background(), EditInput{
		Path: "duplicates.txt", OldString: "same", NewString: "new", ReplaceAll: true,
	})
	if err != nil || result.Replacements != 2 {
		t.Fatalf("replace all = %#v, %v", result, err)
	}
}

func TestWriteAndEditRejectSensitiveFiles(t *testing.T) {
	service, workspace := newTestFileService(t)
	envPath := filepath.Join(workspace, ".env")
	keyPath := filepath.Join(workspace, "id_ed25519")
	writeTestFile(t, envPath, "TOKEN=original\n")
	writeTestFile(t, keyPath, "private-key-material\n")

	if _, err := service.Write(context.Background(), WriteInput{Path: ".env", Content: "TOKEN=destroyed\n"}); err == nil {
		t.Fatal("sensitive Write unexpectedly succeeded")
	} else if code, ok := ErrorCodeOf(err); !ok || code != ErrorPermissionDenied {
		t.Fatalf("sensitive Write error = %v", err)
	}
	if _, err := service.Edit(context.Background(), EditInput{Path: "id_ed25519", OldString: "private", NewString: "broken"}); err == nil {
		t.Fatal("sensitive Edit unexpectedly succeeded")
	} else if code, ok := ErrorCodeOf(err); !ok || code != ErrorPermissionDenied {
		t.Fatalf("sensitive Edit error = %v", err)
	}
	for path, expected := range map[string]string{envPath: "TOKEN=original\n", keyPath: "private-key-material\n"} {
		raw, err := os.ReadFile(path)
		if err != nil || string(raw) != expected {
			t.Fatalf("protected file %s = %q, %v", path, raw, err)
		}
	}
}

func TestEditRejectsStaleReadAndAtomicallyReplaces(t *testing.T) {
	service, workspace := newTestFileService(t)
	path := filepath.Join(workspace, "atomic.txt")
	writeTestFile(t, path, "before target after\n")
	if err := os.Chmod(path, 0o640); err != nil {
		t.Fatal(err)
	}
	if _, err := service.Read(context.Background(), ReadInput{Path: "atomic.txt"}); err != nil {
		t.Fatal(err)
	}
	writeTestFile(t, path, "externally changed; before target after\n")
	_, err := service.Edit(context.Background(), EditInput{Path: "atomic.txt", OldString: "target", NewString: "replacement"})
	if code, ok := ErrorCodeOf(err); !ok || code != ErrorInvalidArgument || !strings.Contains(err.Error(), "modified since") {
		t.Fatalf("stale Edit error = %v", err)
	}
	if _, err := service.Read(context.Background(), ReadInput{Path: "atomic.txt"}); err != nil {
		t.Fatal(err)
	}
	beforeInfo, err := os.Stat(path)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := service.Edit(context.Background(), EditInput{Path: "atomic.txt", OldString: "target", NewString: "replacement"}); err != nil {
		t.Fatalf("fresh Edit: %v", err)
	}
	afterInfo, err := os.Stat(path)
	if err != nil {
		t.Fatal(err)
	}
	// NTFS file-system tunneling can preserve a replaced destination's file
	// identity even though MoveFileEx performed an atomic replacement.
	if runtime.GOOS != "windows" && os.SameFile(beforeInfo, afterInfo) {
		t.Fatal("Edit reused the original inode instead of atomically replacing it")
	}
	if afterInfo.Mode().Perm() != beforeInfo.Mode().Perm() {
		t.Fatalf("mode after Edit = %o, want original mode %o", afterInfo.Mode().Perm(), beforeInfo.Mode().Perm())
	}
	if temporary, err := filepath.Glob(filepath.Join(workspace, ".atomic.txt.edit-*")); err != nil || len(temporary) != 0 {
		t.Fatalf("temporary edit files = %#v, %v", temporary, err)
	}
}

func TestEditReadSnapshotIsSessionScoped(t *testing.T) {
	service, workspace := newTestFileService(t)
	writeTestFile(t, filepath.Join(workspace, "scoped.txt"), "target\n")
	readerContext := fileIdentityTestContext{Context: context.Background(), userID: "user-a", sessionID: "session-a"}
	otherContext := fileIdentityTestContext{Context: context.Background(), userID: "user-b", sessionID: "session-b"}
	if _, err := service.Read(readerContext, ReadInput{Path: "scoped.txt"}); err != nil {
		t.Fatal(err)
	}
	if _, err := service.Edit(otherContext, EditInput{Path: "scoped.txt", OldString: "target", NewString: "other"}); err == nil || !strings.Contains(err.Error(), "must be read") {
		t.Fatalf("cross-session Edit error = %v", err)
	}
	if _, err := service.Edit(readerContext, EditInput{Path: "scoped.txt", OldString: "target", NewString: "updated"}); err != nil {
		t.Fatalf("same-session Edit: %v", err)
	}
}

func TestFileServiceBlocksRelativeEscapeAndDeniedDirectory(t *testing.T) {
	root := t.TempDir()
	workspace := filepath.Join(root, "workspace")
	denied := filepath.Join(root, "data")
	if err := os.MkdirAll(workspace, 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(denied, 0o700); err != nil {
		t.Fatal(err)
	}
	writeTestFile(t, filepath.Join(root, "outside.txt"), "outside")
	writeTestFile(t, filepath.Join(denied, "secret.db"), "database")
	service, err := NewFileService(FileServiceConfig{
		WorkingDirectory: workspace, DeniedDirectories: []string{denied},
	})
	if err != nil {
		t.Fatal(err)
	}
	if _, err := service.Read(context.Background(), ReadInput{Path: "../outside.txt"}); err == nil {
		t.Fatal("relative escape unexpectedly succeeded")
	}
	if _, err := service.Read(context.Background(), ReadInput{Path: filepath.Join(root, "outside.txt")}); err != nil {
		t.Fatalf("explicit absolute outside read: %v", err)
	}
	if _, err := service.Read(context.Background(), ReadInput{Path: filepath.Join(denied, "secret.db")}); err == nil {
		t.Fatal("denied read unexpectedly succeeded")
	}
	if _, err := service.Write(context.Background(), WriteInput{Path: filepath.Join(denied, "new"), Content: "x"}); err == nil {
		t.Fatal("denied write unexpectedly succeeded")
	}
}

func TestGrepAndGlobExcludeDeniedDescendants(t *testing.T) {
	workspace := t.TempDir()
	denied := filepath.Join(workspace, "nested", "protected")
	if err := os.MkdirAll(denied, 0o700); err != nil {
		t.Fatal(err)
	}
	writeTestFile(t, filepath.Join(workspace, "visible.txt"), "needle visible\n")
	writeTestFile(t, filepath.Join(denied, "secret.txt"), "needle denied\n")
	service, err := NewFileService(FileServiceConfig{
		WorkingDirectory: workspace, DeniedDirectories: []string{denied},
	})
	if err != nil {
		t.Fatal(err)
	}
	grep, err := service.Grep(context.Background(), GrepInput{
		Pattern: "needle", OutputMode: "content", IncludeIgnored: true,
	})
	if err != nil {
		t.Fatalf("Grep: %v", err)
	}
	if strings.Contains(grep.Content, "protected") || !strings.Contains(grep.Content, "visible.txt") {
		t.Fatalf("denied Grep output = %q", grep.Content)
	}
	glob, err := service.Glob(context.Background(), GlobInput{Pattern: "*.txt", IncludeIgnored: true})
	if err != nil {
		t.Fatalf("Glob: %v", err)
	}
	if containsString(glob.Files, filepath.Join("nested", "protected", "secret.txt")) || !containsString(glob.Files, "visible.txt") {
		t.Fatalf("denied Glob output = %#v", glob.Files)
	}
	args := service.grepArgs(GrepInput{Pattern: "needle"}, "files_with_matches", workspace)
	if !containsString(args, "!"+filepath.ToSlash(denied)+"/**") {
		t.Fatalf("Grep args do not prevent denied traversal: %#v", args)
	}
}

func TestGrepModesPaginationIgnoredAndSensitiveFiltering(t *testing.T) {
	service, workspace := newTestFileService(t)
	if err := os.Mkdir(filepath.Join(workspace, ".git"), 0o700); err != nil {
		t.Fatal(err)
	}
	writeTestFile(t, filepath.Join(workspace, ".gitignore"), "ignored.txt\n")
	writeTestFile(t, filepath.Join(workspace, "a.txt"), "Needle one\ncontext\nneedle two\n")
	writeTestFile(t, filepath.Join(workspace, "b.txt"), "needle three\n")
	writeTestFile(t, filepath.Join(workspace, "ignored.txt"), "needle ignored\n")
	writeTestFile(t, filepath.Join(workspace, ".env"), "needle secret\n")

	files, err := service.Grep(context.Background(), GrepInput{Pattern: "needle", IgnoreCase: true})
	if err != nil {
		t.Fatalf("Grep files: %v", err)
	}
	if strings.Contains(files.Content, ".env") || strings.Contains(files.Content, "ignored.txt") || files.NumFiles != 2 {
		t.Fatalf("files output = %#v", files)
	}

	content, err := service.Grep(context.Background(), GrepInput{
		Pattern: "needle", IgnoreCase: true, OutputMode: "content", LineNumber: fileBoolPointer(true), HeadLimit: fileIntPointer(1),
	})
	if err != nil {
		t.Fatalf("Grep content: %v", err)
	}
	if !strings.Contains(content.Content, ":1:") || !content.Truncated || !strings.Contains(content.Content, "Use offset=1") {
		t.Fatalf("content output = %#v", content)
	}

	counts, err := service.Grep(context.Background(), GrepInput{
		Pattern: "needle", IgnoreCase: true, OutputMode: "count_matches", IncludeIgnored: true,
	})
	if err != nil {
		t.Fatalf("Grep counts: %v", err)
	}
	if counts.NumMatches != 4 || strings.Contains(counts.Content, ".env") || !strings.Contains(counts.Content, "4 total occurrences across 3 files") {
		t.Fatalf("counts output = %#v", counts)
	}
	filteredCounts, err := service.Grep(context.Background(), GrepInput{
		Pattern: "needle", IgnoreCase: true, Glob: "*.txt", OutputMode: "count_matches",
	})
	if err != nil {
		t.Fatalf("Grep filtered counts: %v", err)
	}
	if filteredCounts.NumMatches != 3 || !strings.Contains(filteredCounts.Content, "3 total occurrences across 2 files") || strings.Contains(filteredCounts.Content, "ignored.txt") {
		t.Fatalf("filtered counts output = %#v", filteredCounts)
	}
}

func TestGlobSupportsBracePatternsIgnoreControlOrderingAndCap(t *testing.T) {
	service, workspace := newTestFileService(t)
	if err := os.Mkdir(filepath.Join(workspace, ".git"), 0o700); err != nil {
		t.Fatal(err)
	}
	writeTestFile(t, filepath.Join(workspace, ".gitignore"), "ignored.ts\n")
	writeTestFile(t, filepath.Join(workspace, "old.ts"), "old")
	writeTestFile(t, filepath.Join(workspace, "new.tsx"), "new")
	writeTestFile(t, filepath.Join(workspace, "ignored.ts"), "ignored")
	writeTestFile(t, filepath.Join(workspace, ".env"), "secret")
	oldTime := time.Now().Add(-time.Hour)
	if err := os.Chtimes(filepath.Join(workspace, "old.ts"), oldTime, oldTime); err != nil {
		t.Fatal(err)
	}

	result, err := service.Glob(context.Background(), GlobInput{Pattern: "*.{ts,tsx}"})
	if err != nil {
		t.Fatalf("Glob: %v", err)
	}
	if !reflect.DeepEqual(result.Files, []string{"new.tsx", "old.ts"}) {
		t.Fatalf("glob files = %#v", result.Files)
	}
	withIgnored, err := service.Glob(context.Background(), GlobInput{Pattern: "*.ts", IncludeIgnored: true})
	if err != nil {
		t.Fatalf("Glob ignored: %v", err)
	}
	if len(withIgnored.Files) != 2 || !containsString(withIgnored.Files, "ignored.ts") {
		t.Fatalf("glob ignored files = %#v", withIgnored.Files)
	}

	for index := 0; index < MaxGlobMatches+5; index++ {
		writeTestFile(t, filepath.Join(workspace, "many", time.Unix(int64(index), 0).Format("150405")+".go"), "package x")
	}
	capped, err := service.Glob(context.Background(), GlobInput{Pattern: "many/*.go"})
	if err != nil {
		t.Fatalf("Glob capped: %v", err)
	}
	if len(capped.Files) != MaxGlobMatches || !capped.Truncated || capped.TotalFound != MaxGlobMatches+5 {
		t.Fatalf("capped glob = %#v", capped)
	}
}

func TestNewFileToolsNamesAndGrepSchema(t *testing.T) {
	_, workspace := newTestFileService(t)
	tools, err := NewFileTools(FileServiceConfig{WorkingDirectory: workspace})
	if err != nil {
		t.Fatalf("NewFileTools: %v", err)
	}
	names := make([]string, 0, len(tools))
	for _, built := range tools {
		names = append(names, built.Name())
	}
	if !reflect.DeepEqual(names, []string{"Read", "Write", "Edit", "Grep", "Glob"}) {
		t.Fatalf("tool names = %#v", names)
	}
	declarer, ok := tools[3].(interface {
		Declaration() *genai.FunctionDeclaration
	})
	if !ok {
		t.Fatalf("Grep tool does not expose a declaration: %T", tools[3])
	}
	raw, err := json.Marshal(declarer.Declaration().ParametersJsonSchema)
	if err != nil {
		t.Fatal(err)
	}
	for _, field := range []string{`"-A"`, `"-B"`, `"-C"`, `"-i"`, `"-n"`, `"include_ignored"`, `"head_limit"`} {
		if !strings.Contains(string(raw), field) {
			t.Fatalf("Grep schema missing %s: %s", field, raw)
		}
	}
}

func TestFileToolsHonorCancellation(t *testing.T) {
	service, workspace := newTestFileService(t)
	writeTestFile(t, filepath.Join(workspace, "file.txt"), "value")
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	_, err := service.Read(ctx, ReadInput{Path: "file.txt"})
	if !errors.Is(err, context.Canceled) {
		t.Fatalf("Read error = %v, want cancellation", err)
	}
	_, err = service.Grep(ctx, GrepInput{Pattern: "value"})
	if !errors.Is(err, context.Canceled) {
		t.Fatalf("Grep error = %v, want cancellation", err)
	}
}

func TestGrepAndGlobRejectBroadSearchRoots(t *testing.T) {
	sandbox := t.TempDir()
	usersDir := filepath.Join(sandbox, "Users")
	fakeHome := filepath.Join(usersDir, "alice")
	projectDir := filepath.Join(fakeHome, "project")
	writeTestFile(t, filepath.Join(projectDir, "main.txt"), "needle in project\n")
	writeTestFile(t, filepath.Join(fakeHome, "note.txt"), "needle in home file\n")

	t.Setenv("HOME", fakeHome)
	t.Setenv("USERPROFILE", fakeHome)

	service, err := NewFileService(FileServiceConfig{WorkingDirectory: projectDir})
	if err != nil {
		t.Fatalf("NewFileService: %v", err)
	}

	rootDrive := filepath.VolumeName(fakeHome) + string(filepath.Separator)
	blocked := []string{fakeHome, "~", usersDir, rootDrive}
	var allowedSubdir string
	switch runtime.GOOS {
	case "windows":
		appData := filepath.Join(fakeHome, "AppData")
		roaming := filepath.Join(appData, "Roaming")
		allowedSubdir = filepath.Join(roaming, "gcloud")
		writeTestFile(t, filepath.Join(allowedSubdir, "cfg.txt"), "needle in appdata subdir\n")
		blocked = append(blocked, appData, roaming)
	case "darwin":
		library := filepath.Join(fakeHome, "Library")
		appSupport := filepath.Join(library, "Application Support")
		allowedSubdir = filepath.Join(appSupport, "demo")
		writeTestFile(t, filepath.Join(allowedSubdir, "cfg.txt"), "needle in library subdir\n")
		blocked = append(blocked, library, appSupport)
	}

	for _, target := range blocked {
		if _, grepErr := service.Grep(context.Background(), GrepInput{Pattern: "needle", Path: target}); grepErr == nil {
			t.Fatalf("Grep(%q) unexpectedly succeeded", target)
		} else {
			var te *ToolError
			if !errors.As(grepErr, &te) || te.Code != ErrorPermissionDenied || !strings.Contains(te.Detail, "broad directory") {
				t.Fatalf("Grep(%q) error = %v, want permission_denied broad directory", target, grepErr)
			}
		}
		if _, globErr := service.Glob(context.Background(), GlobInput{Pattern: "*.txt", Path: target}); globErr == nil {
			t.Fatalf("Glob(%q) unexpectedly succeeded", target)
		} else {
			var te *ToolError
			if !errors.As(globErr, &te) || te.Code != ErrorPermissionDenied || !strings.Contains(te.Detail, "broad directory") {
				t.Fatalf("Glob(%q) error = %v, want permission_denied broad directory", target, globErr)
			}
		}
	}

	// Concrete subdirectories and single files directly inside $HOME remain searchable.
	grepProject, err := service.Grep(context.Background(), GrepInput{Pattern: "needle", Path: projectDir})
	if err != nil || grepProject.NumFiles != 1 {
		t.Fatalf("Grep(projectDir) = %#v, err = %v", grepProject, err)
	}
	globProject, err := service.Glob(context.Background(), GlobInput{Pattern: "*.txt", Path: projectDir})
	if err != nil || len(globProject.Files) != 1 {
		t.Fatalf("Glob(projectDir) = %#v, err = %v", globProject, err)
	}
	grepHomeFile, err := service.Grep(context.Background(), GrepInput{Pattern: "needle", Path: filepath.Join(fakeHome, "note.txt")})
	if err != nil || grepHomeFile.NumFiles != 1 {
		t.Fatalf("Grep(home file) = %#v, err = %v", grepHomeFile, err)
	}
	if allowedSubdir != "" {
		grepSubdir, err := service.Grep(context.Background(), GrepInput{Pattern: "needle", Path: allowedSubdir})
		if err != nil || grepSubdir.NumFiles != 1 {
			t.Fatalf("Grep(%q) = %#v, err = %v", allowedSubdir, grepSubdir, err)
		}
	}
}

func containsString(values []string, target string) bool {
	for _, value := range values {
		if value == target {
			return true
		}
	}
	return false
}
