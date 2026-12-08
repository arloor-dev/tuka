package localmedia

import (
	"context"
	"fmt"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/contextusage"
)

func TestPDFPageCountInPromptBudget(t *testing.T) {
	ctx := t.Context()
	store, err := New(ctx, t.TempDir(), openTestDB(t))
	if err != nil {
		t.Fatal(err)
	}
	// Minimal PDF with a real page tree and cross-reference table.
	const pages = 24
	var pdf, kids strings.Builder
	pdf.WriteString("%PDF-1.4\n")
	var offsets []int
	writeObject := func(body string) {
		offsets = append(offsets, pdf.Len())
		fmt.Fprintf(&pdf, "%d 0 obj\n%s\nendobj\n", len(offsets), body)
	}
	for i := range pages {
		fmt.Fprintf(&kids, "%d 0 R ", i+3)
	}
	writeObject("<< /Type /Catalog /Pages 2 0 R >>")
	writeObject(fmt.Sprintf("<< /Type /Pages /Kids [%s] /Count %d >>", kids.String(), pages))
	for range pages {
		writeObject("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> >>")
	}
	xref := pdf.Len()
	fmt.Fprintf(&pdf, "xref\n0 %d\n0000000000 65535 f \n", len(offsets)+1)
	for _, offset := range offsets {
		fmt.Fprintf(&pdf, "%010d 00000 n \n", offset)
	}
	fmt.Fprintf(&pdf, "trailer\n<< /Root 1 0 R /Size %d >>\nstartxref\n%d\n%%%%EOF\n", len(offsets)+1, xref)

	obj, err := store.Save(ctx, []byte(pdf.String()), "application/pdf", "pages.pdf")
	if err != nil {
		t.Fatal(err)
	}
	if got := store.PDFPages(ctx, obj.URI); got != pages {
		t.Fatalf("read %d pages, want %d", got, pages)
	}
	bad, err := store.Save(ctx, []byte("%PDF-1.4\ninvalid"), "application/pdf", "invalid.pdf")
	if err != nil {
		t.Fatal(err)
	}
	estimator := contextusage.Estimator{PDFPages: store.PDFPages}
	for ref, want := range map[string]int{obj.URL: pages * 2048, bad.URI: 8192, "https://example.invalid/remote.pdf": 8192} {
		est := estimator.Measure(ctx, model.Request{Messages: []model.Message{{Role: "user", Files: []model.FileInput{{URL: ref, MIMEType: "application/pdf"}}}}})
		if est.Reserve != want || est.BudgetUsed() <= want {
			t.Errorf("PDF budget for %q = %+v, want reserve %d", ref, est, want)
		}
	}
	cancelled, cancel := context.WithCancel(ctx)
	cancel()
	if got := store.PDFPages(cancelled, obj.URI); got != 0 {
		t.Fatalf("read %d pages after cancellation", got)
	}
}
