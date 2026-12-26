package subagentvision

import (
	"encoding/json"
	"path/filepath"
	"slices"
	"testing"
)

func TestSplitSelection(t *testing.T) {
	shots := []string{filepath.Join("run", "shot-1.png"), filepath.Join("run", "crop-2.png"), filepath.Join("run", "shot-3.png")}
	const tag = `<selected_screenshots>["shot-1.png"]</selected_screenshots>`
	for _, input := range []string{"see shot-1.png", "see " + tag, "done\n" + tag + "\nmore", "done\n<selected_screenshots>[oops]</selected_screenshots>"} {
		if got, paths := SplitSelection(input, shots); got != input || len(paths) != 0 {
			t.Fatalf("misread %q: %q %v", input, got, paths)
		}
	}
	got, paths := SplitSelection("done\r\n"+`<selected_screenshots>["../shot-1.png","shot-9.png","crop-2.png","crop-2.png","shot-3.png","shot-1.png"]</selected_screenshots>`+"\n", shots)
	if got != "done" || !slices.Equal(paths, shots[1:]) {
		t.Fatalf("unexpected selection: %q %v", got, paths)
	}
}

func TestSplitSelectionPaths(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "run with spaces", "screenshots")
	shots := []string{filepath.Join(dir, "shot-1.png"), filepath.Join(dir, "crop-2.png")}
	windows := []string{`C:\runs\screenshots\shot-1.png`, `C:\runs\screenshots\crop-2.png`}
	for _, tc := range []struct {
		name     string
		captures []string
		refs     []string
		want     []string
	}{
		{"mixed", shots, []string{" " + shots[1] + " ", "./screenshots/crop-2.png", "shot-1.png"}, []string{shots[1], shots[0]}},
		{"separators", shots, []string{`screenshots\shot-1.png`, "run with spaces/screenshots/./crop-2.png"}, shots},
		{"foreign", shots, []string{filepath.Join(t.TempDir(), "screenshots", "shot-1.png"), "../crop-2.png", "other/shot-1.png", "hots/crop-2.png"}, nil},
		{"windows", windows, []string{windows[0], "C:/runs/screenshots/crop-2.png"}, windows},
	} {
		t.Run(tc.name, func(t *testing.T) {
			raw, _ := json.Marshal(tc.refs)
			for _, escape := range []string{"", `\`} {
				got, selected := SplitSelection("done\n"+escape+"<selected_screenshots>"+string(raw)+escape+"</selected_screenshots>", tc.captures)
				if got != "done" || !slices.Equal(selected, tc.want) {
					t.Fatalf("unexpected selection: %q %v, want %v", got, selected, tc.want)
				}
			}
		})
	}
}
