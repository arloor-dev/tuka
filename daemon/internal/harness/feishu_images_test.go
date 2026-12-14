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

func TestChannelImageFetcherReadsLocalScreenshotsWithFilePolicy(t *testing.T) {
	home := t.TempDir()
	t.Setenv("HOME", home)
	t.Setenv("USERPROFILE", home)
	workspace := filepath.Join(home, "workspace")
	if err := os.Mkdir(workspace, 0700); err != nil {
		t.Fatal(err)
	}
	private := filepath.Join(home, "private")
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
	fetcher := &channelImageFetcher{compositeImageFetcher: proxy, files: files, runDirs: []string{runDir}}
	workspaceRelative := filepath.Join(workspace, "speedtest", "shot.png")
	if err := os.MkdirAll(filepath.Dir(workspaceRelative), 0700); err != nil {
		t.Fatal(err)
	}
	for _, tc := range []struct {
		path    string
		source  string
		allowed bool
	}{
		{path: filepath.Join(workspace, "wechat login.png"), allowed: true},
		{path: workspaceRelative, source: "speedtest/shot.png", allowed: true},
		{path: filepath.Join(workspace, "100%.png"), source: "100%.png", allowed: true},
		{path: filepath.Join(home, "home.png"), source: "~/home.png", allowed: true},
		{path: filepath.Join(home, "outside.png"), source: "../outside.png", allowed: true},
		{path: filepath.Join(home, ".env.png"), source: "../.env.png", allowed: false},
		{path: filepath.Join(private, "blocked.png"), source: "~/private/blocked.png", allowed: false},
		{path: filepath.Join(private, "blocked.png"), source: "../private/blocked.png", allowed: false},
		{path: filepath.Join(runScreenshots, "shot-1.png"), allowed: true},
		{path: filepath.Join(private, "private.png"), allowed: false},
		{path: filepath.Join(runScreenshots, "other.png"), allowed: false},
	} {
		if err := os.WriteFile(tc.path, pngData.Bytes(), 0600); err != nil {
			t.Fatal(err)
		}
		source := tc.source
		if source == "" {
			source = tc.path
		}
		data, mime, err := fetcher.FetchImage(t.Context(), source)
		if tc.allowed {
			if err != nil || mime != "image/png" || !bytes.Equal(data, pngData.Bytes()) {
				t.Errorf("fetch %q: got MIME %q and error %v", source, mime, err)
			}
		} else if err == nil {
			t.Errorf("read protected image %q", source)
		}
		if _, _, err := proxy.FetchImage(t.Context(), source); err == nil {
			t.Errorf("HTTP image proxy read local image %q", source)
		}
	}
	if _, _, err := files.ReadLocalImage(t.Context(), "../outside.png", nil, 0); err == nil {
		t.Fatal("non-channel image reader accepted a relative workspace escape")
	}
}
