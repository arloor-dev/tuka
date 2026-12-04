package harness

import (
	"bytes"
	"image"
	"image/png"
	"os"
	"path/filepath"
	"testing"

	webtools "github.com/arloor/tuka/daemon/internal/tools"
)

func TestFeishuImageFetcherReadsLocalScreenshotsWithFilePolicy(t *testing.T) {
	workspace := t.TempDir()
	private := t.TempDir()
	runDir := filepath.Join(private, "computer-runs")
	runScreenshots := filepath.Join(runDir, "session", "run", "screenshots")
	if err := os.MkdirAll(runScreenshots, 0700); err != nil {
		t.Fatal(err)
	}
	var pngData bytes.Buffer
	if err := png.Encode(&pngData, image.NewRGBA(image.Rect(0, 0, 1, 1))); err != nil {
		t.Fatal(err)
	}
	files, err := webtools.NewFileService(webtools.FileServiceConfig{
		WorkingDirectory: workspace, DeniedDirectories: []string{private},
	})
	if err != nil {
		t.Fatal(err)
	}
	proxy := &compositeImageFetcher{}
	fetcher := &feishuImageFetcher{compositeImageFetcher: proxy, files: files, runDirs: []string{runDir}}
	for _, tc := range []struct {
		path    string
		allowed bool
	}{
		{filepath.Join(workspace, "wechat login.png"), true},
		{filepath.Join(runScreenshots, "shot-1.png"), true},
		{filepath.Join(private, "private.png"), false},
		{filepath.Join(runScreenshots, "other.png"), false},
	} {
		if err := os.WriteFile(tc.path, pngData.Bytes(), 0600); err != nil {
			t.Fatal(err)
		}
		data, mime, err := fetcher.FetchImage(t.Context(), tc.path)
		if tc.allowed {
			if err != nil || mime != "image/png" || !bytes.Equal(data, pngData.Bytes()) {
				t.Errorf("fetch %q: got MIME %q and error %v", tc.path, mime, err)
			}
		} else if err == nil {
			t.Errorf("read protected image %q", tc.path)
		}
		if _, _, err := proxy.FetchImage(t.Context(), tc.path); err == nil {
			t.Errorf("HTTP image proxy read local image %q", tc.path)
		}
	}
}
