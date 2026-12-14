package weixin

import (
	"bytes"
	"encoding/base64"
	"encoding/hex"
	"testing"
)

func TestAESECBRoundTrip(t *testing.T) {
	key := []byte("0123456789abcdef")
	for _, plain := range [][]byte{
		[]byte("hello weixin"),
		[]byte("0123456789abcdef"), // exact block size -> adds full padding block
		[]byte("a"),
	} {
		cipher, err := EncryptAESECB(plain, key)
		if err != nil {
			t.Fatalf("EncryptAESECB: %v", err)
		}
		if len(cipher) != AESECBPaddedSize(len(plain)) {
			t.Fatalf("ciphertext len = %d, want %d", len(cipher), AESECBPaddedSize(len(plain)))
		}
		got, err := DecryptAESECB(cipher, key)
		if err != nil {
			t.Fatalf("DecryptAESECB: %v", err)
		}
		if !bytes.Equal(got, plain) {
			t.Fatalf("roundtrip mismatch: got %q want %q", got, plain)
		}
	}
}

func TestParseAESKeyBase64(t *testing.T) {
	raw := []byte{0x10, 0x20, 0x30, 0x40, 0x50, 0x60, 0x70, 0x80, 0x90, 0xa0, 0xb0, 0xc0, 0xd0, 0xe0, 0xf0, 0x01}

	rawB64 := base64.StdEncoding.EncodeToString(raw)
	gotRaw, err := ParseAESKeyBase64(rawB64)
	if err != nil || !bytes.Equal(gotRaw, raw) {
		t.Fatalf("raw key parse = (%x, %v), want %x", gotRaw, err, raw)
	}

	hexB64 := base64.StdEncoding.EncodeToString([]byte(hex.EncodeToString(raw)))
	gotHex, err := ParseAESKeyBase64(hexB64)
	if err != nil || !bytes.Equal(gotHex, raw) {
		t.Fatalf("hex key parse = (%x, %v), want %x", gotHex, err, raw)
	}

	if _, err := ParseAESKeyBase64("YWJj"); err == nil {
		t.Fatalf("expected error for invalid key length")
	}
}
