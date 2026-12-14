package weixin

import (
	"strings"
	"testing"
)

func TestFilterMarkdown(t *testing.T) {
	input := strings.Join([]string{
		"##### 五级标题",
		"",
		"你好 *世界* 和 *world* 以及 **加粗**。",
		"",
		"行内代码 `![alt](image.png)` 和 ``*中文斜体*`` 应保留。",
		"",
		"![截图](https://example.com/a.png)",
		"",
		"```go",
		"fmt.Println(\"*保留代码*\")",
		"```",
	}, "\n")

	got := FilterMarkdown(input)
	if strings.Contains(got, "##### ") {
		t.Fatalf("H5 heading marker should be stripped: %q", got)
	}
	if !strings.Contains(got, "五级标题") {
		t.Fatalf("H5 heading content should remain: %q", got)
	}
	if strings.Contains(got, "*世界*") || !strings.Contains(got, "世界") {
		t.Fatalf("CJK italic markers should be stripped: %q", got)
	}
	if !strings.Contains(got, "*world*") {
		t.Fatalf("non-CJK italic markers should remain: %q", got)
	}
	if !strings.Contains(got, "**加粗**") {
		t.Fatalf("bold markers should remain: %q", got)
	}
	if strings.Contains(got, "![截图]") {
		t.Fatalf("inline image tag should be stripped: %q", got)
	}
	if !strings.Contains(got, "\"*保留代码*\"") {
		t.Fatalf("code fence contents must remain untouched: %q", got)
	}
	if !strings.Contains(got, "`![alt](image.png)`") || !strings.Contains(got, "``*中文斜体*``") {
		t.Fatalf("inline code contents must remain untouched: %q", got)
	}
}

func TestSplitMessageText(t *testing.T) {
	long := strings.Repeat("第一段内容。\n\n", 10) + strings.Repeat("第二段内容。\n", 10)
	chunks := SplitMessageText(long, 60)
	if len(chunks) < 2 {
		t.Fatalf("expected multiple chunks, got %d", len(chunks))
	}
	for i, c := range chunks {
		if len([]rune(c)) > 60 {
			t.Fatalf("chunk %d exceeds limit: %d", i, len([]rune(c)))
		}
	}
}
