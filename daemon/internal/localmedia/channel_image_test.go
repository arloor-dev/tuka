package localmedia

import (
	"net/url"
	"path/filepath"
	"strings"
	"testing"
)

func TestParseChannelImage(t *testing.T) {
	id := strings.Repeat("a", 64)
	absolute := filepath.Join(t.TempDir(), "shot 100%.png")
	fileURL := url.URL{Scheme: "file", Host: "localhost", Path: "/" + strings.TrimPrefix(filepath.ToSlash(absolute), "/")}
	for _, tc := range []struct {
		input string
		want  string
		kind  ChannelImageKind
	}{
		{"./speedtest/100%.png", filepath.Join("speedtest", "100%.png"), LocalImage},
		{absolute, absolute, LocalImage},
		{fileURL.String(), absolute, LocalImage},
		{" HTTPS://example.com/a.png ", "HTTPS://example.com/a.png", RemoteImage},
		{URIPrefix + id, URIPrefix + id, StoredImage},
		{DisplayPathPrefix + id, DisplayPathPrefix + id, StoredImage},
		{id, id, StoredImage},
	} {
		if got, kind := ParseChannelImage(tc.input); got != tc.want || kind != tc.kind {
			t.Errorf("ParseChannelImage(%q) = (%q, %d), want (%q, %d)", tc.input, got, kind, tc.want, tc.kind)
		}
	}
}

func TestParseChannelImageRejectsInvalidSources(t *testing.T) {
	invalid := []string{
		"", ".", "../outside.png", "dir/../../outside.png", "~/shot.png", "./~/shot.png",
		"file://", "file://host/shot.png", "file://user@localhost/shot.png",
		"file:////host/share/shot.png", "file:///bad%.png", "//host/share/shot.png",
		"ftp://host/100%.png", "data:image/png;base64,abcd", URIPrefix + "bad", DisplayPathPrefix + "bad",
	}
	if filepath.Separator == '\\' {
		invalid = append(invalid, `C:shot.png`, `C:\dir\shot.png:stream`, `\\host\share\shot.png`,
			`\\?\C:\shot.png`, `\\.\C:\shot.png`, `~\shot.png`, `dir\NUL.png`)
	}
	for _, input := range invalid {
		if got, kind := ParseChannelImage(input); kind != InvalidImage || got != "" {
			t.Errorf("accepted %q as (%q, %d)", input, got, kind)
		}
	}
}
