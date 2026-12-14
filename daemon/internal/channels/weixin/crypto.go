package weixin

import (
	"bytes"
	"crypto/aes"
	"encoding/base64"
	"encoding/hex"
	"fmt"
	"strings"
)

// AESECBPaddedSize returns the ciphertext length after PKCS#7 padding for AES-128-ECB.
func AESECBPaddedSize(rawSize int) int {
	rem := rawSize % aes.BlockSize
	return rawSize + (aes.BlockSize - rem)
}

// EncryptAESECB encrypts plaintext using AES-128-ECB with PKCS#7 padding.
func EncryptAESECB(plaintext, key []byte) ([]byte, error) {
	if len(key) != 16 {
		return nil, fmt.Errorf("aes-128-ecb key must be 16 bytes, got %d", len(key))
	}
	block, err := aes.NewCipher(key)
	if err != nil {
		return nil, err
	}
	padLen := aes.BlockSize - (len(plaintext) % aes.BlockSize)
	padded := make([]byte, len(plaintext)+padLen)
	copy(padded, plaintext)
	for i := len(plaintext); i < len(padded); i++ {
		padded[i] = byte(padLen)
	}
	out := make([]byte, len(padded))
	for off := 0; off < len(padded); off += aes.BlockSize {
		block.Encrypt(out[off:off+aes.BlockSize], padded[off:off+aes.BlockSize])
	}
	return out, nil
}

// DecryptAESECB decrypts AES-128-ECB ciphertext and strips PKCS#7 padding.
func DecryptAESECB(ciphertext, key []byte) ([]byte, error) {
	if len(key) != 16 {
		return nil, fmt.Errorf("aes-128-ecb key must be 16 bytes, got %d", len(key))
	}
	if len(ciphertext) == 0 || len(ciphertext)%aes.BlockSize != 0 {
		return nil, fmt.Errorf("invalid aes-ecb ciphertext length %d", len(ciphertext))
	}
	block, err := aes.NewCipher(key)
	if err != nil {
		return nil, err
	}
	plain := make([]byte, len(ciphertext))
	for off := 0; off < len(ciphertext); off += aes.BlockSize {
		block.Decrypt(plain[off:off+aes.BlockSize], ciphertext[off:off+aes.BlockSize])
	}
	padLen := int(plain[len(plain)-1])
	if padLen == 0 || padLen > aes.BlockSize || padLen > len(plain) {
		return nil, fmt.Errorf("invalid pkcs7 padding length %d", padLen)
	}
	for i := len(plain) - padLen; i < len(plain); i++ {
		if int(plain[i]) != padLen {
			return nil, fmt.Errorf("invalid pkcs7 padding bytes")
		}
	}
	return bytes.Clone(plain[:len(plain)-padLen]), nil
}

// ParseAESKeyBase64 parses CDNMedia.aes_key in either wire encoding:
//   - base64(raw 16 bytes)
//   - base64(32-char ASCII hex of 16 bytes)
func ParseAESKeyBase64(b64 string) ([]byte, error) {
	trimmed := strings.TrimSpace(b64)
	if trimmed == "" {
		return nil, fmt.Errorf("empty aes_key")
	}
	decoded, err := base64.StdEncoding.DecodeString(trimmed)
	if err != nil {
		decoded, err = base64.RawStdEncoding.DecodeString(trimmed)
		if err != nil {
			return nil, fmt.Errorf("decode base64 aes_key: %w", err)
		}
	}
	if len(decoded) == 16 {
		return decoded, nil
	}
	if len(decoded) == 32 && isHexASCII(decoded) {
		raw, hexErr := hex.DecodeString(string(decoded))
		if hexErr != nil {
			return nil, fmt.Errorf("decode hex aes_key: %w", hexErr)
		}
		return raw, nil
	}
	return nil, fmt.Errorf("aes_key must decode to 16 raw bytes or 32 hex chars, got %d bytes", len(decoded))
}

func isHexASCII(b []byte) bool {
	for _, c := range b {
		if !((c >= '0' && c <= '9') || (c >= 'a' && c <= 'f') || (c >= 'A' && c <= 'F')) {
			return false
		}
	}
	return true
}
