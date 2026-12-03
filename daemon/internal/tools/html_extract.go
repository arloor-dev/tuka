package tools

import (
	"net/url"
	"strconv"
	"strings"
	"unicode"

	"golang.org/x/net/html"
)

func findMetaRefresh(root *html.Node) (string, bool) {
	if root == nil {
		return "", false
	}
	stack := []*html.Node{root}
	for len(stack) > 0 {
		node := stack[len(stack)-1]
		stack = stack[:len(stack)-1]
		if node.Type == html.ElementNode && node.Data == "meta" {
			var equiv, content string
			for _, attr := range node.Attr {
				switch strings.ToLower(attr.Key) {
				case "http-equiv":
					equiv = strings.TrimSpace(attr.Val)
				case "content":
					content = strings.TrimSpace(attr.Val)
				}
			}
			if strings.EqualFold(equiv, "refresh") {
				if target, ok := parseMetaRefresh(content); ok {
					return target, true
				}
			}
		}
		for child := node.LastChild; child != nil; child = child.PrevSibling {
			stack = append(stack, child)
		}
	}
	return "", false
}

func parseMetaRefresh(content string) (string, bool) {
	parts := strings.SplitN(content, ";", 2)
	if len(parts) != 2 {
		return "", false
	}
	delay, err := strconv.ParseFloat(strings.TrimSpace(parts[0]), 64)
	if err != nil || delay != 0 {
		return "", false
	}
	directive := strings.TrimSpace(parts[1])
	equals := strings.IndexByte(directive, '=')
	if equals < 0 || !strings.EqualFold(strings.TrimSpace(directive[:equals]), "url") {
		return "", false
	}
	target := strings.TrimSpace(directive[equals+1:])
	if len(target) >= 2 && (target[0] == '\'' && target[len(target)-1] == '\'' || target[0] == '"' && target[len(target)-1] == '"') {
		target = strings.TrimSpace(target[1 : len(target)-1])
	}
	return target, target != ""
}

func extractHTML(root *html.Node, base *url.URL, mode string) (string, string) {
	if root == nil {
		return "", ""
	}
	title := extractTitle(root)
	contentRoot := findFirstElement(root, "main")
	if contentRoot == nil {
		contentRoot = findFirstElement(root, "article")
	}
	if contentRoot == nil {
		contentRoot = findFirstElement(root, "body")
	}
	if contentRoot == nil {
		contentRoot = root
	}

	type frame struct {
		node  *html.Node
		exit  bool
		inPre bool
	}
	stack := []frame{{node: contentRoot}}
	var builder strings.Builder
	images := htmlImages{seen: make(map[string]struct{})}
	for len(stack) > 0 {
		item := stack[len(stack)-1]
		stack = stack[:len(stack)-1]
		node := item.node
		if item.exit {
			renderElementExit(&builder, node, base, mode)
			continue
		}
		if node.Type == html.ElementNode && skippedHTMLElement(node.Data) {
			continue
		}
		inPre := item.inPre || node.Type == html.ElementNode && node.Data == "pre"
		switch node.Type {
		case html.TextNode:
			appendHTMLText(&builder, node.Data, inPre)
		case html.ElementNode:
			if node.Data == "img" && mode == "markdown" {
				images.render(&builder, node, base)
			}
			renderElementEnter(&builder, node, mode)
			stack = append(stack, frame{node: node, exit: true, inPre: inPre})
		}
		for child := node.LastChild; child != nil; child = child.PrevSibling {
			stack = append(stack, frame{node: child, inPre: inPre})
		}
	}
	return title, normalizeRenderedText(builder.String())
}

func extractTitle(root *html.Node) string {
	titleNode := findFirstElement(root, "title")
	if titleNode == nil {
		return ""
	}
	var builder strings.Builder
	stack := []*html.Node{titleNode}
	for len(stack) > 0 {
		node := stack[len(stack)-1]
		stack = stack[:len(stack)-1]
		if node.Type == html.TextNode {
			builder.WriteString(node.Data)
		}
		for child := node.LastChild; child != nil; child = child.PrevSibling {
			stack = append(stack, child)
		}
	}
	return cleanSingleLine(builder.String(), 512)
}

func findFirstElement(root *html.Node, name string) *html.Node {
	stack := []*html.Node{root}
	for len(stack) > 0 {
		node := stack[len(stack)-1]
		stack = stack[:len(stack)-1]
		if node.Type == html.ElementNode && node.Data == name {
			return node
		}
		for child := node.LastChild; child != nil; child = child.PrevSibling {
			stack = append(stack, child)
		}
	}
	return nil
}

func skippedHTMLElement(name string) bool {
	switch name {
	case "script", "style", "noscript", "template", "svg", "canvas", "form", "nav", "footer", "header", "aside", "iframe", "object", "embed":
		return true
	default:
		return false
	}
}

func renderElementEnter(builder *strings.Builder, node *html.Node, mode string) {
	name := node.Data
	switch name {
	case "br":
		appendNewline(builder)
	case "p", "div", "section", "article", "main", "figure", "figcaption", "table", "tr", "dl", "dt", "dd":
		appendParagraphBreak(builder)
	case "li":
		appendNewline(builder)
		if mode == "markdown" {
			builder.WriteString("- ")
		}
	case "blockquote":
		appendParagraphBreak(builder)
		if mode == "markdown" {
			builder.WriteString("> ")
		}
	case "h1", "h2", "h3", "h4", "h5", "h6":
		appendParagraphBreak(builder)
		if mode == "markdown" {
			level := int(name[1] - '0')
			builder.WriteString(strings.Repeat("#", level))
			builder.WriteByte(' ')
		}
	case "pre":
		appendParagraphBreak(builder)
		if mode == "markdown" {
			builder.WriteString("```\n")
		}
	case "code":
		if mode == "markdown" && (node.Parent == nil || node.Parent.Data != "pre") {
			builder.WriteByte('`')
		}
	}
}

func renderElementExit(builder *strings.Builder, node *html.Node, base *url.URL, mode string) {
	name := node.Data
	switch name {
	case "a":
		if target := safeResolvedLink(node, base); target != "" {
			builder.WriteString(" (")
			builder.WriteString(target)
			builder.WriteByte(')')
		}
	case "code":
		if mode == "markdown" && (node.Parent == nil || node.Parent.Data != "pre") {
			builder.WriteByte('`')
		}
	case "pre":
		if mode == "markdown" {
			appendNewline(builder)
			builder.WriteString("```")
		}
		appendParagraphBreak(builder)
	case "p", "div", "section", "article", "main", "blockquote", "figure", "figcaption", "table", "tr", "dl", "dd", "h1", "h2", "h3", "h4", "h5", "h6":
		appendParagraphBreak(builder)
	case "li", "dt":
		appendNewline(builder)
	case "td", "th":
		builder.WriteString(" | ")
	}
}

func safeResolvedLink(node *html.Node, base *url.URL) string {
	for _, attr := range node.Attr {
		if strings.EqualFold(attr.Key, "href") {
			reference, err := url.Parse(strings.TrimSpace(attr.Val))
			if err != nil {
				return ""
			}
			resolved := base.ResolveReference(reference)
			canonical, err := canonicalCandidateURL(resolved.String())
			if err != nil {
				return ""
			}
			return canonical
		}
	}
	return ""
}

const (
	maxExtractedImages       = 40
	minExtractedImageSide    = 48
	maxExtractedImageAlt     = 80
	defaultExtractedImageAlt = "图片"
)

// Lazy-loading pages keep a placeholder in src and the real image in one of
// these attributes, so they take precedence over src.
var htmlImageSourceAttrs = [...]string{"data-original", "data-src", "data-lazy-src", "data-webp", "data-url", "src"}

// htmlImages renders <img> elements as Markdown images so answers can embed
// pictures found on fetched pages. Repeats and images beyond the cap are
// dropped to keep the extracted text bounded.
type htmlImages struct {
	seen  map[string]struct{}
	count int
}

func (images *htmlImages) render(builder *strings.Builder, node *html.Node, base *url.URL) {
	if images.count >= maxExtractedImages || tinyHTMLImage(node) {
		return
	}
	source := htmlImageSource(node, base)
	if source == "" {
		return
	}
	if _, ok := images.seen[source]; ok {
		return
	}
	images.seen[source] = struct{}{}
	images.count++

	alt := defaultExtractedImageAlt
	for _, attr := range node.Attr {
		if strings.EqualFold(attr.Key, "alt") {
			if cleaned := strings.NewReplacer("[", "", "]", "").Replace(cleanSingleLine(attr.Val, maxExtractedImageAlt)); cleaned != "" {
				alt = cleaned
			}
			break
		}
	}
	if builder.Len() > 0 {
		last := builder.String()[builder.Len()-1]
		if last != ' ' && last != '\n' {
			builder.WriteByte(' ')
		}
	}
	builder.WriteString("![")
	builder.WriteString(alt)
	builder.WriteString("](")
	builder.WriteString(strings.NewReplacer("(", "%28", ")", "%29").Replace(source))
	builder.WriteString(") ")
}

func htmlImageSource(node *html.Node, base *url.URL) string {
	for _, name := range htmlImageSourceAttrs {
		for _, attr := range node.Attr {
			if !strings.EqualFold(attr.Key, name) {
				continue
			}
			value := strings.TrimSpace(attr.Val)
			if value == "" || strings.HasPrefix(strings.ToLower(value), "data:") {
				break
			}
			reference, err := url.Parse(value)
			if err != nil {
				break
			}
			if canonical, err := canonicalCandidateURL(base.ResolveReference(reference).String()); err == nil {
				return canonical
			}
			break
		}
	}
	return ""
}

func tinyHTMLImage(node *html.Node) bool {
	for _, attr := range node.Attr {
		key := strings.ToLower(attr.Key)
		if key != "width" && key != "height" {
			continue
		}
		if size, err := strconv.Atoi(strings.TrimSuffix(strings.TrimSpace(attr.Val), "px")); err == nil && size < minExtractedImageSide {
			return true
		}
	}
	return false
}

func appendHTMLText(builder *strings.Builder, value string, inPre bool) {
	value = strings.Map(func(r rune) rune {
		if r == '\n' || r == '\t' || r >= 0x20 && r != 0x7f {
			return r
		}
		return -1
	}, value)
	if inPre {
		builder.WriteString(value)
		return
	}
	fields := strings.Fields(value)
	if len(fields) == 0 {
		return
	}
	if builder.Len() > 0 {
		last := builder.String()[builder.Len()-1]
		if last != ' ' && last != '\n' {
			builder.WriteByte(' ')
		}
	}
	builder.WriteString(strings.Join(fields, " "))
}

func appendNewline(builder *strings.Builder) {
	if builder.Len() == 0 {
		return
	}
	value := builder.String()
	if value[len(value)-1] != '\n' {
		builder.WriteByte('\n')
	}
}

func appendParagraphBreak(builder *strings.Builder) {
	if builder.Len() == 0 {
		return
	}
	value := builder.String()
	if strings.HasSuffix(value, "\n\n") {
		return
	}
	if strings.HasSuffix(value, "\n") {
		builder.WriteByte('\n')
		return
	}
	builder.WriteString("\n\n")
}

func normalizeRenderedText(value string) string {
	value = strings.ReplaceAll(value, "\r\n", "\n")
	value = strings.ReplaceAll(value, "\r", "\n")
	lines := strings.Split(value, "\n")
	result := make([]string, 0, len(lines))
	blank := false
	for _, line := range lines {
		line = strings.TrimRightFunc(line, unicode.IsSpace)
		if strings.TrimSpace(line) == "" {
			if !blank && len(result) > 0 {
				result = append(result, "")
			}
			blank = true
			continue
		}
		result = append(result, line)
		blank = false
	}
	return strings.TrimSpace(strings.Join(result, "\n"))
}

func normalizePlainText(value string) string {
	value = strings.Map(func(r rune) rune {
		if r == '\n' || r == '\t' || r >= 0x20 && r != 0x7f {
			return r
		}
		return -1
	}, value)
	value = strings.ReplaceAll(value, "\r\n", "\n")
	value = strings.ReplaceAll(value, "\r", "\n")
	lines := strings.Split(value, "\n")
	for index, line := range lines {
		lines[index] = strings.Join(strings.Fields(line), " ")
	}
	return normalizeRenderedText(strings.Join(lines, "\n"))
}
