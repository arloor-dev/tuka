package localdb

import (
	"bufio"
	"bytes"
	"crypto/rand"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"runtime"
	"strings"
)

type Metadata struct {
	Version  int    `json:"version"`
	ID       string `json:"databaseId,omitempty"`
	Format   string `json:"format"`
	Provider string `json:"keyProvider,omitempty"`
}
type Credentials struct {
	Version  int    `json:"version"`
	Mode     string `json:"mode"`
	ID       string `json:"databaseId,omitempty"`
	Key      []byte `json:"key,omitempty"`
	Provider string `json:"keyProvider,omitempty"`
}

func ReadCredentials(in *bufio.Reader) (Credentials, error) {
	var c Credentials
	line, err := in.ReadSlice('\n')
	defer clear(line)
	if err != nil || len(line) > 1024 || json.Unmarshal(line, &c) != nil || c.Version != 1 {
		return Credentials{}, errors.New("invalid database input")
	}
	if c.Mode == "plain" && c.Key == nil && c.ID == "" {
		return c, nil
	}
	if c.Mode != "encrypted" || len(c.Key) != 32 || !validID(c.ID) || (c.Provider != "macos-keychain" && c.Provider != "windows-dpapi" && c.Provider != "external") {
		clear(c.Key)
		return Credentials{}, errors.New("invalid database credentials")
	}
	return c, nil
}
func validID(s string) bool {
	_, err := hex.DecodeString(s)
	return err == nil && len(s) == 32 && s == strings.ToLower(s)
}
func (c Credentials) metadata() Metadata {
	if c.Key == nil {
		return Metadata{Version: 1, Format: "plain"}
	}
	id := c.ID
	if id == "" {
		b := make([]byte, 16)
		rand.Read(b)
		id = hex.EncodeToString(b)
	}
	return Metadata{Version: 1, ID: id, Format: "sqlcipher4", Provider: c.Provider}
}

func ReadKeyFile(name string) (Credentials, error) {
	if name == "" {
		return Credentials{}, nil
	}
	f, err := os.Open(name)
	if err != nil {
		return Credentials{}, err
	}
	defer f.Close()
	st, err := f.Stat()
	if err != nil {
		return Credentials{}, err
	}
	if !st.Mode().IsRegular() || runtime.GOOS != "windows" && st.Mode().Perm()&0077 != 0 {
		return Credentials{}, errors.New("database key must be a private regular file (chmod 600)")
	}
	b, err := io.ReadAll(io.LimitReader(f, 256))
	defer clear(b)
	if err != nil {
		return Credentials{}, err
	}
	if len(b) > 0 && b[len(b)-1] == '\n' {
		b = b[:len(b)-1]
		if len(b) > 0 && b[len(b)-1] == '\r' {
			b = b[:len(b)-1]
		}
	}
	// A desktop recovery file may also be used for offline verification.
	if bytes.HasPrefix(b, []byte("TUKA-DB-1.")) {
		fields := bytes.Split(b, []byte("."))
		if len(fields) != 4 || !validID(string(fields[1])) {
			return Credentials{}, errors.New("invalid recovery key")
		}
		digest := sha256.Sum256(b[:len(b)-len(fields[3])-1])
		if hex.EncodeToString(digest[:]) != string(fields[3]) {
			return Credentials{}, errors.New("recovery key checksum mismatch")
		}
		key := make([]byte, base64.StdEncoding.DecodedLen(len(fields[2])))
		n, err := base64.StdEncoding.Decode(key, fields[2])
		if err != nil || n != 32 {
			clear(key)
			return Credentials{}, errors.New("invalid recovery key")
		}
		return Credentials{Key: key[:n], ID: string(fields[1]), Provider: "external", Mode: "encrypted", Version: 1}, nil
	}
	if len(b) != 64 {
		return Credentials{}, errors.New("expected 64 hex digits in database key file")
	}
	key := make([]byte, 32)
	if _, err := hex.Decode(key, b); err != nil {
		clear(key)
		return Credentials{}, errors.New("invalid database key encoding")
	}
	return Credentials{Key: key, Provider: "external", Mode: "encrypted", Version: 1}, nil
}

func GenerateKey(name string) error {
	b := make([]byte, 32)
	defer clear(b)
	rand.Read(b)
	raw := make([]byte, 64)
	defer clear(raw)
	hex.Encode(raw, b)
	return writeNew(name, raw)
}
func writeNew(name string, data []byte) error {
	f, err := createPrivate(name)
	if err != nil {
		return err
	}
	_, err = f.Write(data)
	err = errors.Join(err, f.Sync(), f.Close())
	if err != nil {
		os.Remove(name)
	}
	return err
}

func Lock(path string) (*os.File, error) {
	dir := filepath.Dir(path)
	if err := os.MkdirAll(dir, 0700); err != nil {
		return nil, err
	}
	if s, err := os.Lstat(dir); err != nil || !s.IsDir() {
		return nil, errors.New("invalid database directory")
	}
	for _, name := range []string{path, path + "-wal", path + "-shm", path + "-journal", path + ".migrating", path + ".migrating-journal", path + ".migrating-wal", path + ".migrating-shm", path + ".pre-migration", filepath.Join(dir, "migration.json"), filepath.Join(dir, "encryption.json"), filepath.Join(dir, "database.lock")} {
		if st, err := os.Lstat(name); err == nil && !st.Mode().IsRegular() {
			return nil, fmt.Errorf("unsafe database file: %s", filepath.Base(name))
		} else if err != nil && !os.IsNotExist(err) {
			return nil, err
		}
	}
	f, err := os.OpenFile(filepath.Join(dir, "database.lock"), os.O_CREATE|os.O_RDWR, 0600)
	if err != nil {
		return nil, err
	}
	if err = lockFile(f); err != nil {
		f.Close()
		return nil, fmt.Errorf("database busy, stop tukad first: %w", err)
	}
	return f, nil
}
func store(name string, v any) error {
	dir := filepath.Dir(name)
	data, err := json.Marshal(v)
	if err != nil {
		return err
	}
	tmp, err := os.CreateTemp(dir, ".db-state-*")
	if err != nil {
		return err
	}
	defer os.Remove(tmp.Name())
	_, err = tmp.Write(data)
	err = errors.Join(err, tmp.Sync(), tmp.Close())
	if err != nil {
		return err
	}
	if err = move(tmp.Name(), name); err != nil {
		return err
	}
	return syncDir(dir)
}
func metaFile(path string) string { return filepath.Join(filepath.Dir(path), "encryption.json") }
func journal(path string) string  { return filepath.Join(filepath.Dir(path), "migration.json") }
func exists(name string) bool     { _, err := os.Lstat(name); return !os.IsNotExist(err) }
func erase(name string) error {
	err := os.Remove(name)
	if os.IsNotExist(err) {
		return nil
	}
	return err
}

func (m Metadata) valid() bool {
	return m.Version == 1 && (m.Format == "plain" && m.ID == "" && m.Provider == "" ||
		m.Format == "sqlcipher4" && validID(m.ID) && (m.Provider == "macos-keychain" || m.Provider == "windows-dpapi" || m.Provider == "external"))
}

func Status(path string) (Metadata, error) {
	var m Metadata
	b, err := os.ReadFile(metaFile(path))
	if err == nil {
		if json.Unmarshal(b, &m) != nil || !m.valid() {
			return m, errors.New("invalid encryption metadata")
		}
	} else if !os.IsNotExist(err) {
		return m, err
	}
	f, err := os.Open(path)
	if os.IsNotExist(err) && m.Format == "" {
		for _, ext := range []string{"-wal", "-shm", "-journal", ".migrating", ".pre-migration"} {
			if exists(path + ext) {
				return m, errors.New("database missing with residual files")
			}
		}
		return Metadata{Version: 1, Format: "new"}, nil
	}
	if err != nil {
		return m, err
	}
	defer f.Close()
	var header [16]byte
	if _, err = io.ReadFull(f, header[:]); err != nil {
		return m, errors.New("database truncated")
	}
	plain := string(header[:]) == "SQLite format 3\x00"
	if m.Format == "" && plain {
		return Metadata{Version: 1, Format: "plain"}, nil
	}
	if m.Format == "" || plain != (m.Format == "plain") {
		return m, errors.New("database and encryption metadata disagree; refusing to overwrite")
	}
	return m, nil
}
