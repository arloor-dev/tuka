package localdb

import (
	"bufio"
	"bytes"
	"crypto/rand"
	"encoding/json"
	"os"
	"path/filepath"
	"testing"
)

func TestCipherSnapshot(t *testing.T) {
	ctx := t.Context()
	path := filepath.Join(t.TempDir(), "聊天 # %23.db")
	key := make([]byte, 32)
	rand.Read(key)
	db, err := Open(ctx, Options{Path: path, Key: key, WAL: true})
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	const marker = "TUKA_SQLCIPHER_TEST_MARKER_6f9d7bdf42"
	if _, err = db.Exec("CREATE TABLE msg(id INTEGER PRIMARY KEY, body TEXT); INSERT INTO msg(body) VALUES (?)", marker); err != nil {
		t.Fatal(err)
	}
	for _, p := range []string{path, path + "-wal"} {
		b, err := os.ReadFile(p)
		if err != nil || len(b) == 0 || bytes.Contains(b, []byte(marker)) {
			t.Fatalf("plaintext or missing %s: %v", p, err)
		}
	}
	for _, k := range [][]byte{nil, make([]byte, 32)} {
		if wrong, err := Open(ctx, Options{Path: path, Key: k, ReadOnly: true}); err == nil {
			wrong.Close()
			t.Fatal("accepted wrong key")
		}
	}
	for i, k := range [][]byte{nil, make([]byte, 32)} {
		tmp := filepath.Join(t.TempDir(), "snapshot.db")
		if err := Snapshot(ctx, path, tmp, key, k); err != nil {
			t.Fatalf("export %d: %v", i, err)
		}
		if err := compare(ctx, path, tmp, key, k); err != nil {
			t.Fatal(err)
		}
	}
}

func TestOfflineRoundTrip(t *testing.T) {
	ctx := t.Context()
	path := filepath.Join(t.TempDir(), "tuka.db")
	l, err := Lock(path)
	if err != nil {
		t.Fatal(err)
	}
	defer l.Close()
	if l2, err := Lock(path); err == nil {
		l2.Close()
		t.Fatal("accepted second lock")
	}
	if err := Prepare(ctx, path, Credentials{}, true, false); err != nil {
		t.Fatal(err)
	}
	db, err := Open(ctx, Options{Path: path, WAL: true})
	if err != nil {
		t.Fatal(err)
	}
	if _, err = db.Exec("PRAGMA user_version=3; PRAGMA application_id=432; CREATE TABLE msg(id INTEGER PRIMARY KEY AUTOINCREMENT,x BLOB); INSERT INTO msg(x) VALUES (x'0100'),(NULL); CREATE INDEX idx ON msg(x)"); err != nil {
		t.Fatal(err)
	}
	db.Close()
	key := make([]byte, 32)
	rand.Read(key)
	c := Credentials{Key: key, Provider: "external"}
	if err = Convert(ctx, path, c, true); err != nil {
		t.Fatal(err)
	}
	if err = Prepare(ctx, path, c, false, true); err != nil {
		t.Fatal(err)
	}
	if err = Prepare(ctx, path, Credentials{}, true, false); err == nil {
		t.Fatal("missing key accepted")
	}
	if err = Convert(ctx, path, c, false); err != nil {
		t.Fatal(err)
	}
	if err = Prepare(ctx, path, Credentials{}, false, true); err != nil {
		t.Fatal(err)
	}
}

func TestInterruptedMigration(t *testing.T) {
	for _, phase := range []string{"preparing", "exporting", "checking", "verified", "switching", "validating", "committed"} {
		t.Run(phase, func(t *testing.T) {
			path := filepath.Join(t.TempDir(), "tuka.db")
			before := Credentials{}.metadata()
			after := Credentials{Key: make([]byte, 32), Provider: "external"}.metadata()
			m := migration{Before: before, After: after}
			if err := m.persist(path, phase); err != nil {
				t.Fatal(err)
			}
			old, next := path, path+".migrating"
			if phase == "switching" || phase == "validating" || phase == "committed" {
				old = path + ".pre-migration"
			}
			if phase == "validating" || phase == "committed" {
				next = path
			}
			if err := writeNew(old, []byte("source")); err != nil {
				t.Fatal(err)
			}
			if err := writeNew(next, []byte("target-encrypted-header")); err != nil {
				t.Fatal(err)
			}
			if err := store(metaFile(path), after); err != nil {
				t.Fatal(err)
			}
			for range 2 {
				if err := Recover(path); err != nil {
					t.Fatal(err)
				}
			}
			want := "source"
			if phase == "committed" {
				want = "target-encrypted-header"
			}
			if b, err := os.ReadFile(path); err != nil || string(b) != want {
				t.Fatalf("recovery lost %s", want)
			}
			for _, p := range []string{journal(path), path + ".migrating", path + ".pre-migration"} {
				if exists(p) {
					t.Fatal("residual file", p)
				}
			}
		})
	}
}

func TestKeyCustodyAndMissingFiles(t *testing.T) {
	dir := t.TempDir()
	name := filepath.Join(dir, "key")
	if err := GenerateKey(name); err != nil {
		t.Fatal(err)
	}
	if err := GenerateKey(name); err == nil {
		t.Fatal("key overwritten")
	}
	c, err := ReadKeyFile(name)
	if err != nil {
		t.Fatal(err)
	}
	path := filepath.Join(dir, "tuka.db")
	if err = Prepare(t.Context(), path, c, true, true); err != nil {
		t.Fatal(err)
	}
	if err = Prepare(t.Context(), path, c, false, true); err != nil {
		t.Fatal(err)
	}
	if err = os.Remove(path); err != nil {
		t.Fatal(err)
	}
	if err = Prepare(t.Context(), path, c, true, true); err == nil || exists(path) {
		t.Fatal("replaced missing database")
	}
}

func TestInconsistentCommitPreservesBackup(t *testing.T) {
	path := filepath.Join(t.TempDir(), "tuka.db")
	m := migration{Before: Credentials{}.metadata(), After: Credentials{Key: make([]byte, 32), Provider: "external"}.metadata()}
	if err := m.persist(path, "committed"); err != nil {
		t.Fatal(err)
	}
	if err := writeNew(path, []byte("truncated")); err != nil {
		t.Fatal(err)
	}
	if err := writeNew(path+".pre-migration", []byte("original")); err != nil {
		t.Fatal(err)
	}
	if err := Recover(path); err == nil || !exists(path+".pre-migration") || !exists(journal(path)) {
		t.Fatal("discarded recovery files on inconsistent commit")
	}
}

func TestCredentialEnvelope(t *testing.T) {
	c := Credentials{Version: 1, Mode: "encrypted", ID: "12345678123456781234567812345678", Provider: "macos-keychain", Key: make([]byte, 32)}
	rand.Read(c.Key)
	var b bytes.Buffer
	if err := json.NewEncoder(&b).Encode(c); err != nil {
		t.Fatal(err)
	}
	b.WriteString("next line\n")
	reader := bufio.NewReader(&b)
	got, err := ReadCredentials(reader)
	if err != nil || !bytes.Equal(got.Key, c.Key) || got.ID != c.ID {
		t.Fatal("envelope read failed")
	}
	if line, err := reader.ReadString('\n'); err != nil || line != "next line\n" {
		t.Fatal("consumed extra stdin")
	}
	for _, input := range []string{
		`{"version":2,"mode":"plain"}`, `{"version":1,"mode":"plain","key":"YQ=="}`,
		`{"version":1,"mode":"encrypted"}`, `{"version":1,"mode":"unknown"}`,
	} {
		b.Reset()
		b.WriteString(input + "\n")
		if _, err := ReadCredentials(bufio.NewReader(&b)); err == nil {
			t.Fatal("invalid credentials accepted")
		}
	}
}
