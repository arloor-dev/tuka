// Package sqlite3 is prepared by scripts/build-tukad.py from pinned upstream
// sources. Never fall back to a system SQLite or the upstream amalgamation.
package sqlite3

/*
#cgo CFLAGS: -DSQLITE_HAS_CODEC
#cgo darwin,arm64 LDFLAGS: ${SRCDIR}/native/darwin-arm64/libsqlcipher.a -framework Security -framework CoreFoundation
#cgo windows,amd64 LDFLAGS: ${SRCDIR}/native/windows-amd64/libsqlcipher.a ${SRCDIR}/native/windows-amd64/libcrypto.a -lcrypt32 -lws2_32 -ladvapi32 -lbcrypt -luser32
#cgo linux,amd64 LDFLAGS: ${SRCDIR}/native/linux-amd64/libsqlcipher.a ${SRCDIR}/native/linux-amd64/libcrypto.a -ldl -lpthread -lm
#cgo linux,arm64 LDFLAGS: ${SRCDIR}/native/linux-arm64/libsqlcipher.a ${SRCDIR}/native/linux-arm64/libcrypto.a -ldl -lpthread -lm
#include "sqlite3-binding.h"
*/
import "C"

import (
	"encoding/hex"
	"errors"
	"unsafe"
)

// rawKey bypasses passphrase derivation only for a full 256-bit random key.
func rawKey(key []byte) []byte {
	b := make([]byte, 67)
	b[0], b[1], b[66] = 'x', 39, 39
	hex.Encode(b[2:66], key)
	return b
}

func keyBeforeSQL(db *C.sqlite3, key []byte) error {
	if key == nil {
		return nil
	}
	if len(key) != 32 {
		return errors.New("invalid database key length")
	}
	b := rawKey(key)
	defer clear(b)
	if C.sqlite3_key_v2(db, nil, unsafe.Pointer(&b[0]), C.int(len(b))) != C.SQLITE_OK {
		return errors.New("cannot initialize SQLCipher")
	}
	return nil
}
