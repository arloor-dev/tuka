package feishu

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"net/url"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	lark "github.com/larksuite/oapi-sdk-go/v3"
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
	if !strings.HasPrefix(pending, "外观：\n") || !strings.Contains(pending, "[图片](https://img.example/bad.png)") {
		t.Fatalf("pending render = %q", pending)
	}
	waitSettled(t, images)
	final := renderCardMarkdown(ctx, content, images, true)
	if final != "外观：\n![家越07 外观](img_v3_uploaded)\n\n[图片](https://img.example/bad.png)（图片上传失败）" {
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

func TestRenderCardMarkdownAcceptsFileURLsAndSkipsImageExamples(t *testing.T) {
	source := filepath.Join(t.TempDir(), "screen shot.png")
	urlPath := filepath.ToSlash(source)
	if !strings.HasPrefix(urlPath, "/") {
		urlPath = "/" + urlPath
	}
	imageURL := (&url.URL{Scheme: "file", Path: urlPath}).String()
	examplePath := filepath.Join(filepath.Dir(source), "example.png")
	example := "![例子](" + filepath.ToSlash(examplePath) + ")"
	preserved := "`" + example + "`" + "\n\n~~~markdown\n" + example + "\n~~~\n\n\\" + example + "\n"
	relative := "speedtest/result.png"
	content := preserved + "![截图](<" + imageURL + ">)\n\n![相对截图](" + relative + ")"
	fetcher := &fakeCardImageFetcher{}
	images := &cardImages{resolver: newCardImageResolver(fetcher, fakeImageUploader{}, nil)}
	renderCardMarkdown(t.Context(), content, images, false)
	waitSettled(t, images)
	if got, want := renderCardMarkdown(t.Context(), content, images, true), preserved+"![截图](img_v3_uploaded)\n\n![相对截图](img_v3_uploaded)"; got != want {
		t.Fatalf("render = %q, want %q", got, want)
	}
	if fetcher.count(source) != 1 || fetcher.count(filepath.FromSlash(relative)) != 1 || fetcher.count(examplePath) != 0 {
		t.Fatal("expected only the file URL and relative image to be fetched")
	}
}

func TestCardKitStreamUploadsLocalImageAndKeepsTextOnFailure(t *testing.T) {
	for _, tc := range []struct {
		name           string
		uploadResponse string
		wantImage      string
	}{
		{"uploaded", "{\"code\":0,\"data\":{\"image_key\":\"img_v3_screenshot\"}}", "![截图](img_v3_screenshot)"},
		{"upload rejected", "{\"code\":99991672,\"msg\":\"upload forbidden\"}", "截图（图片上传失败）"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			source := filepath.Join(t.TempDir(), "wechat login (clean).png")
			updates := make(chan string, 5)
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				w.Header().Set("Content-Type", "application/json")
				switch r.URL.Path {
				case "/open-apis/auth/v3/tenant_access_token/internal":
					_, _ = fmt.Fprint(w, "{\"code\":0,\"tenant_access_token\":\"test\",\"expire\":7200}")
				case "/open-apis/im/v1/images":
					image, _, err := r.FormFile("image")
					if err != nil {
						t.Error(err)
						http.Error(w, "missing image", http.StatusBadRequest)
						return
					}
					defer func() { _ = r.MultipartForm.RemoveAll() }()
					defer func() { _ = image.Close() }()
					if data, err := io.ReadAll(image); err != nil || string(data) != "png" || r.FormValue("image_type") != "message" {
						t.Errorf("upload payload = %q, %v", data, err)
					}
					_, _ = fmt.Fprint(w, tc.uploadResponse)
				case "/open-apis/cardkit/v1/cards/card/elements/stream_md/content":
					var body struct{ Content string }
					if err := json.NewDecoder(r.Body).Decode(&body); err != nil {
						t.Error(err)
					}
					if strings.Contains(body.Content, "wechat login") {
						_, _ = fmt.Fprint(w, "{\"code\":200570,\"msg\":\"card contains invalid image keys\"}")
						return
					}
					updates <- body.Content
					_, _ = fmt.Fprint(w, "{\"code\":0}")
				case "/open-apis/cardkit/v1/cards/card/settings":
					_, _ = fmt.Fprint(w, "{\"code\":0}")
				default:
					http.NotFound(w, r)
				}
			}))
			defer server.Close()

			client := lark.NewClient("test-app", "test-secret", lark.WithOpenBaseUrl(server.URL))
			fetcher := &fakeCardImageFetcher{}
			resolver := newCardImageResolver(fetcher, larkImageUploader{client: client}, nil)
			stream := &cardKitStream{
				client: client, cardID: "card", elementID: streamElementID,
				images: &cardImages{resolver: resolver},
			}
			ctx := t.Context()
			if err := stream.Append(ctx, "截图在这里：\n![截图]("); err != nil {
				t.Fatal(err)
			}
			if err := stream.Append(ctx, filepath.ToSlash(source)+")\n后续文字"); err != nil {
				t.Fatal(err)
			}
			if err := stream.Close(ctx); err != nil {
				t.Fatal(err)
			}
			close(updates)
			var final string
			for update := range updates {
				final = update
			}
			if want := "截图在这里：\n" + tc.wantImage + "\n后续文字"; final != want {
				t.Fatalf("final card = %q, want %q", final, want)
			}
			if got := fetcher.count(source); got != 1 {
				t.Fatalf("local image read %d times", got)
			}

			// The same filename can contain a new screenshot on the next card.
			next := &cardImages{resolver: resolver}
			renderCardMarkdown(ctx, stream.content, next, false)
			waitSettled(t, next)
			if got := fetcher.count(source); got != 2 {
				t.Fatalf("next card reused mutable image, reads = %d", got)
			}
		})
	}
}
