package tools

import (
	"strings"
	"testing"
)

func TestCodexPatchMatching(t *testing.T) {
	for _, tc := range []struct{ name, source, hunk, want string }{
		{"first exact match", " row\nrow\nrow\n", "@@\n-row\n+new", " row\nnew\nrow\n"},
		{"rstrip before trim", " row\nrow \t\n", "@@\n-row\n+new", " row\nnew\n"},
		{"fuzzy anchor, Unicode context, mixed endings", "  # “Section”\r\n  alpha – beta \n edit\rtrailing", "@@ # \"Section\"\n alpha - beta\n-edit\n+changed", "  # “Section”\r\n  alpha – beta \nchanged\r\ntrailing\r\n"},
		{"CR only", "alpha\rbeta", "@@\n-beta\n+new", "alpha\rnew\r"},
		{"unprefixed blank context", "first\n\nlast\n", " first\n\n-last\n+new", "first\n\nnew\n"},
		{"context-only hunk", "old\nsection\nold\n", " section\n@@\n-old\n+new", "old\nsection\nnew\n"},
		{"context-only update adds final newline", "old", "@@\n old", "old\n"},
		{"EOF selects last match and retries blank sentinel", "old\nold\n", "@@\n-old\n+new\n \n*** End of File", "old\nnew\n"},
		{"hunk after EOF marker", "old\nold\n", "@@\n-old\n+new\n*** End of File\n\n@@\n+tail", "old\nnew\ntail\n"},
		{"append-only hunk does not advance cursor", "head\nold", "@@ head\n+first\n@@\n-old\n+new\n@@\n+second", "head\nnew\nfirst\nsecond\n"},
		{"empty final file", "one\n", "-one", ""},
		{"explicit change uses preferred ending", "head\r\nidentical\n", "@@\n-identical\n+identical", "head\r\nidentical\r\n"},
		{"UTF-8 NUL contents", "old\x00\n", "-old\x00\n+new\x00", "new\x00\n"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			patch := "*** Begin Patch\n*** Update File: file.txt\n" + tc.hunk + "\n*** End Patch"
			files, err := parsePatch(patch)
			if err != nil || len(files) != 1 {
				t.Fatalf("parsePatch = %#v, %v", files, err)
			}
			got, err := applyPatchChunks(tc.source, "file.txt", files[0].chunks)
			if err != nil || got != tc.want {
				t.Fatalf("applyPatchChunks = %q, %v; want %q", got, err, tc.want)
			}
		})
	}
}

func TestCodexPatchSyntax(t *testing.T) {
	for _, prefix := range []string{"<<EOF", "<<'EOF'", `<<"EOF"`} {
		t.Run(prefix, func(t *testing.T) {
			patch := "  " + prefix + "\r\n  *** Begin Patch  \r\n  *** Add File: file.txt  \r\n+ trailing spaces  \r\n+\r\n  *** End Patch  \r\n  EOF  \r\n"
			files, err := parsePatch(patch)
			if err != nil || len(files) != 1 || files[0].Path != "file.txt" || strings.Join(files[0].lines, "\n") != " trailing spaces  \n" {
				t.Fatalf("parsePatch = %#v, %v", files, err)
			}
		})
	}
	for _, tc := range []struct{ patch, want string }{
		{"", "The last line of the patch must be"},
		{"```\n*** Begin Patch\n*** End Patch\n```", "The first line of the patch must be"},
		{"*** Begin Patch\n*** Add File: test", "The last line of the patch must be"},
		{"*** Begin Patch\n*** Add File: test\n\n*** End Patch", "invalid hunk at line 3"},
		{"*** Begin Patch\n*** Update File: test\n@@\n*** End Patch", "invalid hunk at line 4, Update hunk does not contain any lines"},
	} {
		if _, err := parsePatch(tc.patch); err == nil || !strings.Contains(err.Error(), tc.want) {
			t.Errorf("parsePatch(%q) error = %v; want %q", tc.patch, err, tc.want)
		}
	}
}
