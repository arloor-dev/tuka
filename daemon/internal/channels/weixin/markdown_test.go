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

func TestSplitMarkdownByImages(t *testing.T) {
	md := strings.Join([]string{
		"前文",
		"",
		"`![inline](https://example.com/inline.png)`",
		"```md",
		"![fenced](https://example.com/fenced.png)",
		"```",
		"![一](https://example.com/a.png)",
		"中段 ![一](https://example.com/a.png) 重复图",
		"![二](<https://example.com/b.png>)",
		"后文",
	}, "\n")
	segments := splitMarkdownByImages(md)
	var order []string
	for _, seg := range segments {
		if seg.image != "" {
			order = append(order, "IMG:"+seg.image)
		} else if strings.TrimSpace(seg.text) != "" {
			order = append(order, "TXT")
		}
	}
	got := strings.Join(order, ",")
	want := "TXT,IMG:https://example.com/a.png,TXT,IMG:https://example.com/b.png,TXT"
	if got != want {
		t.Fatalf("segments order = %q, want %q", got, want)
	}
	joined := ""
	for _, seg := range segments {
		joined += seg.text
	}
	if !strings.Contains(joined, "`![inline](https://example.com/inline.png)`") ||
		!strings.Contains(joined, "![fenced](https://example.com/fenced.png)") {
		t.Fatalf("code samples must be preserved in text segments: %q", joined)
	}
	if !strings.Contains(joined, "中段") || !strings.Contains(joined, "重复图") {
		t.Fatalf("text around duplicate image must be preserved: %q", joined)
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
