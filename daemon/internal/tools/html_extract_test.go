package tools

import (
	"fmt"
	"net/url"
	"strings"
	"testing"

	"golang.org/x/net/html"
)

func extractTestHTML(t *testing.T, page, mode string) string {
	t.Helper()
	root, err := html.Parse(strings.NewReader(page))
	if err != nil {
		t.Fatalf("parse HTML: %v", err)
	}
	base, _ := url.Parse("https://car.example/pic/series/1.html")
	_, content := extractHTML(root, base, mode)
	return content
}

func TestExtractHTMLKeepsImagesInMarkdown(t *testing.T) {
	content := extractTestHTML(t, `<html><body><main>
<p>外观</p>
<img src="data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7" data-webp="//img.example/a/480x360.jpg" alt="家越07 [前脸]">
<img src="/photos/side(1).jpg">
<img src="//img.example/a/480x360.jpg" alt="duplicate">
<img src="https://track.example/pixel.gif" width="1" height="1">
<img src="javascript:alert(1)" alt="bad">
</main></body></html>`, "markdown")

	for _, want := range []string{
		"![家越07 前脸](https://img.example/a/480x360.jpg)",
		"![图片](https://car.example/photos/side%281%29.jpg)",
	} {
		if !strings.Contains(content, want) {
			t.Fatalf("content missing %q:\n%s", want, content)
		}
	}
	for _, unwanted := range []string{"duplicate", "pixel.gif", "javascript", "data:image"} {
		if strings.Contains(content, unwanted) {
			t.Fatalf("content contains %q:\n%s", unwanted, content)
		}
	}
}

func TestExtractHTMLOmitsImagesInTextModeAndCapsMarkdown(t *testing.T) {
	var page strings.Builder
	page.WriteString("<html><body><main><p>gallery</p>")
	for index := range maxExtractedImages + 5 {
		fmt.Fprintf(&page, `<img src="https://img.example/%d.jpg">`, index)
	}
	page.WriteString("</main></body></html>")

	if text := extractTestHTML(t, page.String(), "text"); strings.Contains(text, "img.example") {
		t.Fatalf("text mode kept images:\n%s", text)
	}
	markdown := extractTestHTML(t, page.String(), "markdown")
	if got := strings.Count(markdown, "!["); got != maxExtractedImages {
		t.Fatalf("markdown image count = %d, want %d", got, maxExtractedImages)
	}
}
