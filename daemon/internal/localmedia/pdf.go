package localmedia

import (
	"context"
	"io"
	"time"

	"github.com/pdfcpu/pdfcpu/pkg/api"
	"github.com/pdfcpu/pdfcpu/pkg/pdfcpu/model"
)

// PDFPages best-effort reads the page count of an immutable local PDF. It
// never fetches URLs and returns zero for missing, unsupported or invalid files.
func (s *Store) PDFPages(ctx context.Context, ref string) int {
	id, ok := ParseReference(ref)
	if !ok || ctx.Err() != nil {
		return 0
	}
	s.pdfMu.Lock()
	pages, cached := s.pdfPages[id]
	s.pdfMu.Unlock()
	if cached {
		return pages
	}
	readCtx, cancel := context.WithTimeout(ctx, time.Second)
	defer cancel()
	reader, obj, err := s.Open(readCtx, id)
	if err != nil {
		return 0
	}
	defer func() { _ = reader.Close() }()
	if obj.MIMEType != "application/pdf" {
		return 0
	}
	file, ok := reader.(io.ReadSeeker)
	if !ok {
		return 0
	}
	conf := model.NewStatelessConfiguration()
	conf.Limits.MaxInputBytes = MaxMediaBytes
	conf.Limits.MaxObjectBytes = 8 << 20
	conf.Limits.MaxDecodeBytes = 8 << 20
	conf.Limits.MaxObjectCount = 100_000
	conf.Limits.MaxXRefEntries = 100_000
	pages, err = api.PageCount(readCtx, file, conf)
	if err != nil || pages < 0 {
		pages = 0
	}
	if ctx.Err() == nil {
		s.pdfMu.Lock()
		if s.pdfPages == nil || len(s.pdfPages) >= 256 {
			s.pdfPages = make(map[string]int)
		}
		s.pdfPages[id] = pages
		s.pdfMu.Unlock()
	}
	return pages
}
