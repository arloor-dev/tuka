package api

import (
	"bytes"
	"encoding/json"
	"image"
	"image/color"
	"mime/multipart"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"testing"

	"github.com/arloor/tuka/daemon/internal/localmedia"
	"golang.org/x/image/bmp"
	"golang.org/x/image/tiff"
)

func testSampleImage(width, height int) image.Image {
	img := image.NewNRGBA(image.Rect(0, 0, width, height))
	for y := 0; y < height; y++ {
		for x := 0; x < width; x++ {
			img.SetNRGBA(x, y, color.NRGBA{R: 0x33, G: 0x88, B: 0xdd, A: 0xff})
		}
	}
	return img
}

func testBMPBytes(t *testing.T, width, height int) []byte {
	t.Helper()
	var buf bytes.Buffer
	if err := bmp.Encode(&buf, testSampleImage(width, height)); err != nil {
		t.Fatalf("encode bmp: %v", err)
	}
	return buf.Bytes()
}

func testTIFFBytes(t *testing.T, width, height int) []byte {
	t.Helper()
	var buf bytes.Buffer
	if err := tiff.Encode(&buf, testSampleImage(width, height), nil); err != nil {
		t.Fatalf("encode tiff: %v", err)
	}
	return buf.Bytes()
}

func uploadMultipartMedia(t *testing.T, handler http.Handler, filename string, data []byte) *httptest.ResponseRecorder {
	t.Helper()
	var body bytes.Buffer
	writer := multipart.NewWriter(&body)
	part, err := writer.CreateFormFile("file", filename)
	if err != nil {
		t.Fatalf("create form file: %v", err)
	}
	if _, err := part.Write(data); err != nil {
		t.Fatalf("write form file: %v", err)
	}
	if err := writer.Close(); err != nil {
		t.Fatalf("close multipart writer: %v", err)
	}

	req := httptest.NewRequest(http.MethodPost, "/api/chat/media", &body)
	req.Header.Set("Content-Type", writer.FormDataContentType())
	setTestIdentity(req, "test-user")
	rec := httptest.NewRecorder()
	handler.ServeHTTP(rec, req)
	return rec
}

func TestUploadMediaMultipartPNG(t *testing.T) {
	mediaStore := newTestLocalMedia(t)
	handler, _ := testServer(t, func(cfg *Config) {
		cfg.Media = mediaStore
	})

	rec := uploadMultipartMedia(t, handler, "pasted-image-1.png", testPNG(t, 4, 3))
	if rec.Code != http.StatusCreated {
		t.Fatalf("status = %d, want 201; body = %s", rec.Code, rec.Body.String())
	}

	var resp struct {
		Media localmedia.Object `json:"media"`
	}
	if err := json.Unmarshal(rec.Body.Bytes(), &resp); err != nil {
		t.Fatalf("decode response: %v", err)
	}
	if resp.Media.MIMEType != "image/png" {
		t.Fatalf("mimeType = %q, want image/png", resp.Media.MIMEType)
	}
	if resp.Media.Width != 4 || resp.Media.Height != 3 {
		t.Fatalf("dimensions = %dx%d, want 4x3", resp.Media.Width, resp.Media.Height)
	}
	if resp.Media.OriginalName != "pasted-image-1.png" {
		t.Fatalf("name = %q, want pasted-image-1.png", resp.Media.OriginalName)
	}
}

func TestUploadMediaTranscodesClipboardBMPAndTIFFToPNG(t *testing.T) {
	mediaStore := newTestLocalMedia(t)
	handler, _ := testServer(t, func(cfg *Config) {
		cfg.Media = mediaStore
	})

	cases := []struct {
		name     string
		filename string
		wantName string
		data     []byte
		width    int
		height   int
	}{
		{
			name:     "windows dib bmp",
			filename: "pasted-image-1.bmp",
			wantName: "pasted-image-1.png",
			data:     testBMPBytes(t, 6, 5),
			width:    6,
			height:   5,
		},
		{
			name:     "macos tiff",
			filename: "pasted-image-2.tiff",
			wantName: "pasted-image-2.png",
			data:     testTIFFBytes(t, 7, 4),
			width:    7,
			height:   4,
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			rec := uploadMultipartMedia(t, handler, tc.filename, tc.data)
			if rec.Code != http.StatusCreated {
				t.Fatalf("status = %d, want 201; body = %s", rec.Code, rec.Body.String())
			}

			var resp struct {
				Media localmedia.Object `json:"media"`
			}
			if err := json.Unmarshal(rec.Body.Bytes(), &resp); err != nil {
				t.Fatalf("decode response: %v", err)
			}
			if resp.Media.MIMEType != "image/png" {
				t.Fatalf("mimeType = %q, want image/png", resp.Media.MIMEType)
			}
			if resp.Media.OriginalName != tc.wantName {
				t.Fatalf("name = %q, want %q", resp.Media.OriginalName, tc.wantName)
			}
			if resp.Media.Width != tc.width || resp.Media.Height != tc.height {
				t.Fatalf("dimensions = %dx%d, want %dx%d", resp.Media.Width, resp.Media.Height, tc.width, tc.height)
			}

			// Stored media should be servable as a valid PNG image.
			getReq := httptest.NewRequest(http.MethodGet, resp.Media.URL, nil)
			setTestIdentity(getReq, "test-user")
			getRec := httptest.NewRecorder()
			handler.ServeHTTP(getRec, getReq)
			if getRec.Code != http.StatusOK {
				t.Fatalf("GET media status = %d, want 200", getRec.Code)
			}
			if got := http.DetectContentType(getRec.Body.Bytes()); got != "image/png" {
				t.Fatalf("served content type = %q, want image/png", got)
			}
		})
	}
}

func TestUploadMediaLocalPathTranscodesTIFF(t *testing.T) {
	mediaStore := newTestLocalMedia(t)
	handler, _ := testServer(t, func(cfg *Config) {
		cfg.Media = mediaStore
	})

	tiffPath := filepath.Join(t.TempDir(), "clipboard-shot.tiff")
	if err := os.WriteFile(tiffPath, testTIFFBytes(t, 5, 3), 0o600); err != nil {
		t.Fatalf("write tiff file: %v", err)
	}

	payload, err := json.Marshal(map[string]string{"path": tiffPath})
	if err != nil {
		t.Fatalf("marshal payload: %v", err)
	}
	req := httptest.NewRequest(http.MethodPost, "/api/chat/media", bytes.NewReader(payload))
	req.Header.Set("Content-Type", "application/json")
	setTestIdentity(req, "test-user")
	rec := httptest.NewRecorder()
	handler.ServeHTTP(rec, req)

	if rec.Code != http.StatusCreated {
		t.Fatalf("status = %d, want 201; body = %s", rec.Code, rec.Body.String())
	}
	var resp struct {
		Media localmedia.Object `json:"media"`
	}
	if err := json.Unmarshal(rec.Body.Bytes(), &resp); err != nil {
		t.Fatalf("decode response: %v", err)
	}
	if resp.Media.MIMEType != "image/png" || resp.Media.OriginalName != "clipboard-shot.png" {
		t.Fatalf("unexpected media object: %+v", resp.Media)
	}
}

func TestUploadMediaRejectsCorruptTIFFAndBMP(t *testing.T) {
	mediaStore := newTestLocalMedia(t)
	handler, _ := testServer(t, func(cfg *Config) {
		cfg.Media = mediaStore
	})

	// Valid magic header but truncated/corrupt body.
	for _, tc := range []struct {
		name     string
		filename string
		data     []byte
	}{
		{name: "corrupt bmp", filename: "bad.bmp", data: []byte("BM\x00\x00\x00\x00")},
		{name: "corrupt tiff", filename: "bad.tiff", data: []byte{'I', 'I', 42, 0, 0, 0}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			rec := uploadMultipartMedia(t, handler, tc.filename, tc.data)
			if rec.Code != http.StatusBadRequest {
				t.Fatalf("status = %d, want 400; body = %s", rec.Code, rec.Body.String())
			}
		})
	}
}
