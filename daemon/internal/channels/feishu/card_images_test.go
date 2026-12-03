package feishu

import (
	"context"
	"errors"
	"sync"
	"testing"
	"time"
)

type fakeCardImageFetcher struct {
	mu    sync.Mutex
	calls map[string]int
	fail  map[string]bool
}

func (f *fakeCardImageFetcher) FetchImage(_ context.Context, rawURL string) ([]byte, string, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	if f.calls == nil {
		f.calls = map[string]int{}
	}
	f.calls[rawURL]++
	if f.fail[rawURL] {
		return nil, "", errors.New("origin denied anonymous access")
	}
	return []byte("png"), "image/png", nil
}

func (f *fakeCardImageFetcher) count(rawURL string) int {
	f.mu.Lock()
	defer f.mu.Unlock()
	return f.calls[rawURL]
}

type fakeImageUploader struct{}

func (fakeImageUploader) UploadImage(context.Context, []byte) (string, error) {
	return "img_v3_uploaded", nil
}

func waitSettled(t *testing.T, images *cardImages) {
	t.Helper()
	ctx, cancel := context.WithTimeout(context.Background(), time.Second)
	defer cancel()
	images.wait(ctx)
	if ctx.Err() != nil {
		t.Fatal("card images did not settle")
	}
}

func TestRenderCardMarkdownUploadsExternalImagesAndDegradesFailures(t *testing.T) {
	fetcher := &fakeCardImageFetcher{fail: map[string]bool{"https://img.example/bad.png": true}}
	resolver := newCardImageResolver(fetcher, fakeImageUploader{}, nil)
	images := &cardImages{resolver: resolver}
	ctx := context.Background()
	content := "外观：\n![家越07 外观](https://img.example/a.jpg)\n\n![](https://img.example/bad.png)"

	pending := renderCardMarkdown(ctx, content, images, false)
	if pending != "外观：\n[家越07 外观](https://img.example/a.jpg)\n\n[图片](https://img.example/bad.png)" {
		t.Fatalf("pending render = %q", pending)
	}
	waitSettled(t, images)
	final := renderCardMarkdown(ctx, content, images, true)
	if final != "外观：\n![家越07 外观](img_v3_uploaded)\n\n[图片](https://img.example/bad.png)" {
		t.Fatalf("final render = %q", final)
	}

	again := &cardImages{resolver: resolver}
	renderCardMarkdown(ctx, content, again, true)
	waitSettled(t, again)
	if fetcher.count("https://img.example/a.jpg") != 1 {
		t.Fatalf("successful image fetched %d times", fetcher.count("https://img.example/a.jpg"))
	}
	if fetcher.count("https://img.example/bad.png") != 2 {
		t.Fatalf("failed image should retry for a new card, fetched %d times", fetcher.count("https://img.example/bad.png"))
	}
}

func TestRenderCardMarkdownHoldsBackIncompleteTrailingImage(t *testing.T) {
	ctx := context.Background()
	for content, want := range map[string]string{
		"看图：![外观](https://img.exa": "看图：",
		"看图：![外观":                  "看图：",
		"数组 a![0] 换行\n后续":          "数组 a![0] 换行\n后续",
	} {
		if got := renderCardMarkdown(ctx, content, nil, false); got != want {
			t.Fatalf("render(%q) = %q, want %q", content, got, want)
		}
	}
	if got := renderCardMarkdown(ctx, "看图：![外观", nil, true); got != "看图：![外观" {
		t.Fatalf("final render must keep text, got %q", got)
	}
}
