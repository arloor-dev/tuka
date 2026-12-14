package localmedia

import (
	"net/url"
	"path/filepath"
	"regexp"
	"strings"
)

type ChannelImageKind uint8

const (
	InvalidImage ChannelImageKind = iota
	RemoteImage
	StoredImage
	LocalImage
)

var imageScheme = regexp.MustCompile(`^[A-Za-z][A-Za-z0-9+.-]*:`)

// ParseChannelImage classifies outbound Markdown images for Weixin and Feishu.
// Local paths still require FileService checks, including symlink resolution.
func ParseChannelImage(raw string) (string, ChannelImageKind) {
	source := strings.TrimSpace(raw)
	if _, ok := ParseReference(source); ok {
		return source, StoredImage
	}
	lower := strings.ToLower(source)
	switch {
	case strings.HasPrefix(lower, "https://"), strings.HasPrefix(lower, "http://"):
		return source, RemoteImage
	case strings.HasPrefix(source, DisplayPathPrefix):
		return "", InvalidImage
	case strings.HasPrefix(lower, "file://"):
		u, err := url.Parse(source)
		if err != nil || u.User != nil || (u.Host != "" && !strings.EqualFold(u.Host, "localhost")) {
			return "", InvalidImage
		}
		source = u.Path
		// file:///C:/path uses a leading slash before the Windows drive.
		if drivePath := strings.TrimPrefix(source, "/"); filepath.VolumeName(drivePath) != "" {
			source = drivePath
		}
		if !filepath.IsAbs(source) {
			return "", InvalidImage
		}
	}

	// Native filenames can contain literal '%' characters. Check just the
	// scheme prefix rather than parsing arbitrary paths as URLs.
	if strings.HasPrefix(filepath.ToSlash(source), "//") || strings.ContainsRune(source, 0) ||
		(!filepath.IsAbs(source) && imageScheme.MatchString(source)) {
		return "", InvalidImage
	}
	path := filepath.Clean(source)
	if filepath.IsAbs(path) {
		if filepath.Separator == '\\' {
			// Only drive-rooted paths; reject UNC, devices and alternate streams.
			volume := filepath.VolumeName(path)
			if len(volume) != 2 || !filepath.IsLocal(strings.TrimPrefix(path[len(volume):], `\`)) {
				return "", InvalidImage
			}
		}
		return path, LocalImage
	}
	// Never allow FileService to expand '~' outside the workspace.
	if path == "." || path == "~" || strings.HasPrefix(filepath.ToSlash(path), "~/") ||
		imageScheme.MatchString(path) || !filepath.IsLocal(path) {
		return "", InvalidImage
	}
	return path, LocalImage
}
